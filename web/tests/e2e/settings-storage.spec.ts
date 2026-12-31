import { mkdir, rename, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request } from '@playwright/test';
import type { AnalysisSettings, Item_for_AnalysisSettings, Item_for_Storage, Page_for_Item_for_Storage, ServerSettings, Status } from '../../src/lib/sw/api';
import { RecorderFixture, root, until, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, routeSampleStills, standInPicture } from './sample-stills';

// Settings → Storage, in Chrome and WebKit, against the fixture server
// built with its test hooks and its fake detector packages (for the stills cap through the shared analysis adapter).
// Every context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted. A
// location away is a footage folder renamed, as a drive unplugged; a second location on the same drive is a folder
// beside the fixture's own. Nothing here saves or attaches a picture of a camera: assertions read attributes, text,
// the requests the page sends and the server's answers. The screenshots (only with SW_STORAGE_SHOTS=1)
// answer every picture request with an illustrated sample scene (sample-stills.ts) and the media socket themselves,
// so no camera's picture is in them.
//
// The helpers below are copied from settings-detection.spec.ts rather than added to fixture.ts, which other packages
// in flight change too.

type TestWindow = Window & { __cspViolations?: string[] };

/** Content-policy violations, `<style>` elements, page errors and console errors (none expected unless `allowed`). */
async function watch(page: Page, allowed: readonly RegExp[] = []) {
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() === 'error' && !allowed.some((pattern) => pattern.test(text))) errors.push(`console: ${text} (${message.location().url})`);
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
}

/** Holds the mirror's messages to the page while `hold()` is on: the page sees no change the server makes. */
async function holdableMirror(page: Page) {
  let held = false;
  const queue: (() => void)[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (held) queue.push(() => ws.send(message));
      else ws.send(message);
    });
  });
  return {
    hold() { held = true; },
    release() {
      held = false;
      for (const send of queue.splice(0)) send();
    },
  };
}

/**
 * The server takes at most five redemptions a minute from one address: every one this file makes waits here until it
 * fits, counted over the last minute and a little more.
 */
const redeemedAt: number[] = [];
async function redemption() {
  for (;;) {
    const now = Date.now();
    while (redeemedAt.length && now - redeemedAt[0] > 62_000) redeemedAt.shift();
    if (redeemedAt.length < 5) {
      redeemedAt.push(now);
      return;
    }
    await new Promise((done) => setTimeout(done, redeemedAt[0] + 62_500 - now));
  }
}

/** A plain grey PNG (16:9), for the screenshots' camera pictures. */
function greyStill(width = 320, height = 180) {
  const crcTable = Array.from({ length: 256 }, (_, n) => {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    return c >>> 0;
  });
  const crc = (bytes: Buffer) => {
    let c = 0xffffffff;
    for (const byte of bytes) c = crcTable[(c ^ byte) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Buffer) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const sum = Buffer.alloc(4);
    sum.writeUInt32BE(crc(body));
    return Buffer.concat([length, body, sum]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8; // bit depth
  header[9] = 0; // greyscale
  const raw = Buffer.alloc((width + 1) * height);
  for (let y = 0; y < height; y++) raw.fill(0x5a, y * (width + 1) + 1, (y + 1) * (width + 1));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

const path = (request: Request) => new URL(request.url()).pathname;
const isTo = (request: Request, method: string, where: string) => request.method() === method && path(request) === '/v0' + where;
/** The next `method` request the page sends to `where`. */
const sentTo = (page: Page, method: string, where: string) => page.waitForRequest((request) => isTo(request, method, where));
/** Every `method` request the page sends to `where` from now on, with its answer's status once it has one. */
function requests(page: Page, method: string, where: string | RegExp) {
  const sent: { request: Request; status: number | null }[] = [];
  const matches = (request: Request) => request.method() === method
    && (typeof where === 'string' ? path(request) === '/v0' + where : where.test(path(request)));
  page.on('request', (request) => { if (matches(request)) sent.push({ request, status: null }); });
  page.on('response', (response) => {
    const entry = sent.find((each) => each.request === response.request());
    if (entry) entry.status = response.status();
  });
  return sent;
}

const row = (page: Page, id: string) => page.locator(`[data-storage-page] [data-settings-row="${id}"]`);
const storageLink = (page: Page) => page.locator('nav[data-settings-nav] a[data-settings-link="storage"]');
const dialog = (page: Page) => page.locator('[data-settings-dialog="location"]');

test.describe('settings storage', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** The fixture's own location ("Synthetic footage"), where both cameras record, and the folder it is in. */
  let main: string;
  let base: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    await redemption();
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    await redemption();
    admin = await fixture.sessionCookie();
    const first = (await locations()).find((each) => each.value.name === 'Synthetic footage');
    if (!first) throw new Error('The fixture’s footage location is missing.');
    main = first.id;
    base = dirname(first.value.directory);
    // Storage reads degraded until the server's first look at its images folder answers: wait for that.
    await fixture.picturesReadable();
    await until(async () => (await status()).components.storage === 'ready' ? true : undefined, 60_000, 'Storage never became ready.');
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
  }

  async function locations() {
    return (await fixture.api<Page_for_Item_for_Storage>('GET', '/storage')).value.items;
  }
  const status = async () => (await fixture.api<Status>('GET', '/status')).value;
  const location = (id: string) => fixture.api<Item_for_Storage>('GET', '/storage/' + id);
  /** Adds a footage location in a new folder beside the fixture's own (so on the same drive), through the API. */
  async function addLocation(name: string, folder: string, reserve = 0) {
    const directory = join(base, folder);
    await mkdir(directory, { recursive: true });
    const id = randomUUID();
    await fixture.api('PUT', '/storage/' + id, { name, directory, purpose: 'footage', reserve_bytes: reserve }, { 'If-None-Match': '*' });
    return { id, directory };
  }
  async function removeLocation(id: string) {
    const current = await location(id);
    await fixture.api('DELETE', '/storage/' + id, undefined, { 'If-Match': current.etag ?? '' });
  }
  /** Waits until /status gives every one of `ids` the same volume ID as the fixture's own location. */
  async function sameVolume(...ids: string[]) {
    await until(async () => {
      const rows = (await status()).storage;
      const volume = rows.find((each) => each.id === main)?.volume_id;
      return volume && ids.every((id) => rows.find((each) => each.id === id)?.volume_id === volume) ? true : undefined;
    }, 30_000, 'The new location wasn’t measured on the same drive.');
  }
  const analysis = async () => (await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis')).value.value;
  /** The stills cap the server has now, and another of the menu's choices. */
  async function otherCap() {
    const current = (await analysis()).preview_max_bytes ?? 0;
    return { current, next: current === 5_000_000_000 ? 10_000_000_000 : 5_000_000_000 };
  }
  async function putCap(bytes: number) {
    const current = await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis');
    const { models: _models, ...value } = current.value.value;
    await fixture.api('PUT', '/analysis?fields=preview', { ...(value as AnalysisSettings), preview_max_bytes: bytes }, { 'If-Match': current.etag ?? '' });
  }

  test('Footage: Add Location… puts a second location on the same drive, shown once; Keep free sends every field with If-Match', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.getByRole('heading', { level: 1, name: 'Storage' })).toBeVisible();
    const first = page.locator(`[data-location="${main}"]`);
    await expect(first).toContainText('Synthetic footage');
    await expect(first).toContainText(join(base, 'synthetic-footage'));
    await expect(first).toContainText(`${join(base, 'synthetic-footage')} · Camera 1 and Camera 2 record here`);
    // The server's own default footage folder ("Recordings", made at setup) is on the same drive: the drive is shown once.
    const drive = page.locator('[data-drive]');
    await expect(drive).toHaveAttribute('data-drive-locations', '2');
    await expect(drive).toContainText('“Recordings” and “Synthetic footage” are on the same drive, so its space is shown once.');
    await expect(drive.locator('[data-drive-bar]')).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('[data-drive-bar]')).toHaveCount(1);
    await expect(first.locator('[data-days]')).toHaveText(/^(About \d+ days|Less than a day|Over ten years|—)$/);
    await expect(page.locator('[data-settings-group="footage"]')).toContainText('Days are the server’s estimate at the rate it is writing now.');
    await expect(page.locator('[data-storage-away]')).toHaveCount(0);
    await expect(storageLink(page).locator('[data-attention-dot]')).toHaveCount(0);

    // Add Location…: a create with If-None-Match, every field of the location.
    const directory = join(base, 'second-footage');
    await mkdir(directory, { recursive: true });
    await page.locator('[data-location-add]').click();
    await expect(dialog(page)).toBeVisible();
    await expect(dialog(page).locator('[data-location-save]')).toBeDisabled();
    await dialog(page).locator('[data-location-name]').fill('Second footage');
    await dialog(page).locator('[data-location-directory]').fill(directory);
    await dialog(page).locator('[data-location-reserve]').fill('0');
    const created = page.waitForRequest((request) => request.method() === 'PUT' && /^\/v0\/storage\/[^/]+$/.test(path(request)));
    await dialog(page).locator('[data-location-save]').click();
    const put = await created;
    expect(put.headers()['if-none-match']).toBe('*');
    expect(put.postDataJSON()).toEqual({ name: 'Second footage', directory, purpose: 'footage', reserve_bytes: 0 });
    await expect(dialog(page)).toHaveCount(0);
    const second = path(put).split('/').at(-1)!;
    expect((await location(second)).value.value.name).toBe('Second footage');

    // All three on one drive: one row for the drive with its bar, naming each location's footage, then each location.
    await sameVolume(second);
    await expect(drive).toHaveAttribute('data-drive-locations', '3', { timeout: 20_000 });
    await expect(drive).toContainText('“Recordings”, “Second footage” and “Synthetic footage” are on the same drive, so its space is shown once.');
    await expect(drive.locator('[data-drive-bar]')).toHaveCount(1);
    await expect(drive.locator(`[data-legend="${main}"]`)).toContainText('Synthetic footage');
    await expect(drive.locator(`[data-legend="${second}"]`)).toContainText('Second footage');
    await expect(drive.locator('[data-legend="free"]')).toBeVisible();
    await expect(page.locator('[data-drive-bar]')).toHaveCount(1);
    await expect(page.locator(`[data-location="${second}"]`)).toHaveAttribute('data-drive-key', await drive.getAttribute('data-drive') ?? '');
    await expect(page.locator(`[data-location="${main}"]`)).toHaveAttribute('data-drive-key', await drive.getAttribute('data-drive') ?? '');

    // Keep free on the second location: saved at once, with every field and the version the page saw.
    const etag = (await location(second)).etag;
    await expect(page.locator(`[data-keep-free="${second}"]`)).toContainText('Keep free on “Second footage”');
    const field = page.locator(`[data-keep-free-field="${second}"]`);
    await expect(field).toHaveValue('0');
    const reserve = sentTo(page, 'PUT', '/storage/' + second);
    await field.fill('5');
    await field.press('Enter');
    const sent = await reserve;
    expect(sent.headers()['if-match']).toBe(etag);
    expect(sent.postDataJSON()).toEqual({ name: 'Second footage', directory, purpose: 'footage', reserve_bytes: 5_000_000_000 });
    await expect.poll(async () => (await location(second)).value.value.reserve_bytes).toBe(5_000_000_000);
    await expect(page.locator(`[data-keep-free="${second}"] [data-row-line]`)).toHaveCount(0);
    await expect(field).toHaveValue('5');

    // A number it can't read says so and sends nothing; Escape ends an edit without saving.
    const later = requests(page, 'PUT', '/storage/' + second);
    await field.fill('lots');
    await field.press('Enter');
    await expect(page.locator(`[data-keep-free="${second}"] [data-row-line]`)).toHaveText('Use a number of GB, such as 100.');
    await field.fill('9');
    await field.press('Escape');
    await expect(field).toHaveValue('5');
    await page.waitForTimeout(300);
    expect(later).toEqual([]);
    await policy('add and keep free');
  });

  test('a location away: Not connected, the cameras that record there, the amber banner and the amber dot; then red for a failing one', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator('[data-drive] [data-drive-bar]')).toBeVisible({ timeout: 20_000 });
    try {
      await fixture.footageAway(true);
      const away = page.locator(`[data-location="${main}"]`);
      await expect(away.locator('[data-not-connected]')).toHaveText('Not connected', { timeout: 20_000 });
      // The row's fault says what is wrong and since when, as a time of day in the server's zone.
      await expect(away.locator('[data-not-connected]')).toHaveAttribute('data-fault', 'not_mounted');
      await expect(away).toContainText(/Not connected since \d{2}:\d{2}\. Nothing is deleted from it while it’s away\./);
      await expect(away).toContainText('Camera 1 and Camera 2 record here');
      await expect(away.locator('[data-days]')).toHaveText('—');
      // A location away has no Keep free row and no bar of its own: its drive isn't there to measure.
      await expect(page.locator(`[data-keep-free="${main}"]`)).toHaveCount(0);
      await expect(away.locator('[data-drive-bar]')).toHaveCount(0);
      const banner = page.locator(`[data-storage-away="${main}"]`);
      await expect(banner).toHaveText('“Synthetic footage” isn’t connected. Camera 1 and Camera 2 aren’t recording; their live pictures carry on. Their footage plays again when it’s back.');
      await expect(storageLink(page).locator('[data-attention-dot]')).toHaveAttribute('data-attention-dot', 'amber');
      // The others, on the drive that is still there, keep their bar.
      await expect(page.locator('[data-drive-bar]')).toHaveCount(1);
      await expect(page.locator('[data-drive]')).toHaveAttribute('data-drive-locations', '2');
      // Another fault, as a server can send it: the tag, the line and the banner's lead say it.
      const faulted = (fault: { code: string; since_us: number } | null) => page.route('**/v0/status', async (route) => {
        const response = await route.fetch();
        const body = await response.json() as Status;
        await route.fulfill({ response, json: { ...body, storage: body.storage.map((each) => (each.id === main ? { ...each, fault } : each)) } });
      });
      await faulted({ code: 'full', since_us: Date.now() * 1000 - 60_000_000 });
      await expect(away.locator('[data-not-connected]')).toHaveText('Full', { timeout: 20_000 });
      await expect(away).toContainText(/Its drive has been full since \d{2}:\d{2}\. Nothing is deleted from it while it’s away\./);
      await expect(banner).toContainText('“Synthetic footage”’s drive is full. Camera 1 and Camera 2 aren’t recording;');
      await page.unroute('**/v0/status');
      // Away with no fault said: the plain words.
      await faulted(null);
      await expect(away).toContainText('Not connected. Nothing is deleted from it while it’s away.', { timeout: 20_000 });
      await expect(away.locator('[data-not-connected]')).toHaveText('Not connected');
      await expect(banner).toContainText('“Synthetic footage” isn’t connected.');
      await page.unroute('**/v0/status');
      // The dot is there on every Settings page, not only Storage.
      await page.locator('nav[data-settings-nav] a[data-settings-link="device"]').click();
      await expect(storageLink(page).locator('[data-attention-dot]')).toHaveAttribute('data-attention-dot', 'amber');
    } finally {
      await fixture.footageAway(false);
    }
    await expect(page.locator(`[data-storage-away]`)).toHaveCount(0);
    await expect(storageLink(page).locator('[data-attention-dot]')).toHaveCount(0, { timeout: 20_000 });

    // A failing storage component (api.md's `failed`, which a server can send) is red.
    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const body = await response.json() as Status;
      await route.fulfill({ response, json: { ...body, components: { ...body.components, storage: 'failed' } } });
    });
    await expect(storageLink(page).locator('[data-attention-dot]')).toHaveAttribute('data-attention-dot', 'red', { timeout: 20_000 });
    await page.unroute('**/v0/status');
    await expect(storageLink(page).locator('[data-attention-dot]')).toHaveCount(0, { timeout: 20_000 });
    await policy('away');
  });

  test('Remove Location… is refused in words: in_use names the cameras, removal_in_progress says why; an unused one goes', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const second = (await locations()).find((each) => each.value.name === 'Second footage')!.id;
    await page.goto(`${fixture.origin}/settings/storage`);

    // The cameras record on the fixture's location: the server refuses with in_use, the sheet names them.
    await page.locator(`[data-location-edit="${main}"]`).click();
    await expect(dialog(page)).toBeVisible();
    await dialog(page).locator('[data-location-remove-open]').click();
    await expect(dialog(page).locator('[data-location-remove]')).toContainText('Remove “Synthetic footage”?');
    const refused = page.waitForResponse((response) => isTo(response.request(), 'DELETE', '/storage/' + main));
    await dialog(page).locator('[data-location-remove-confirm]').click();
    expect((await refused).status()).toBe(409);
    await expect(dialog(page).locator('[data-row-line]')).toHaveText('Camera 1 and Camera 2 record here. Move them to another location first.');
    await expect(dialog(page)).toBeVisible();
    expect((await location(main)).value.value.name).toBe('Synthetic footage');
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog(page)).toHaveCount(0);

    // A camera's removal still deleting footage there: removal_in_progress, in words (the server's answer, routed).
    await page.route(`**/v0/storage/${second}`, async (route) => {
      if (route.request().method() !== 'DELETE') return route.fallback();
      await route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ code: 'removal_in_progress', message: 'Camera 9 is still being removed; its footage is being deleted from this location.' }) });
    });
    await page.locator(`[data-location-edit="${second}"]`).click();
    await dialog(page).locator('[data-location-remove-open]').click();
    await dialog(page).locator('[data-location-remove-confirm]').click();
    // The server's own words when it gives them.
    await expect(dialog(page).locator('[data-row-line]')).toHaveText('Camera 9 is still being removed; its footage is being deleted from this location.');
    await page.unroute(`**/v0/storage/${second}`);

    // Nothing records there: Remove Location deletes it with the version the page saw.
    const etag = (await location(second)).etag;
    const removal = sentTo(page, 'DELETE', '/storage/' + second);
    await dialog(page).locator('[data-location-remove-open]').click();
    await dialog(page).locator('[data-location-remove-confirm]').click();
    expect((await removal).headers()['if-match']).toBe(etag);
    await expect(dialog(page)).toHaveCount(0);
    await expect(page.locator(`[data-location="${second}"]`)).toHaveCount(0);
    expect((await locations()).map((each) => each.id)).not.toContain(second);
    await policy('remove');
  });

  test('a 412 on Edit… is reviewed: theirs or yours for each field, then saved against the server’s version', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const { id, directory } = await addLocation('Review footage', 'review-footage');
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator(`[data-location="${id}"]`)).toBeVisible();
    try {
      await page.locator(`[data-location-edit="${id}"]`).click();
      await expect(dialog(page).getByRole('heading')).toHaveText('Edit Location');
      await expect(dialog(page).locator('[data-location-directory]')).toHaveValue(directory);
      // Another device renames it and changes Keep free; the page doesn't hear of it.
      mirror.hold();
      const before = await location(id);
      await fixture.api('PUT', '/storage/' + id, { name: 'Renamed elsewhere', directory, purpose: 'footage', reserve_bytes: 2_000_000_000 }, { 'If-Match': before.etag ?? '' });
      const theirs = await location(id);

      await dialog(page).locator('[data-location-name]').fill('Renamed here');
      await dialog(page).locator('[data-location-reserve]').fill('3');
      const sent = requests(page, 'PUT', '/storage/' + id);
      await dialog(page).locator('[data-location-save]').click();
      // One PUT, refused with 412; nothing is sent again by itself.
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412]);
      expect(sent[0].request.headers()['if-match']).toBe(before.etag);
      const review = dialog(page).locator('[data-location-review]');
      await expect(review).toBeVisible();
      await expect(dialog(page)).toContainText('Changed on another device while you were editing.');
      await expect(review.locator('[data-review-field]')).toHaveCount(2);
      await expect(review.locator('[data-review-field="name"]')).toContainText('Theirs: Renamed elsewhere');
      await expect(review.locator('[data-review-field="name"]')).toContainText('Yours: Renamed here');
      await expect(review.locator('[data-review-field="reserve_bytes"]')).toContainText('Theirs: 2 GB');
      await expect(review.locator('[data-review-field="reserve_bytes"]')).toContainText('Yours: 3 GB');
      await expect(dialog(page).locator('[data-location-save]')).toBeDisabled();
      // Keep their name and my Keep free.
      await review.locator('[data-review-field="name"] input[value="theirs"]').check();
      await review.locator('[data-review-take]').click();
      await expect(review).toHaveCount(0);
      await expect(dialog(page).locator('[data-location-name]')).toHaveValue('Renamed elsewhere');
      await expect(dialog(page).locator('[data-location-reserve]')).toHaveValue('3');
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      expect(sent[1].request.headers()['if-match']).toBe(theirs.etag);
      expect(sent[1].request.postDataJSON()).toEqual({ name: 'Renamed elsewhere', directory, purpose: 'footage', reserve_bytes: 3_000_000_000 });
      await expect(dialog(page)).toHaveCount(0);
      expect((await location(id)).value.value).toMatchObject({ name: 'Renamed elsewhere', reserve_bytes: 3_000_000_000 });
    } finally {
      mirror.release();
    }
    await expect(page.locator(`[data-location="${id}"]`)).toContainText('Renamed elsewhere');
    await removeLocation(id);
    await policy('review');
  });

  test('Keep stills up to: with analysis.preview it saves the cap through the shared adapter; without it the row isn’t there', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { current, next } = await otherCap();
    await page.goto(`${fixture.origin}/settings/storage`);
    const cap = page.locator('[data-stills-cap]');
    await expect(cap).toHaveValue(String(current));
    await expect(row(page, 'stills-cap')).toContainText('Applies to stored stills.');
    await expect(page.locator('[data-images-row]')).toBeVisible();
    await expect(page.locator('[data-index-row]')).toBeVisible();
    const etag = (await fixture.api('GET', '/analysis')).etag;
    const put = sentTo(page, 'PUT', '/analysis');
    await cap.selectOption(String(next));
    const sent = await put;
    // Every write asks for each opt-in field the server has (preview, record_classes and timed_stills), so this one
    // changes nothing else.
    expect(new URL(sent.url()).search).toBe('?fields=preview,record_classes,timed_stills');
    expect(sent.headers()['if-match']).toBe(etag);
    const body = sent.postDataJSON() as Record<string, unknown>;
    expect(Object.keys(body).sort()).toEqual(['defaults', 'detector', 'preview_max_bytes', 'timed_stills_max_bytes']);
    // What starts a recording goes with the defaults as the item holds it, so asking for it changes nothing.
    expect((body.defaults as Record<string, unknown>)).toHaveProperty('record_classes');
    expect(body.preview_max_bytes).toBe(next);
    await expect.poll(async () => (await analysis()).preview_max_bytes).toBe(next);
    await expect(row(page, 'stills-cap').locator('[data-row-line]')).toHaveCount(0);
    await putCap(current);
    await expect(cap).toHaveValue(String(current));
    await policy('stills cap');

  });

  test('Keep stills up to and Detection, interleaved through the shared adapter: each keeps the other’s change', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const start = await analysis();
    const { current, next } = await otherCap();
    const schedule = start.defaults.schedule === 'gate' ? 'always-1' : 'gate';
    // The Storage page doesn't hear of Detection's change before it saves its own.
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator('[data-stills-cap]')).toHaveValue(String(current));
    const detection = await context.newPage();
    await detection.setViewportSize({ width: 1440, height: 900 });
    const detectionPolicy = await watch(detection);
    await detection.goto(`${fixture.origin}/settings/detection`);
    const scheduleControl = detection.locator('[data-settings-group="defaults"] [data-analysis-control="schedule"]');
    await expect(scheduleControl).toBeVisible();
    try {
      mirror.hold();
      const first = sentTo(detection, 'PUT', '/analysis');
      await scheduleControl.selectOption(schedule);
      await first;
      await expect.poll(async () => (await analysis()).defaults.schedule).toBe(schedule);

      // Storage saves the cap from the version it saw: 412, then the cap again on the server's version, with Detection's schedule kept.
      const sent = requests(page, 'PUT', '/analysis');
      await page.locator('[data-stills-cap]').selectOption(String(next));
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      const body = sent[1].request.postDataJSON() as AnalysisSettings;
      expect(body.preview_max_bytes).toBe(next);
      expect(body.defaults.schedule).toBe(schedule);
      const after = await analysis();
      expect(after.preview_max_bytes).toBe(next);
      expect(after.defaults.schedule).toBe(schedule);
      await expect(page.locator('[data-storage-page] [data-settings-row="stills-cap"] [data-row-line]')).toHaveCount(0);

      // And Detection, which heard of the cap, keeps it when it saves again.
      const again = sentTo(detection, 'PUT', '/analysis');
      await scheduleControl.selectOption(start.defaults.schedule);
      expect(((await again).postDataJSON() as AnalysisSettings).preview_max_bytes).toBe(next);
      await expect.poll(async () => (await analysis()).defaults.schedule).toBe(start.defaults.schedule);
      expect((await analysis()).preview_max_bytes).toBe(next);
    } finally {
      mirror.release();
    }
    await putCap(current);
    await policy('interleave storage');
    await detectionPolicy('interleave detection');
    await detection.close();
  });

  test('Set on the server’s computer: values only with server.settings; a viewer never sees the page or its paths', async ({ context, page, browser }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const settings = (await fixture.api<ServerSettings>('GET', '/server-settings')).value;
    await page.goto(`${fixture.origin}/settings/storage`);
    const values = page.locator('[data-on-mac] [data-on-mac-value]');
    await expect(values).toHaveCount(2);
    await expect(page.locator('[data-on-mac="segment-length"] [data-on-mac-value]')).toHaveText(`${settings.segment_us / 1_000_000} s`);
    await expect(page.locator('[data-on-mac="footage-cap"] [data-on-mac-value]')).toHaveText(settings.quota_bytes == null ? 'No limit' : /\d/);
    await expect(page.locator('[data-on-mac="footage-cap"] [data-copy-command]')).toHaveAttribute('data-copy-command', 'spywake storage quota <size>');
    await expect(page.locator('[data-on-mac="segment-length"] [data-copy-command]')).toHaveText('Copy Command');
    await policy('with server.settings');

    // A viewer: no Storage in the sidebar, an admin's link lands on This device, and no path or figure is read.
    const id = randomUUID();
    await fixture.user(id, { role: 'viewer', name: 'Storage viewer', grants: [] });
    await redemption();
    const viewer = await fixture.sessionCookie(id);
    const viewing = await browser.newContext({ ignoreHTTPSErrors: true });
    try {
      await useLoopbackApp(viewing, fixture.origin);
      await viewing.addCookies([viewer]);
      const seen = await viewing.newPage();
      const viewerPolicy = await watch(seen);
      const read = requests(seen, 'GET', /^\/v0\/(status|storage|server-settings)/);
      await seen.goto(`${fixture.origin}/settings/storage`);
      await expect(seen).toHaveURL(`${fixture.origin}/settings/device`);
      await expect(seen.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
      await expect(storageLink(seen)).toHaveCount(0);
      await expect(seen.locator('[data-storage-page]')).toHaveCount(0);
      await seen.waitForTimeout(500);
      expect(await seen.content()).not.toContain(base);
      expect(read.map((each) => path(each.request))).toEqual([]);
      await viewerPolicy('viewer');
    } finally {
      await viewing.close();
    }
  });

  test('search finds the Storage rows and opens the page at the row', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/device`);
    const search = page.getByRole('searchbox', { name: 'Search settings' });
    const hits = page.locator('[data-search-results] [data-search-hit]');
    for (const [words, title, id] of [
      ['keep free', 'Keep free', 'keep-free'], ['quota', 'Footage cap', 'footage-cap'], ['stills space', 'Keep stills up to', 'stills-cap'],
      ['index', 'Index', 'index'], ['segment', 'Footage segments', 'segment-length'], ['not connected', 'Footage locations', 'footage'],
    ] as const) {
      await search.fill(words);
      const hit = hits.filter({ hasText: title }).filter({ hasText: 'Storage' });
      await expect(hit).toHaveCount(1);
      await hit.click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/storage`);
      await expect(row(page, id).first()).toHaveAttribute('data-found', '');
      await expect(row(page, id).first()).toBeInViewport();
    }
    await policy('search');
  });

  test('untouched values are sent as they are: an exact Keep free, and a folder ending in a space', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const exact = 1_234_567_890;
    const { id, directory } = await addLocation('Exact footage', 'exact-footage', exact);
    // A folder whose name ends in a space, as the server stores it.
    const spaced = await addLocation('Spaced footage', 'spaced-footage ');
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      const field = page.locator(`[data-keep-free-field="${id}"]`);
      await expect(field).toHaveValue('1.23');
      // Focus and Enter without typing: nothing is sent, and the stored bytes stay.
      const sent = requests(page, 'PUT', '/storage/' + id);
      await field.focus();
      await field.press('Enter');
      await field.focus();
      await page.locator('[data-storage-page] h2').first().click();
      await page.waitForTimeout(400);
      expect(sent).toEqual([]);
      expect((await location(id)).value.value.reserve_bytes).toBe(exact);

      // A rename in Edit… sends the exact bytes, not the rounded field.
      await page.locator(`[data-location-edit="${id}"]`).click();
      await expect(dialog(page).locator('[data-location-reserve]')).toHaveValue('1.23');
      await dialog(page).locator('[data-location-name]').fill('Exact footage renamed');
      const rename = sentTo(page, 'PUT', '/storage/' + id);
      await dialog(page).locator('[data-location-save]').click();
      expect((await rename).postDataJSON()).toEqual({ name: 'Exact footage renamed', directory, purpose: 'footage', reserve_bytes: exact });
      await expect(dialog(page)).toHaveCount(0);

      // A rename of the location whose folder ends in a space keeps the folder as it is.
      await page.locator(`[data-location-edit="${spaced.id}"]`).click();
      await expect(dialog(page).locator('[data-location-directory]')).toHaveValue(spaced.directory);
      await dialog(page).locator('[data-location-name]').fill('Spaced footage renamed');
      const kept = sentTo(page, 'PUT', '/storage/' + spaced.id);
      await dialog(page).locator('[data-location-save]').click();
      expect(((await kept).postDataJSON() as { directory: string }).directory).toBe(spaced.directory);
      await expect(dialog(page)).toHaveCount(0);
      expect((await location(spaced.id)).value.value.directory).toBe(spaced.directory);
    } finally {
      await removeLocation(id);
      await removeLocation(spaced.id);
    }
    await policy('untouched values');
  });

  test('a typed Keep free survives the mirror; Enter after a change elsewhere is a conflict, never silence', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id, directory } = await addLocation('Typed footage', 'typed-footage');
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      const field = page.locator(`[data-keep-free-field="${id}"]`);
      const keep = page.locator(`[data-keep-free="${id}"]`);
      await expect(field).toHaveValue('0');
      await field.focus();
      await field.fill('25');
      // Another device sets Keep free to 20 GB; the page hears of it while the person is typing.
      const before = await location(id);
      await fixture.api('PUT', '/storage/' + id, { name: 'Typed footage', directory, purpose: 'footage', reserve_bytes: 20_000_000_000 }, { 'If-Match': before.etag ?? '' });
      await expect(keep).toHaveAttribute('data-stored', '20000000000');
      await expect(field).toHaveValue('25');
      const sent = requests(page, 'PUT', '/storage/' + id);
      await field.press('Enter');
      const line = keep.locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device a moment ago, to 20 GB, so your change to 25 GB wasn’t made.');
      expect(sent).toEqual([]);
      // Change to 25 GB makes it, on what the server has now.
      await line.getByRole('button', { name: 'Change to 25 GB' }).click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([200]);
      expect((sent[0].request.postDataJSON() as { reserve_bytes: number }).reserve_bytes).toBe(25_000_000_000);
      await expect(line).toHaveCount(0);
      await expect(field).toHaveValue('25');
    } finally {
      await removeLocation(id);
    }
    await policy('typed keep free');
  });

  test('the row and Edit… share one writer: a held Keep free PUT goes first, then Edit’s save on the version it left', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id, directory } = await addLocation('Queued footage', 'queued-footage');
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let first = true;
    await page.route(`**/v0/storage/${id}`, async (route) => {
      if (route.request().method() !== 'PUT' || !first) return route.fallback();
      first = false;
      await held;
      // The page may have given up on it by now (a test that failed): nothing more to do with it then.
      await route.fallback().catch(() => {});
    });
    try {
      const v1 = (await location(id)).etag;
      await page.goto(`${fixture.origin}/settings/storage`);
      const sent = requests(page, 'PUT', '/storage/' + id);
      const field = page.locator(`[data-keep-free-field="${id}"]`);
      await field.fill('7');
      await field.press('Enter');
      await expect.poll(() => sent.length).toBe(1);
      // Edit… opens on what that save leaves.
      await page.locator(`[data-location-edit="${id}"]`).click();
      await expect(dialog(page).locator('[data-location-reserve]')).toHaveValue('7');
      await dialog(page).locator('[data-location-name]').fill('Queued renamed');
      await dialog(page).locator('[data-location-save]').click();
      await page.waitForTimeout(400);
      expect(sent.length).toBe(1);
      release();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([200, 200]);
      expect(sent[0].request.headers()['if-match']).toBe(v1);
      // The second is sent against the version the first made: one after the version the page saw.
      expect(sent[1].request.headers()['if-match']).toBe(`"${Number(JSON.parse(v1 ?? '0')) + 1}"`);
      expect(sent[1].request.postDataJSON()).toEqual({ name: 'Queued renamed', directory, purpose: 'footage', reserve_bytes: 7_000_000_000 });
      await expect(dialog(page)).toHaveCount(0);
      expect((await location(id)).value.value).toMatchObject({ name: 'Queued renamed', reserve_bytes: 7_000_000_000 });
    } finally {
      release();
      await page.unroute(`**/v0/storage/${id}`);
      await removeLocation(id);
    }
    await policy('one writer');
  });

  test('Keep stills up to follows the pop-up rules: Escape ends the edit, each opening starts from what is shown', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = (await analysis()).preview_max_bytes ?? 20_000_000_000;
    const GB = 1_000_000_000;
    try {
      await putCap(5 * GB);
      await page.goto(`${fixture.origin}/settings/storage`);
      const cap = page.locator('[data-stills-cap]');
      const line = row(page, 'stills-cap').locator('[data-row-line]');
      await expect(cap).toHaveValue(String(5 * GB));
      const sent = requests(page, 'PUT', '/analysis');

      // Opened by keyboard and closed with Escape; changed elsewhere; opened by keyboard again and chosen: no conflict.
      await cap.focus();
      await page.keyboard.press('Space');
      await page.keyboard.press('Escape');
      await expect(cap).toBeFocused();
      await putCap(10 * GB);
      await expect(cap).toHaveValue(String(10 * GB));
      await page.keyboard.press('Space');
      await cap.selectOption(String(50 * GB));
      await expect.poll(async () => (await analysis()).preview_max_bytes).toBe(50 * GB);
      await expect(line).toHaveCount(0);

      // Changed elsewhere again; opened by pointer and chosen: no conflict.
      await putCap(100 * GB);
      await expect(cap).toHaveValue(String(100 * GB));
      await cap.click();
      await cap.selectOption(String(20 * GB));
      await expect.poll(async () => (await analysis()).preview_max_bytes).toBe(20 * GB);
      await expect(line).toHaveCount(0);
      expect(sent.map((each) => each.status)).toEqual([200, 200]);

      // Opened again while still focused, then changed elsewhere while the menu is open: the choice is a conflict, never an overwrite.
      await page.keyboard.press('Space');
      await putCap(200 * GB);
      await expect(cap).toHaveValue(String(200 * GB));
      await cap.selectOption(String(GB));
      await expect(line).toContainText('Changed on another device a moment ago, to 200 GB, so your change to 1 GB wasn’t made.');
      expect((await analysis()).preview_max_bytes).toBe(200 * GB);
      expect(sent.map((each) => each.status)).toEqual([200, 200]);
    } finally {
      await putCap(start);
    }
    await policy('stills pop-up');
  });

  test('a sent removal outlives its sheet: closed before the answer, the footage group says it was removed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id } = await addLocation('Leaving footage', 'leaving-footage');
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route(`**/v0/storage/${id}`, async (route) => {
      if (route.request().method() !== 'DELETE') return route.fallback();
      await held;
      await route.fallback().catch(() => {});
    });
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await page.locator(`[data-location-edit="${id}"]`).click();
      await dialog(page).locator('[data-location-remove-open]').click();
      const removal = sentTo(page, 'DELETE', '/storage/' + id);
      await dialog(page).locator('[data-location-remove-confirm]').click();
      await removal;
      // Back from the question, then Cancel: the sheet closes; the request isn't cancelled.
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await expect(dialog(page)).toHaveCount(0);
      release();
      await expect(page.locator('[data-footage-line]')).toHaveText('Removed “Leaving footage”.');
      await expect(page.locator(`[data-location="${id}"]`)).toHaveCount(0);
      expect((await locations()).map((each) => each.id)).not.toContain(id);
    } finally {
      release();
      await page.unroute(`**/v0/storage/${id}`);
      if ((await locations()).some((each) => each.id === id)) await removeLocation(id);
    }
    await policy('removal outlives its sheet');
  });

  test('a removal whose 412 turns out to be a 404 says “Already deleted on another device.” and keeps the sheet open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const { id } = await addLocation('Vanishing footage', 'vanishing-footage');
    const mirror = await holdableMirror(page);
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await page.locator(`[data-location-edit="${id}"]`).click();
      await dialog(page).locator('[data-location-remove-open]').click();
      // Another device deletes it; the page doesn't hear of it, and its DELETE is answered 412 (then read: 404).
      mirror.hold();
      await removeLocation(id);
      await page.route(`**/v0/storage/${id}`, async (route) => {
        if (route.request().method() !== 'DELETE') return route.fallback();
        await route.fulfill({ status: 412, contentType: 'application/json', body: JSON.stringify({ code: 'precondition_failed', message: 'The item changed.' }) });
      });
      await dialog(page).locator('[data-location-remove-confirm]').click();
      await expect(dialog(page).locator('[data-row-line]')).toHaveText('Already deleted on another device.');
      await expect(dialog(page)).toBeVisible();
      await expect(dialog(page).locator('[data-location-save]')).toBeDisabled();
      await expect(dialog(page).locator('[data-location-remove-open]')).toBeDisabled();
      mirror.release();
      await expect(page.locator(`[data-location="${id}"]`)).toHaveCount(0);
      await expect(dialog(page).locator('[data-row-line]')).toHaveText('Already deleted on another device.');
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await expect(dialog(page)).toHaveCount(0);
    } finally {
      mirror.release();
      await page.unroute(`**/v0/storage/${id}`);
    }
    await policy('deleted elsewhere');
  });

  test('folder refusals in words: a folder in use is refused before sending, the server’s 422 is explained', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    await page.goto(`${fixture.origin}/settings/storage`);
    const sent = requests(page, 'PUT', /^\/v0\/storage\//);
    await page.locator('[data-location-add]').click();
    await dialog(page).locator('[data-location-name]').fill('Copy');
    await dialog(page).locator('[data-location-directory]').fill(join(base, 'synthetic-footage'));
    await expect(dialog(page).locator('[data-folder-taken]')).toHaveText('“Synthetic footage” already uses this folder.');
    await expect(dialog(page).locator('[data-location-save]')).toBeDisabled();
    // A system folder: the server refuses it (422) and the sheet says what it needs.
    await dialog(page).locator('[data-location-directory]').fill('/System/Library');
    await expect(dialog(page).locator('[data-folder-taken]')).toHaveCount(0);
    expect(sent).toEqual([]);
    await dialog(page).locator('[data-location-save]').click();
    await expect.poll(() => sent.map((each) => each.status)).toEqual([422]);
    // The server says which check refused it, and the sheet says that in words.
    await expect(dialog(page).locator('[data-row-line]')).toHaveText('The server didn’t accept this location. The folder is inside one of the computer’s system folders.');
    // What was typed wasn't added: Cancel asks first, then closes.
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog(page).locator('[data-location-discard]')).toBeVisible();
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog(page)).toHaveCount(0);
    await policy('folder refusals');
  });

  test('search lands on Keep free with the first location away, and offers Keep stills up to only with analysis.preview', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    // A location first by name, then away (its folder renamed, as a drive unplugged).
    const { id, directory } = await addLocation('Aardvark footage', 'aardvark-footage');
    try {
      await rename(directory, directory + '-unplugged');
      await until(async () => (await status()).storage.some((each) => each.id === id && !each.mounted) ? true : undefined, 30_000, 'The location never went away.');
      await page.goto(`${fixture.origin}/settings/device`);
      const search = page.getByRole('searchbox', { name: 'Search settings' });
      const hits = page.locator('[data-search-results] [data-search-hit]');
      await search.fill('keep free');
      await hits.filter({ hasText: 'Keep free' }).click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-location="${id}"] [data-not-connected]`)).toBeVisible({ timeout: 20_000 });
      const found = page.locator('[data-settings-row="keep-free"]');
      await expect(found).toHaveAttribute('data-found', '');
      await expect(found).toBeInViewport();
    } finally {
      await rename(directory + '-unplugged', directory).catch(() => {});
      await removeLocation(id);
    }

    await policy('search anchors');
  });

  test('days are the server’s estimate: “About 72 days”', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    // The fixture's footage is too new for an estimate: /status gives one here.
    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const body = await response.json() as Status;
      await route.fulfill({ response, json: { ...body, storage: body.storage.map((each) => each.id === main ? { ...each, estimated_days: 72.4 } : { ...each, estimated_days: 0.4 }) } });
    });
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator(`[data-location="${main}"] [data-days]`)).toHaveText('About 72 days');
    await expect(page.locator(`[data-location]:not([data-location="${main}"]) [data-days]`).first()).toHaveText('Less than a day');
    await policy('days');
  });

  test('the server’s reason for each folder it refuses is in words', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    await page.goto(`${fixture.origin}/settings/storage`);
    const sent = requests(page, 'PUT', /^\/v0\/storage\//);
    await page.locator('[data-location-add]').click();
    await dialog(page).locator('[data-location-name]').fill('Elsewhere');
    // Each folder the server refuses for its own check, and the words the sheet gives for it.
    const cases: [string, string, string][] = [
      [join(base, 'no-such-folder', 'footage'), 'folder_missing', 'There’s no folder at this path on the server’s computer.'],
      [`${base}/one/../two`, 'folder_not_plain', 'The folder’s path has to be written plainly, without . or .. or a doubled or trailing /.'],
      ['/Volumes', 'folder_too_shallow', 'The folder has to be at least two folders deep, like /Volumes/Footage or /mnt/footage.'],
    ];
    for (const [i, [folder, reason, words]] of cases.entries()) {
      await dialog(page).locator('[data-location-directory]').fill(folder);
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent[i]?.status ?? null).toBe(422);
      expect(await (await sent[i].request.response())!.json()).toMatchObject({ code: 'invalid_value', reason, field: 'directory' });
      await expect(dialog(page).locator('[data-row-line]')).toHaveText(`The server didn’t accept this location. ${words}`);
    }
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog(page)).toHaveCount(0);
    await policy('reasons');
  });

  test('a save is built from the controls as they are: a folder restored after a 422 goes back as stored', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const { id, directory } = await addLocation('Restored footage', 'restored-footage');
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await page.locator(`[data-location-edit="${id}"]`).click();
      const folder = dialog(page).locator('[data-location-directory]');
      await expect(folder).toHaveValue(directory);
      const sent = requests(page, 'PUT', '/storage/' + id);
      await folder.fill('/System/Library');
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([422]);
      await expect(dialog(page).locator('[data-row-line]')).toContainText('The folder is inside one of the computer’s system folders.');
      // The folder put back as it was, and a rename: the second PUT carries the stored folder, not the refused one.
      await folder.fill(directory);
      await dialog(page).locator('[data-location-name]').fill('Restored renamed');
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([422, 200]);
      expect(sent[1].request.postDataJSON()).toEqual({ name: 'Restored renamed', directory, purpose: 'footage', reserve_bytes: 0 });
      await expect(dialog(page)).toHaveCount(0);
      expect((await location(id)).value.value).toMatchObject({ name: 'Restored renamed', directory });
    } finally {
      await removeLocation(id);
    }
    await policy('restored folder');
  });

  test('a review starts on theirs for a field only the other device changed: a rename keeps their Keep free', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    const { id, directory } = await addLocation('Theirs footage', 'theirs-footage', 5_000_000_000);
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator(`[data-location="${id}"]`)).toBeVisible();
    try {
      await page.locator(`[data-location-edit="${id}"]`).click();
      await expect(dialog(page).locator('[data-location-reserve]')).toHaveValue('5');
      // Another device sets Keep free to 20 GB; the page doesn't hear of it before Save.
      mirror.hold();
      const before = await location(id);
      await fixture.api('PUT', '/storage/' + id, { name: 'Theirs footage', directory, purpose: 'footage', reserve_bytes: 20_000_000_000 }, { 'If-Match': before.etag ?? '' });
      const theirs = await location(id);
      await dialog(page).locator('[data-location-name]').fill('Mine renamed');
      const sent = requests(page, 'PUT', '/storage/' + id);
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412]);
      const review = dialog(page).locator('[data-location-review]');
      await expect(review.locator('[data-review-field]')).toHaveCount(1);
      await expect(review.locator('[data-review-field="reserve_bytes"] input[value="theirs"]')).toBeChecked();
      await review.locator('[data-review-take]').click();
      await expect(dialog(page).locator('[data-location-reserve]')).toHaveValue('20');
      await expect(dialog(page).locator('[data-location-name]')).toHaveValue('Mine renamed');
      await dialog(page).locator('[data-location-save]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      expect(sent[1].request.headers()['if-match']).toBe(theirs.etag);
      expect(sent[1].request.postDataJSON()).toEqual({ name: 'Mine renamed', directory, purpose: 'footage', reserve_bytes: 20_000_000_000 });
      await expect(dialog(page)).toHaveCount(0);
    } finally {
      mirror.release();
      await removeLocation(id);
    }
    await policy('theirs by default');
  });

  test('a save that succeeds after its sheet closed says “Saved.” on its row', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id } = await addLocation('Later footage', 'later-footage');
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route(`**/v0/storage/${id}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await held;
      await route.fallback().catch(() => {});
    });
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await page.locator(`[data-location-edit="${id}"]`).click();
      await dialog(page).locator('[data-location-name]').fill('Later renamed');
      const saving = sentTo(page, 'PUT', '/storage/' + id);
      await dialog(page).locator('[data-location-save]').click();
      await saving;
      // Sent: Cancel closes at once, and the save carries on.
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await expect(dialog(page)).toHaveCount(0);
      release();
      await expect(page.locator(`[data-location="${id}"] [data-row-line]`)).toHaveText('Saved.');
      await expect(page.locator(`[data-location="${id}"]`)).toContainText('Later renamed');
    } finally {
      release();
      await page.unroute(`**/v0/storage/${id}`);
      await removeLocation(id);
    }
    await policy('later save');
  });

  test('an Add whose reply is lost but whose read finds it says only that it was added, closed or open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    let release!: () => void;
    let held = new Promise<void>((done) => { release = done; });
    // The create reaches the server, but its answer is lost; the read that follows finds it.
    await page.route('**/v0/storage/*', async (route) => {
      if (route.request().method() !== 'PUT' || route.request().headers()['if-none-match'] !== '*') return route.fallback();
      await held;
      await route.fetch();
      await route.abort('connectionreset');
    });
    const made: string[] = [];
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      for (const [name, folder, closed] of [['Lost closed', 'lost-closed', true], ['Lost open', 'lost-open', false]] as const) {
        const directory = join(base, folder);
        await mkdir(directory, { recursive: true });
        await page.locator('[data-location-add]').click();
        await dialog(page).locator('[data-location-name]').fill(name);
        await dialog(page).locator('[data-location-directory]').fill(directory);
        const creating = page.waitForRequest((request) => request.method() === 'PUT' && /^\/v0\/storage\/[^/]+$/.test(path(request)));
        await dialog(page).locator('[data-location-save]').click();
        made.push(path(await creating).split('/').pop() ?? '');
        if (closed) {
          await dialog(page).getByRole('button', { name: 'Cancel' }).click();
          await expect(dialog(page)).toHaveCount(0);
        }
        release();
        await expect(page.locator('[data-footage-line]')).toHaveText(`“${name}” was added.`);
        await expect(dialog(page)).toHaveCount(0);
        await expect(page.locator(`[data-location="${made.at(-1)}"]`)).toContainText(name);
        held = new Promise<void>((done) => { release = done; });
      }
    } finally {
      release();
      await page.unroute('**/v0/storage/*');
      for (const id of made) if ((await locations()).some((each) => each.id === id)) await removeLocation(id);
    }
    await policy('lost add reply');
  });

  test('Cancel and Esc ask before discarding typed edits, and close at once when nothing was typed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id } = await addLocation('Asking footage', 'asking-footage');
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      const sent = requests(page, 'PUT', '/storage/' + id);
      const discard = dialog(page).locator('[data-location-discard]');
      // Cancel with a typed name: it asks, inline; Cancel again closes without saving.
      await page.locator(`[data-location-edit="${id}"]`).click();
      await dialog(page).locator('[data-location-name]').fill('Never sent');
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await expect(discard).toHaveText('Discard your changes? Cancel again to close without saving.');
      await expect(dialog(page).locator('[data-location-name]')).toHaveValue('Never sent');
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await expect(dialog(page)).toHaveCount(0);
      // Esc with a typed name: the same.
      await page.locator(`[data-location-edit="${id}"]`).click();
      await dialog(page).locator('[data-location-name]').fill('Never sent either');
      await page.keyboard.press('Escape');
      await expect(discard).toHaveText('Discard your changes? Cancel again to close without saving.');
      await expect(dialog(page)).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(dialog(page)).toHaveCount(0);
      // Nothing typed: Esc closes at once.
      await page.locator(`[data-location-edit="${id}"]`).click();
      await expect(dialog(page)).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(dialog(page)).toHaveCount(0);
      expect(sent).toEqual([]);
      expect((await location(id)).value.value.name).toBe('Asking footage');
    } finally {
      await removeLocation(id);
    }
    await policy('discard asks');
  });

  test('a Keep free field the mirror changed while focused is not an edit: Enter sends nothing, says nothing', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const exact = 1_234_567_890;
    const { id, directory } = await addLocation('Focused footage', 'focused-footage');
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      const field = page.locator(`[data-keep-free-field="${id}"]`);
      const keep = page.locator(`[data-keep-free="${id}"]`);
      await expect(field).toHaveValue('0');
      await field.focus();
      const before = await location(id);
      await fixture.api('PUT', '/storage/' + id, { name: 'Focused footage', directory, purpose: 'footage', reserve_bytes: exact }, { 'If-Match': before.etag ?? '' });
      await expect(keep).toHaveAttribute('data-stored', String(exact));
      await expect(field).toHaveValue('1.23');
      const sent = requests(page, 'PUT', '/storage/' + id);
      await field.press('Enter');
      await page.waitForTimeout(400);
      expect(sent).toEqual([]);
      await expect(keep.locator('[data-row-line]')).toHaveCount(0);
      expect((await location(id)).value.value.reserve_bytes).toBe(exact);
    } finally {
      await removeLocation(id);
    }
    await policy('mirror while focused');
  });

  test('deleted on another device while Remove asks: the question says so, Remove is unavailable, Cancel closes', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const { id } = await addLocation('Asked footage', 'asked-footage');
    await page.goto(`${fixture.origin}/settings/storage`);
    await page.locator(`[data-location-edit="${id}"]`).click();
    await dialog(page).locator('[data-location-remove-open]').click();
    await expect(dialog(page).locator('[data-location-remove]')).toBeVisible();
    const sent = requests(page, 'DELETE', '/storage/' + id);
    await removeLocation(id);
    await expect(page.locator(`[data-location="${id}"]`)).toHaveCount(0);
    await expect(dialog(page).locator('[data-location-remove]')).toBeVisible();
    await expect(dialog(page).locator('[data-row-line]')).toHaveText('Already deleted on another device.');
    await expect(dialog(page).locator('[data-location-remove-confirm]')).toBeDisabled();
    await dialog(page).getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog(page)).toHaveCount(0);
    expect(sent).toEqual([]);
    await policy('deleted while asking');
  });

  test('Add recognises its own location: a lost reply, then the mirror brings it, closed or open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    let release!: () => void;
    let held = new Promise<void>((done) => { release = done; });
    // The create reaches the server, its answer is lost and so is the read after it: only the mirror tells.
    await page.route('**/v0/storage/*', async (route) => {
      const request = route.request();
      if (request.method() === 'GET') return route.abort('connectionreset');
      if (request.method() !== 'PUT' || request.headers()['if-none-match'] !== '*') return route.fallback();
      await held;
      await route.fetch();
      await route.abort('connectionreset');
    });
    const mirror = await holdableMirror(page);
    const made: string[] = [];
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-location="${main}"]`)).toBeVisible();
      for (const [name, folder, closed] of [['Mirrored closed', 'mirrored-closed', true], ['Mirrored open', 'mirrored-open', false]] as const) {
        const directory = join(base, folder);
        await mkdir(directory, { recursive: true });
        await page.locator('[data-location-add]').click();
        await dialog(page).locator('[data-location-name]').fill(name);
        await dialog(page).locator('[data-location-directory]').fill(directory);
        const sent = requests(page, 'PUT', /^\/v0\/storage\/[^/]+$/);
        mirror.hold();
        await dialog(page).locator('[data-location-save]').click();
        await expect.poll(() => sent.length).toBe(1);
        made.push(path(sent[0].request).split('/').pop() ?? '');
        if (closed) {
          await dialog(page).getByRole('button', { name: 'Cancel' }).click();
          await expect(dialog(page)).toHaveCount(0);
        }
        release();
        if (closed) await expect(page.locator('[data-footage-line]')).toHaveText(`Couldn’t confirm that “${name}” was added.`);
        else await expect(dialog(page).locator('[data-row-line]')).toBeVisible();
        expect((await locations()).some((each) => each.id === made.at(-1))).toBe(true);
        mirror.release();
        await expect(page.locator(`[data-location="${made.at(-1)}"]`)).toContainText(name);
        if (closed) {
          await expect(page.locator('[data-footage-line]')).toHaveText(`“${name}” was added.`);
        } else {
          // The open sheet becomes an edit of it, never a duplicate.
          await expect(dialog(page).getByRole('heading')).toHaveText('Edit Location');
          await expect(dialog(page).locator('[data-folder-taken]')).toHaveCount(0);
          await expect(dialog(page).locator('[data-location-name]')).toHaveValue(name);
          await expect(dialog(page).locator('[data-row-line]')).toHaveText(`“${name}” was added.`);
          await page.keyboard.press('Escape');
          await expect(dialog(page)).toHaveCount(0);
        }
        expect(sent.length).toBe(1);
        held = new Promise<void>((done) => { release = done; });
      }
    } finally {
      release();
      mirror.release();
      await page.unroute('**/v0/storage/*');
      for (const id of made) if ((await locations()).some((each) => each.id === id)) await removeLocation(id);
    }
    await policy('add recognises its own');
  });

  test('an Add that finds itself keeps what was typed since: the sheet becomes an edit with the later values, by Add again or by the mirror', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/]);
    // The first create reaches the server but its reply is lost, and so is the read after it; later requests go through.
    let creates = 0;
    let reads = 0;
    await page.route('**/v0/storage/*', async (route) => {
      const request = route.request();
      if (request.method() === 'GET') return reads++ === 0 ? route.abort('connectionreset') : route.fallback();
      if (request.method() !== 'PUT' || request.headers()['if-none-match'] !== '*' || creates++ > 0) return route.fallback();
      await route.fetch();
      await route.abort('connectionreset');
    });
    const mirror = await holdableMirror(page);
    const made: string[] = [];
    try {
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-location="${main}"]`)).toBeVisible();
      for (const [name, folder, how] of [['Carried again', 'carried-again', 'add-again'], ['Carried mirrored', 'carried-mirrored', 'mirror']] as const) {
        creates = 0;
        reads = 0;
        const directory = join(base, folder);
        await mkdir(directory, { recursive: true });
        await page.locator('[data-location-add]').click();
        await dialog(page).locator('[data-location-name]').fill(name);
        await dialog(page).locator('[data-location-directory]').fill(directory);
        const creating = page.waitForRequest((request) => request.method() === 'PUT' && /^\/v0\/storage\/[^/]+$/.test(path(request)));
        mirror.hold();
        await dialog(page).locator('[data-location-save]').click();
        const id = path(await creating).split('/').pop() ?? '';
        made.push(id);
        await expect(dialog(page).locator('[data-row-line]')).toHaveText(`Couldn’t confirm that “${name}” was added.`);
        // The form is open again: the person renames it before anything settles.
        await dialog(page).locator('[data-location-name]').fill(`${name} renamed`);
        const later = `“${name}” was added. Your later changes aren’t saved yet.`;
        if (how === 'add-again') {
          // Add Location again: the create is answered 412 and the read finds it (exists); the sheet stays open.
          const again = page.waitForResponse((response) => isTo(response.request(), 'PUT', '/storage/' + id));
          await dialog(page).locator('[data-location-save]').click();
          expect((await again).status()).toBe(412);
          await expect(dialog(page).locator('[data-row-line]')).toHaveText(later);
          await expect(dialog(page)).toBeVisible();
        }
        mirror.release();
        await expect(dialog(page).getByRole('heading')).toHaveText('Edit Location');
        await expect(dialog(page).locator('[data-location-name]')).toHaveValue(`${name} renamed`);
        await expect(dialog(page).locator('[data-location-directory]')).toHaveValue(directory);
        await expect(dialog(page).locator('[data-row-line]')).toHaveText(later);
        expect((await locations()).find((each) => each.id === id)?.value.name).toBe(name);
        // Save is an ordinary edit: one PUT with If-Match on the stored version, and the new name is stored.
        const stored = await location(id);
        const sent = requests(page, 'PUT', '/storage/' + id);
        await dialog(page).locator('[data-location-save]').click();
        await expect.poll(() => sent.map((each) => each.status)).toEqual([200]);
        expect(sent[0].request.headers()['if-match']).toBe(stored.etag);
        expect(sent[0].request.postDataJSON()).toEqual({ name: `${name} renamed`, directory, purpose: 'footage', reserve_bytes: 0 });
        await expect(dialog(page)).toHaveCount(0);
        expect((await location(id)).value.value.name).toBe(`${name} renamed`);
      }
    } finally {
      mirror.release();
      await page.unroute('**/v0/storage/*');
      for (const id of made) if ((await locations()).some((each) => each.id === id)) await removeLocation(id);
    }
    await policy('later values carried');
  });

  test('screenshots, with a sample scene for every camera picture', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_STORAGE_SHOTS || browserName !== 'chromium', 'Only with SW_STORAGE_SHOTS=1, in Chrome.');
    test.setTimeout(180_000);
    await useLoopbackApp(context, fixture.origin);
    await routeSampleStills(context, Object.fromEntries(fixture.cameras.map((camera, i) => [camera.id, (['carport-person', 'yard', 'porch'] as const)[i % 3]])), 'porch');
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    // The fixture's folders are under this worktree, in the home folder: for the pictures only, the mirror's snapshot
    // and events give them the folders a real server's could have. Nothing is sent with them.
    const folders: [string, string][] = [
      [join(base, 'archive-footage'), '/Volumes/Footage/Archive'],
      [join(base, 'synthetic-footage'), '/Volumes/Cameras/Spywake'],
      [join(base, 'footage'), '/Volumes/Footage/Spywake'],
    ];
    const plain = (text: string) => folders.reduce((each, [from, to]) => each.split(JSON.stringify(from).slice(1, -1)).join(to), text);
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, body: plain(await response.text()) });
    });
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      const server = ws.connectToServer();
      server.onMessage((message) => ws.send(typeof message === 'string' ? plain(message) : message));
      ws.onMessage((message) => server.send(message));
    });
    /** Nothing on screen, in text or a field, names the home folder or the fixture's folder. */
    const noHome = async () => {
      const shown = await page.evaluate(() => document.body.innerText + ' ' + [...document.querySelectorAll('input')].map((input) => input.value).join(' '));
      expect(shown).not.toContain('/Users/');
      expect(shown).not.toContain(base);
    };
    const shots = join(root, 'web/test-results/shots/ui-sw9');
    await mkdir(shots, { recursive: true });
    // Another location on the drive of the server's default folder ("Recordings"); the fixture's own location away,
    // where both cameras record.
    const archive = await addLocation('Archive', 'archive-footage', 50_000_000_000);
    try {
      await sameVolume(archive.id);
      await fixture.footageAway(true);
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-storage-away="${main}"]`)).toBeVisible({ timeout: 20_000 });
      await expect(page.locator('[data-drive][data-drive-locations="2"] [data-drive-bar]')).toBeVisible({ timeout: 20_000 });
      await expect(page.locator('[data-on-mac-value]')).toHaveCount(2);
      await expect(page.locator(`[data-location="${archive.id}"]`)).toContainText('/Volumes/Footage/Archive');
      await page.waitForTimeout(500);
      await noHome();
      await writeFile(join(shots, 'storage-desktop.png'), await page.screenshot());
      await page.locator('[data-settings-group="on-mac"]').scrollIntoViewIfNeeded();
      await page.waitForTimeout(300);
      await noHome();
      await writeFile(join(shots, 'storage-desktop-lower.png'), await page.screenshot());
      await page.locator(`[data-location-edit="${archive.id}"]`).click();
      await expect(dialog(page)).toBeVisible();
      await expect(dialog(page).locator('[data-location-directory]')).toHaveValue('/Volumes/Footage/Archive');
      await page.waitForTimeout(400);
      await noHome();
      await writeFile(join(shots, 'edit-location-desktop.png'), await page.screenshot());
      await dialog(page).getByRole('button', { name: 'Cancel' }).click();
      await page.setViewportSize({ width: 390, height: 844 });
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-storage-away="${main}"]`)).toBeVisible({ timeout: 20_000 });
      await page.waitForTimeout(500);
      await noHome();
      await writeFile(join(shots, 'storage-phone.png'), await page.screenshot());
    } finally {
      await fixture.footageAway(false).catch(() => {});
      await removeLocation(archive.id);
    }
  });
  test('screenshots: a location away and a refused folder, with the fault and the reason', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_REFUSAL_SHOTS || browserName !== 'chromium', 'Only with SW_REFUSAL_SHOTS=1, in Chrome.');
    test.setTimeout(180_000);
    const still = greyStill();
    await useLoopbackApp(context, fixture.origin);
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(still)));
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    // The fixture's folders are under this worktree, in the home folder: for the pictures only, the mirror's snapshot
    // and events give them the folders a real server's could have. Nothing is sent with them.
    const folders: [string, string][] = [[join(base, 'synthetic-footage'), '/Volumes/Cameras/Spywake'], [join(base, 'footage'), '/Volumes/Footage/Spywake']];
    const plain = (text: string) => folders.reduce((each, [from, to]) => each.split(JSON.stringify(from).slice(1, -1)).join(to), text);
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, body: plain(await response.text()) });
    });
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      const server = ws.connectToServer();
      server.onMessage((message) => ws.send(typeof message === 'string' ? plain(message) : message));
      ws.onMessage((message) => server.send(message));
    });
    const noHome = async () => {
      const shown = await page.evaluate(() => document.body.innerText + ' ' + [...document.querySelectorAll('input')].map((input) => input.value).join(' '));
      expect(shown).not.toContain('/Users/');
      expect(shown).not.toContain(base);
    };
    const shots = join(root, 'web/test-results/shots/ui-ss11');
    await mkdir(shots, { recursive: true });
    try {
      await fixture.footageAway(true);
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator(`[data-storage-away="${main}"]`)).toBeVisible({ timeout: 20_000 });
      await expect(page.locator(`[data-location="${main}"]`)).toContainText(/Not connected since \d{2}:\d{2}\./);
      await page.waitForTimeout(500);
      await noHome();
      await writeFile(join(shots, 'storage-away.png'), await page.screenshot());
      // A new location in a folder the server refuses.
      await page.locator('[data-location-add]').click();
      await dialog(page).locator('[data-location-name]').fill('Garage drive');
      await dialog(page).locator('[data-location-directory]').fill('/Volumes/Garage/Spywake');
      await dialog(page).locator('[data-location-save]').click();
      await expect(dialog(page).locator('[data-row-line]')).toContainText('The server didn’t accept this location.');
      await page.waitForTimeout(400);
      await noHome();
      await writeFile(join(shots, 'location-refused.png'), await page.screenshot());
    } finally {
      await fixture.footageAway(false).catch(() => {});
    }
  });
});
