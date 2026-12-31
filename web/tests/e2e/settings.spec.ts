import { readFile } from 'node:fs/promises';
import { expect, test, type BrowserContext, type Cookie, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_User, Item_for_Viewing, Viewing } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, frameRefused } from './sample-stills';

// The Settings frame, in Chrome and WebKit, against
// the fixture server built with its test hooks: the sidebar, search, phone navigation, the banner while the server
// isn't answering, and an admin's deep link with an open sheet during demotion while an admin answer is still on its
// way. Every context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted.
// Nothing here saves or opens a picture of a camera: assertions read the address, attributes and text.

type TestWindow = Window & { __cspViolations?: string[]; __sameDocument?: number };

const SERVER_SECTIONS = ['cameras', 'recording', 'detection', 'notifications', 'viewing', 'storage', 'people', 'server'];
const links = (page: Page) => page.locator('nav[data-settings-nav] a[data-settings-link]');
const link = (page: Page, id: string) => page.locator(`nav[data-settings-nav] a[data-settings-link="${id}"]`);
const settingsPage = (page: Page, id: string) => page.locator(`[data-settings-page="${id}"]`);
const search = (page: Page) => page.getByRole('searchbox', { name: 'Search settings' });
const banner = (page: Page) => page.locator('[data-offline-banner]');

/**
 * The event socket with its messages to the page held while `hold()` is on, so the page hears no change the server
 * makes; `deliver(until)` lets the held messages through up to and including the first that `until` matches, and
 * `release()` lets every one through and holds no more. `drop()` closes the socket and refuses it until `restore()`.
 */
async function holdableMirror(page: Page) {
  let held = false;
  let blocked = false;
  const sockets: WebSocketRoute[] = [];
  const queue: { text: string; send: () => void }[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    if (blocked) {
      ws.close();
      return;
    }
    sockets.push(ws);
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (held) queue.push({ text: String(message), send: () => ws.send(message) });
      else ws.send(message);
    });
  });
  return {
    hold() { held = true; },
    deliver(until: (text: string) => boolean) {
      const at = queue.findIndex((each) => until(each.text));
      if (at < 0) throw new Error('No held message matches.');
      for (const each of queue.splice(0, at + 1)) each.send();
    },
    held: () => queue.map((each) => each.text),
    async drop() {
      blocked = true;
      for (const ws of sockets.splice(0)) await ws.close();
    },
    restore() { blocked = false; },
    release() {
      held = false;
      for (const each of queue.splice(0)) each.send();
    },
  };
}

/**
 * Collects content-policy violations, `<style>` elements, page errors and console errors (apart from a frame look
 * refused, `frameRefused`); `check` expects none.
 */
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
    if (message.type() === 'error' && !frameRefused(text, message.location().url) && !allowed.some((pattern) => pattern.test(text))) {
      errors.push(`console: ${text}`);
    }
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

const stamp = (page: Page) => page.evaluate(() => { (window as TestWindow).__sameDocument = 7; });
const sameDocument = async (page: Page) => expect(await page.evaluate(() => (window as TestWindow).__sameDocument)).toBe(7);

test.describe('settings frame', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    // Settings → Cameras shows stills: wait until the server reads them (they answer 503 just after it starts).
    await fixture.picturesReadable();
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
  }

  test('the sidebar: This server’s sections in order with the camera count, then This device; each section at its address; the keys', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings`);
    // On a wide screen /settings opens the first section.
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeVisible();
    await expect(link(page, 'cameras')).toHaveAttribute('aria-current', 'page');
    expect(await links(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-settings-link')))).toEqual([...SERVER_SECTIONS, 'device']);
    // One heading, This server's: This device stands on its own under it, with no heading of the same name above it.
    await expect(page.locator('nav[data-settings-nav] h2')).toHaveText(['This server']);
    await expect(page.locator('[data-settings-part="device"] a[data-settings-link]')).toHaveText(['This device']);
    await expect(link(page, 'cameras').locator('[data-attention-count]')).toHaveText('2');
    await expect(link(page, 'cameras')).toHaveAccessibleName('Cameras 2');
    // Today's camera list is the Cameras section.
    await expect(settingsPage(page, 'cameras').locator('[data-settings-section="cameras"] [data-settings-camera]')).toHaveCount(2);
    await stamp(page);

    // Server has its page (settings-server.spec.ts tests it).
    await link(page, 'server').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/server`);
    await expect(page.getByRole('heading', { level: 1, name: 'Server' })).toBeVisible();
    await expect(settingsPage(page, 'server').locator('[data-settings-group="about"] [data-settings-row="version"]')).toBeVisible();
    await expect(settingsPage(page, 'server').locator('[data-coming-later]')).toHaveCount(0);
    await sameDocument(page);
    // Recording has its page.
    await link(page, 'recording').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/recording`);
    await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
    await expect(settingsPage(page, 'recording').locator('[data-settings-group="defaults"] [data-settings-row="record"]')).toBeVisible();
    await expect(settingsPage(page, 'recording').locator('[data-coming-later]')).toHaveCount(0);
    await expect(link(page, 'recording')).toHaveAttribute('aria-current', 'page');
    await sameDocument(page);

    // ↑ and ↓ move through the sidebar.
    await link(page, 'recording').focus();
    await page.keyboard.press('ArrowDown');
    await expect(page).toHaveURL(`${fixture.origin}/settings/detection`);
    await expect(link(page, 'detection')).toBeFocused();
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);

    // Storage is built (settings-storage.spec.ts tests it).
    await link(page, 'storage').click();
    await expect(page.getByRole('heading', { level: 1, name: 'Storage' })).toBeVisible();
    await expect(settingsPage(page, 'storage').locator('[data-storage-page]')).toBeVisible();
    await expect(settingsPage(page, 'storage').locator('[data-coming-later]')).toHaveCount(0);
    // Viewing shows the example, box rules and plain motion controls.
    await link(page, 'viewing').click();
    await expect(page.getByRole('heading', { level: 1, name: 'Viewing' })).toBeVisible();
    const viewingRows = settingsPage(page, 'viewing').locator('[data-settings-row]');
    await expect(viewingRows).toHaveCount(6);
    expect(await viewingRows.evaluateAll((rows) => rows.map((row) => row.getAttribute('data-settings-row'))))
      .toEqual(['not-moving', 'not-moving-labels', 'labels', 'tile-boxes', 'plain-motion', 'plain-motion-tiles']);
    await expect(settingsPage(page, 'viewing').locator('[data-settings-row="plain-motion"] input[type="radio"]')).toHaveCount(3);
    await expect(settingsPage(page, 'viewing').locator('[data-viewing-example] [data-viewing-camera]')).toBeVisible();
    await expect(settingsPage(page, 'viewing').locator('[data-coming-later]')).toHaveCount(0);

    // This device holds what this browser keeps.
    await link(page, 'device').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await expect(settingsPage(page, 'device').locator('[data-settings-row="tile-activity"]')).toBeVisible();

    // An address Settings doesn't have says so inside Settings.
    await page.goto(`${fixture.origin}/settings/devices/this`);
    await expect(page.getByRole('heading', { level: 1, name: 'Nothing in Settings at this address' })).toBeVisible();

    // ⌘, (Ctrl+, elsewhere) opens Settings from another screen.
    await page.goto(`${fixture.origin}/`);
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await page.keyboard.press('ControlOrMeta+Comma');
    await expect(page).toHaveURL(`${fixture.origin}/settings`);
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeVisible();
    await check('sidebar');
  });

  test('This device has the groups, rows, words and defaults the Mac and iOS app has, and nothing draws a ring round a focused control', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const shared = JSON.parse(await readFile(new URL('../../../shared-fixtures/device-settings.json', import.meta.url), 'utf8')) as {
      groups: { title: string; rows: { id: string; title: string; help: string; default: unknown }[] }[] };
    await page.goto(`${fixture.origin}/settings/device`);
    const device = settingsPage(page, 'device');
    const shown = () => device.locator('[data-settings-group]').evaluateAll((groups) => groups.map((group) => ({
      title: group.querySelector('h2')?.textContent,
      rows: [...group.querySelectorAll('[data-settings-row]')].map((row) => ({
        id: row.getAttribute('data-settings-row'), title: row.querySelector('.title')?.textContent, help: row.querySelector('.help')?.textContent,
      })),
    })));
    const named = shared.groups.map((group) => ({ title: group.title, rows: group.rows.map(({ id, title, help }) => ({ id, title, help })) }));
    await expect.poll(async () => (await shown()).slice(0, -1)).toEqual(named);
    // Only the web's page has who is signed in here at its end; the app has a section of its own.
    expect((await shown()).at(-1)?.title).toBe('Account');

    // A new browser starts with the shared defaults.
    for (const row of shared.groups.flatMap((group) => group.rows)) {
      const at = device.locator(`[data-settings-row="${row.id}"]`);
      if (typeof row.default === 'boolean') await expect(at.getByRole('switch', { name: row.title, exact: true }), row.id).toBeChecked({ checked: row.default });
      else if (typeof row.default === 'string') await expect(at.getByRole('radio', { checked: true }), row.id).toHaveValue(row.default);
      else if (Array.isArray(row.default)) await expect(at.locator('[aria-pressed="true"]'), row.id).toHaveText(row.default as string[]);
    }

    // The keyboard's sheet, and back to its button, lighter than at rest and with no ring.
    const show = device.locator('[data-keys-show]');
    const look = () => show.evaluate((el) => ({ background: getComputedStyle(el).backgroundColor + getComputedStyle(el).backgroundImage, ring: getComputedStyle(el).outlineStyle }));
    const rest = await look();
    await show.focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-keys-sheet]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(show).toBeFocused();
    await expect.poll(async () => (await look()).background).not.toBe(rest.background);
    expect((await look()).ring).toBe('none');
    await check('this device');
  });

  /** Replaces fields of the server's Viewing, as an admin on another device would. */
  async function setViewing(change: Partial<Viewing>) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...current.value.value, ...change }, { 'If-Match': current.etag ?? '' });
  }
  const viewingNow = async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value;
  const SEED: Viewing = { not_moving: 'faint', labels: 'class', tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off', not_moving_labels: 'off' };

  test('Viewing: each box rule saves at once, the drawn example follows it, and another device’s change shows at once', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page);
    const pictures: URL[] = [];
    // The example's pictures only: the page chrome's own images (the brand mark, BRAND1) are not the example's.
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (request.resourceType() === 'image' && url.pathname.includes('/assets/drive-')) pictures.push(url);
    });
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = (id: string) => viewing.locator(`[data-settings-row="${id}"]`);
    const radio = (id: string, name: string) => row(id).getByRole('radio', { name, exact: true });
    const example = viewing.locator('[data-viewing-example] [data-viewing-camera]');
    const tile = viewing.locator('[data-viewing-example] [data-viewing-tile]');
    const caption = viewing.locator('[data-viewing-caption]');
    // The sample pictures are painted under the boxes, each loaded once from this server's own assets
    // (the page's policy is img-src 'self'; `check` fails on any refusal).
    await expect(example).toHaveAttribute('data-example-picture', 'painted');
    await expect(tile).toHaveAttribute('data-example-picture', 'painted');
    await expect(radio('not-moving', 'Faint')).toBeChecked();
    await expect(radio('labels', 'Class')).toBeChecked();
    await expect(radio('tile-boxes', 'From 320 px')).toBeChecked();
    await expect(radio('plain-motion', 'Faint mark')).toBeChecked();
    const stillLabels = viewing.getByRole('switch', { name: 'Labels when not moving', exact: true });
    // The person has a label while the parked car's faint box is quiet.
    await expect(example).toHaveAttribute('data-drawn', '2');
    await expect(example).toHaveAttribute('data-labels', 'PERSON');
    await expect(stillLabels).not.toBeChecked();
    await stillLabels.check();
    await expect.poll(async () => (await viewingNow()).not_moving_labels).toBe('on');
    await expect(example).toHaveAttribute('data-labels', /^(PERSON,VEHICLE|VEHICLE,PERSON)$/);
    await expect(caption).toContainText('the parked car, which hasn’t moved for 30 seconds, is drawn faintly.');

    // Things that aren't moving: Hidden. Saved at once, and the parked car leaves the example.
    await row('not-moving').getByRole('radio', { name: 'Hidden', exact: true }).click();
    await expect.poll(async () => (await viewingNow()).not_moving).toBe('hidden');
    await expect(example).toHaveAttribute('data-drawn', '1');
    await expect(example).toHaveAttribute('data-labels', 'PERSON');
    await expect(caption).toContainText('has no box.');
    await expect(stillLabels).toBeDisabled();
    await expect(stillLabels).toBeChecked();
    // Labels with the confidence.
    await row('labels').getByRole('radio', { name: 'Class and confidence', exact: true }).click();
    await expect.poll(async () => (await viewingNow()).labels).toBe('class_confidence');
    await expect(example).toHaveAttribute('data-labels', 'PERSON 91%');
    // Only the field changed; the others are as they were.
    expect(await viewingNow()).toMatchObject({ tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off', not_moving_labels: 'on' });

    // Another device turns boxes on grid tiles off: the page shows it at once, without a reload.
    await stamp(page);
    await setViewing({ tile_boxes: 'never' });
    await expect(radio('tile-boxes', 'Never')).toBeChecked();
    await expect(caption).toContainText('Grid tiles draw no boxes.');
    await sameDocument(page);
    await expect(viewing.locator('[data-row-line]')).toHaveCount(0);
    // Each picture was asked for once, however often the example was painted again.
    expect(pictures.map((url) => `${url.origin}${url.pathname.replace(/-[\w-]{8}\.webp$/, '.webp')}`).sort())
      .toEqual([`${fixture.origin}/assets/drive-person.webp`, `${fixture.origin}/assets/drive-wind.webp`]);
    await check('viewing');
    await setViewing(SEED);
  });

  test('Viewing: the example’s grid tile follows boxes on grid tiles and the tile switch, each saved at once', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = (id: string) => viewing.locator(`[data-settings-row="${id}"]`);
    const radio = (id: string, name: string) => row(id).getByRole('radio', { name, exact: true });
    const camera = viewing.locator('[data-viewing-example] [data-viewing-camera]');
    const tile = viewing.locator('[data-viewing-example] [data-viewing-tile]');
    const outline = viewing.locator('[data-viewing-example] [data-viewing-tile-outline]');
    const switchOf = viewing.getByRole('switch', { name: 'Plain motion lights tiles', exact: true });
    // From 320 px wide: the parked car's box on a 360 px tile, with no label (labels from 480 px); the tile unlit.
    await expect(tile).toHaveAttribute('data-example-picture', 'painted');
    await expect(tile).toHaveAttribute('data-drawn', '1');
    await expect(tile).toHaveAttribute('data-labels', '');
    await expect(outline).toHaveCount(0);

    // Never: saved at once, and the tile draws no boxes; the camera view still does.
    await radio('tile-boxes', 'Never').click();
    await expect.poll(async () => (await viewingNow()).tile_boxes).toBe('never');
    await expect(tile).toHaveAttribute('data-drawn', '0');
    await expect(camera).toHaveAttribute('data-drawn', '2');
    await radio('tile-boxes', 'From 320 px').click();
    await expect.poll(async () => (await viewingNow()).tile_boxes).toBe('from_320');
    await expect(tile).toHaveAttribute('data-drawn', '1');

    // The tile switch on: the tile's faint MOTION outline, as the grid draws it, for the plain motion in it.
    await switchOf.click();
    await expect.poll(async () => (await viewingNow()).plain_motion_tiles).toBe('on');
    await expect(outline).toBeVisible();
    await expect(viewing.locator('[data-viewing-tile-chip]')).toHaveText('Motion');
    // Plain motion hidden lights no tile; shown again, it does.
    await radio('plain-motion', 'Hidden').click();
    await expect.poll(async () => (await viewingNow()).plain_motion).toBe('hidden');
    await expect(outline).toHaveCount(0);
    await radio('plain-motion', 'Faint mark').click();
    await expect.poll(async () => (await viewingNow()).plain_motion).toBe('faint');
    await expect(outline).toBeVisible();
    await switchOf.click();
    await expect.poll(async () => (await viewingNow()).plain_motion_tiles).toBe('off');
    await expect(outline).toHaveCount(0);
    await check('viewing tile');
    await setViewing(SEED);
  });

  test('Viewing: on a tablet and on a wide desktop the example is stacked, the camera view over the grid tile and the line under both, with room', async ({ browser }) => {
    await setViewing(SEED);
    for (const viewport of [{ width: 768, height: 1024 }, { width: 1024, height: 768 }, { width: 1920, height: 1080 }]) {
      const tablet = await browser.newContext({ ignoreHTTPSErrors: true, viewport });
      const page = await tablet.newPage();
      await open(tablet, page, viewport);
      await page.goto(`${fixture.origin}/settings/viewing`);
      const example = settingsPage(page, 'viewing').locator('[data-viewing-example]');
      const caption = example.locator('[data-viewing-caption]');
      await expect(example.locator('[data-viewing-camera]')).toHaveAttribute('data-example-picture', 'painted');
      await expect(example.locator('[data-viewing-camera]')).toHaveAttribute('data-drawn', '2');
      const box = (await caption.boundingBox())!;
      const frame = (await example.boundingBox())!;
      // The look the owner approved, at every width: the camera view, the grid tile under it, the line under both,
      // each starting at the same left edge.
      const camera = (await example.locator('figure.camera').boundingBox())!;
      const tile = (await example.locator('figure.tile').boundingBox())!;
      expect(tile.y, `${viewport.width} px: tile under the camera view`).toBeGreaterThanOrEqual(camera.y + camera.height - 0.5);
      expect(box.y, `${viewport.width} px: line under the tile`).toBeGreaterThanOrEqual(tile.y + tile.height - 0.5);
      expect(Math.abs(tile.x - camera.x), `${viewport.width} px`).toBeLessThan(1);
      expect(Math.abs(box.x - camera.x), `${viewport.width} px`).toBeLessThan(1);
      // A line of reading width, inside the example, its words not spilling out of it.
      expect(box.width, `${viewport.width} px`).toBeGreaterThan(260);
      expect(box.x + box.width).toBeLessThanOrEqual(frame.x + frame.width + 0.5);
      expect(await caption.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 && el.scrollHeight <= el.clientHeight + 1)).toBe(true);
      // Every drawing inside the example too.
      for (const canvas of await example.locator('canvas').all()) {
        const drawn = (await canvas.boundingBox())!;
        expect(drawn.x + drawn.width).toBeLessThanOrEqual(frame.x + frame.width + 0.5);
      }
      await tablet.close();
    }
  });

  test('Viewing: a 412 goes through the engine: another field changed is sent again once and saved; the same field changed is not, with Change to', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page, [/Failed to load resource.*412/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = (id: string) => viewing.locator(`[data-settings-row="${id}"]`);
    await expect(row('not-moving').getByRole('radio', { name: 'Faint', exact: true })).toBeChecked();

    // Another admin changes the labels just before this page's write of things that aren't moving reaches the server.
    const puts: string[] = [];
    let other: Partial<Viewing> | null = { labels: 'class_confidence' };
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      puts.push(route.request().headers()['if-match'] ?? '');
      if (other) {
        await setViewing(other);
        other = null;
      }
      return route.continue();
    });
    await row('not-moving').getByRole('radio', { name: 'Shown', exact: true }).click();
    await expect.poll(async () => (await viewingNow()).not_moving).toBe('shown');
    // Sent twice: the first with the version the page had, refused; the second on the current item, saved. The other
    // admin's change is kept, and nothing is said.
    expect(puts).toHaveLength(2);
    expect(puts[0]).not.toEqual(puts[1]);
    expect(await viewingNow()).toMatchObject({ not_moving: 'shown', labels: 'class_confidence' });
    await expect(row('labels').getByRole('radio', { name: 'Class and confidence', exact: true })).toBeChecked();
    await expect(viewing.locator('[data-row-line]')).toHaveCount(0);

    // The same field changed on the other device: not made, and the line says what it is now.
    puts.length = 0;
    other = { not_moving: 'faint' };
    await row('not-moving').getByRole('radio', { name: 'Hidden', exact: true }).click();
    const line = row('not-moving').locator('[data-row-line]');
    await expect(line).toContainText('Changed on another device a moment ago, to faint, so your change to hidden wasn’t made.');
    expect(puts).toHaveLength(1);
    expect((await viewingNow()).not_moving).toBe('faint');
    await expect(row('not-moving').getByRole('radio', { name: 'Faint', exact: true })).toBeChecked();
    // Change to Hidden makes it.
    await line.getByRole('button', { name: 'Change to Hidden' }).click();
    await expect.poll(async () => (await viewingNow()).not_moving).toBe('hidden');
    await expect(line).toHaveCount(0);
    await expect(row('not-moving').getByRole('radio', { name: 'Hidden', exact: true })).toBeChecked();
    await page.unroute('**/v0/viewing');
    await check('viewing 412');
    await setViewing(SEED);
  });

  const UNREAD = 'Changed on another device a moment ago, so your change wasn’t made. The current setting couldn’t be read; try again in a moment.';
  const versionNow = async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.version;

  test('Viewing: after a 412 sent again, a second 412 whose read fails leaves the row unread until a read answers', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page, [/Failed to load resource.*(412|500)/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = (id: string) => viewing.locator(`[data-settings-row="${id}"]`);
    const radio = (name: string) => row('not-moving').getByRole('radio', { name, exact: true });
    const line = row('not-moving').locator('[data-row-line]');
    await expect(radio('Faint')).toBeChecked();
    const start = await versionNow();

    // The first PUT meets another admin's change to the labels: refused, and sent again on the current item. That one
    // is refused too, as if a third device had saved in between, and the read that follows fails.
    let puts = 0;
    let unreadable = false;
    let failedReads = 0;
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') {
        if (!unreadable) return route.continue();
        failedReads++;
        return route.fulfill({ status: 500, json: { type: 'about:blank', title: 'Internal error', status: 500 } });
      }
      puts++;
      if (puts === 1) {
        await setViewing({ labels: 'class_confidence' });
        return route.continue();
      }
      unreadable = true;
      return route.fulfill({ status: 412, json: { code: 'stale_version', message: 'Changed on another device.', current_version: start + 5 } });
    });
    await radio('Shown').click();
    await expect(line).toHaveText(UNREAD);
    expect(puts).toBe(2);
    // The labels change reached the mirror, but it is older than the server's current version: it ends nothing. The
    // row stays unread and disabled, and keeps reading.
    await expect(row('labels').getByRole('radio', { name: 'Class and confidence', exact: true })).toBeChecked();
    await expect.poll(() => failedReads, { timeout: 10_000 }).toBeGreaterThanOrEqual(2);
    await expect(line).toHaveText(UNREAD);
    await expect(radio('Faint')).toBeDisabled();
    await expect(line.getByRole('button')).toHaveCount(0);
    // A read answers: the line names the server's value, and the row takes changes again.
    unreadable = false;
    await expect(line).toHaveText(/Changed on another device a moment ago, to faint, so your change to shown wasn’t made\.\s*Change to Shown$/, { timeout: 15_000 });
    await expect(radio('Faint')).toBeEnabled();
    await expect(radio('Faint')).toBeChecked();
    expect((await viewingNow()).not_moving).toBe('faint');
    await page.unroute('**/v0/viewing');
    await check('viewing second 412');
    await setViewing(SEED);
  });

  test('Viewing: with two quick choices the latest is kept; unread, no action; once read, Change to the latest, which sends', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page, [/Failed to load resource.*(412|500)/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = viewing.locator('[data-settings-row="not-moving"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    const line = row.locator('[data-row-line]');
    await expect(radio('Faint')).toBeChecked();
    const start = await versionNow();

    // Shown's PUT is held; Hidden is chosen on the same row; then every PUT is refused and the reads fail.
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    const sent: string[] = [];
    let refusing = true;
    let unreadable = false;
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') {
        if (unreadable) return route.fulfill({ status: 500, json: { type: 'about:blank', title: 'Internal error', status: 500 } });
        return route.continue();
      }
      sent.push((route.request().postDataJSON() as Viewing).not_moving);
      if (sent.length === 1) await held;
      if (!refusing) return route.continue();
      unreadable = true;
      return route.fulfill({ status: 412, json: { code: 'stale_version', message: 'Changed on another device.', current_version: start + 5 } });
    });
    await radio('Shown').click();
    await expect.poll(() => sent.length).toBe(1);
    await radio('Hidden').click();
    release();
    await expect(line).toHaveText(UNREAD);
    await expect(radio('Faint')).toBeDisabled();
    // While nothing is known of the server's value, the row offers nothing to send.
    await page.waitForTimeout(500);
    await expect(line).toHaveText(UNREAD);
    await expect(line.getByRole('button')).toHaveCount(0);
    // A read answers: Change to the latest choice, Hidden, which is sent and saved.
    refusing = false;
    unreadable = false;
    const button = line.getByRole('button', { name: 'Change to Hidden' });
    await expect(button).toBeVisible({ timeout: 15_000 });
    await expect(line.getByRole('button')).toHaveCount(1);
    const before = sent.length;
    await button.click();
    await expect.poll(async () => (await viewingNow()).not_moving).toBe('hidden');
    expect(sent.slice(before)).toEqual(['hidden']);
    await expect(line).toHaveCount(0);
    await expect(radio('Hidden')).toBeChecked();
    await page.unroute('**/v0/viewing');
    await check('viewing two choices');
    await setViewing(SEED);
  });

  test('Viewing: opened while the server isn’t answering, the tile switch appears once it answers, without leaving the page', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    let blocked = false;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) {
        ws.close();
        return;
      }
      sockets.push(ws);
      ws.connectToServer();
    });
    const check = await watch(page, [/\/v0\/events/]);
    await page.goto(`${fixture.origin}/settings/recording`);
    await expect(page.locator('[data-settings-body]')).toBeVisible();
    blocked = true;
    for (const ws of sockets) await ws.close();
    await expect(banner(page)).toBeVisible({ timeout: 15_000 });
    // Viewing opened while the socket is down: no read is sent, so whether the server knows the tile switch is unknown.
    await link(page, 'viewing').click();
    const viewing = settingsPage(page, 'viewing');
    await expect(viewing.locator('[data-viewing-page]')).toBeVisible();
    const tiles = viewing.getByRole('switch', { name: 'Plain motion lights tiles', exact: true });
    await expect(tiles).toHaveCount(0);
    // The server answers again: the page reads /viewing then, and the switch appears where it is.
    blocked = false;
    await banner(page).getByRole('button', { name: 'Retry Now' }).click();
    await expect(banner(page)).toHaveCount(0, { timeout: 15_000 });
    await expect(tiles).toBeVisible({ timeout: 10_000 });
    await expect(tiles).toBeEnabled();
    await expect(page).toHaveURL(`${fixture.origin}/settings/viewing`);
    await check('viewing offline');
  });

  test('Viewing: a newer 412 raises an unread row’s bar at once: an older mirror item ends nothing, and the read of the newest version offers the change', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const mirror = await holdableMirror(page);
    const check = await watch(page, [/Failed to load resource.*(412|500)/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = (id: string) => viewing.locator(`[data-settings-row="${id}"]`);
    const still = (name: string) => row('not-moving').getByRole('radio', { name, exact: true });
    const line = row('not-moving').locator('[data-row-line]');
    await expect(still('Faint')).toBeChecked();
    const start = await versionNow();

    // Shown on Things that aren't moving is held; Hidden on Plain motion waits behind it. Another device saves twice
    // meanwhile (start + 1, then start + 2), and the page hears neither: the mirror is held.
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let reads: 'answer' | 'fail' | 'hold' = 'answer';
    let answer!: () => void;
    const readsHeld = new Promise<void>((done) => { answer = done; });
    const puts: { body: Viewing; match: string }[] = [];
    // Reads held after the page has the second 412: the engine reads only once its write was answered.
    let secondRefused = false;
    let heldAfterRefusal = 0;
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') {
        if (reads === 'fail') return route.fulfill({ status: 500, json: { type: 'about:blank', title: 'Internal error', status: 500 } });
        if (reads === 'hold') {
          if (secondRefused) heldAfterRefusal++;
          await readsHeld;
        }
        return route.continue();
      }
      puts.push({ body: route.request().postDataJSON() as Viewing, match: route.request().headers()['if-match'] ?? '' });
      if (puts.length === 1) {
        await held;
        // The labels change elsewhere: this PUT is refused at start + 1, and the read that follows fails.
        await setViewing({ labels: 'class_confidence' });
        reads = 'fail';
      } else if (puts.length === 2) {
        // The grid tiles change elsewhere: Plain motion's PUT is refused at start + 2, and its read is held.
        await setViewing({ tile_boxes: 'never' });
        reads = 'hold';
        const response = await route.fetch();
        expect(response.status()).toBe(412);
        await route.fulfill({ response });
        secondRefused = true;
        return;
      }
      return route.continue();
    });
    mirror.hold();
    await still('Shown').click();
    await expect.poll(() => puts.length).toBe(1);
    await row('plain-motion').getByRole('radio', { name: 'Hidden', exact: true }).click();
    release();
    await expect(line).toHaveText(UNREAD);
    await expect.poll(() => puts.length).toBe(2);
    expect(puts.map((put) => [put.body.not_moving, put.body.plain_motion, put.match])).toEqual([
      ['shown', 'faint', `"${start}"`],
      ['faint', 'hidden', `"${start}"`],
    ]);
    // The second 412 has arrived (its read is out, held): the server is at start + 2. The mirror now brings start + 1,
    // the labels change: older than what the server has, so the row stays unread, disabled, and offers nothing.
    await expect.poll(() => heldAfterRefusal).toBeGreaterThan(0);
    const isViewing = (version: number) => (text: string) => text.includes('"viewing"') && text.includes(`"version":${version}`);
    await expect.poll(() => mirror.held().some(isViewing(start + 1))).toBe(true);
    mirror.deliver(isViewing(start + 1));
    await expect(row('labels').getByRole('radio', { name: 'Class and confidence', exact: true })).toBeChecked();
    await page.waitForTimeout(500);
    await expect(line).toHaveText(UNREAD);
    await expect(still('Faint')).toBeDisabled();
    await expect(line.getByRole('button')).toHaveCount(0);
    // The reads answer, at start + 2 or later: the row offers Change to Shown, sent against that version and saved.
    reads = 'answer';
    answer();
    const button = line.getByRole('button', { name: 'Change to Shown' });
    await expect(button).toBeVisible({ timeout: 15_000 });
    await expect(still('Faint')).toBeEnabled();
    const before = puts.length;
    await button.click();
    await expect.poll(async () => (await viewingNow()).not_moving).toBe('shown');
    const sent = puts.slice(before).filter((put) => put.body.not_moving === 'shown');
    expect(sent).toHaveLength(1);
    expect(Number(sent[0].match.replaceAll('"', ''))).toBeGreaterThanOrEqual(start + 2);
    await expect(line).toHaveCount(0);
    mirror.release();
    await page.unroute('**/v0/viewing');
    await check('viewing newer 412');
    await setViewing(SEED);
  });

  test('Viewing: a 412 that arrives while the event socket is down keeps the row unread; once back, it reads, then shows the server’s value', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const mirror = await holdableMirror(page);
    const check = await watch(page, [/Failed to load resource.*412/, /\/v0\/events/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = viewing.locator('[data-settings-row="not-moving"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    const line = row.locator('[data-row-line]');
    await expect(radio('Faint')).toBeChecked();
    const start = await versionNow();

    // Shown's PUT is held; the event socket drops; another device saves Hidden; then the PUT goes on and is refused.
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let refusedAt = 0;
    const reads: number[] = [];
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') {
        reads.push(Date.now());
        return route.continue();
      }
      await held;
      const response = await route.fetch();
      refusedAt = response.status();
      await route.fulfill({ response });
    });
    await radio('Shown').click();
    await mirror.drop();
    await expect(banner(page)).toBeVisible({ timeout: 15_000 });
    await setViewing({ not_moving: 'hidden' });
    release();
    await expect.poll(() => refusedAt).toBe(412);
    // Refused while the socket is down: unread, its controls disabled, nothing offered.
    await expect(line).toHaveText(UNREAD);
    await expect(radio('Faint')).toBeDisabled();
    await expect(line.getByRole('button')).toHaveCount(0);

    // Back, with the mirror held so no newer item comes that way: the row stays unread until it reads the item itself,
    // then names the server's value and offers the change.
    mirror.hold();
    mirror.restore();
    const readsBefore = reads.length;
    await banner(page).getByRole('button', { name: 'Retry Now' }).click();
    await expect(banner(page)).toHaveCount(0, { timeout: 15_000 });
    await expect(line).toHaveText(UNREAD);
    await expect(radio('Faint')).toBeDisabled();
    await expect(line).toHaveText(/Changed on another device a moment ago, to hidden, so your change to shown wasn’t made\.\s*Change to Shown$/, { timeout: 15_000 });
    expect(reads.length).toBeGreaterThan(readsBefore);
    await expect(radio('Hidden')).toBeChecked();
    await expect(radio('Hidden')).toBeEnabled();
    expect(Number(await viewing.locator('[data-viewing-page]').getAttribute('data-viewing-version'))).toBe(start + 1);
    expect(mirror.held().some((text) => text.includes('"viewing"'))).toBe(true);
    mirror.release();
    await page.unroute('**/v0/viewing');
    await check('viewing 412 offline');
    await setViewing(SEED);
  });

  test('Viewing: when another device saved the row’s latest choice, there is no Change to it: the row shows it, with no line', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page, [/Failed to load resource.*412/]);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const viewing = settingsPage(page, 'viewing');
    const row = viewing.locator('[data-settings-row="not-moving"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    const line = row.locator('[data-row-line]');
    await expect(radio('Faint')).toBeChecked();
    const start = await versionNow();

    // Shown's PUT is held; Hidden is chosen on the same row; another device saves Hidden; the PUT goes on, refused.
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    const sent: string[] = [];
    const answers: number[] = [];
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      sent.push((route.request().postDataJSON() as Viewing).not_moving);
      if (sent.length === 1) await held;
      const response = await route.fetch();
      answers.push(response.status());
      await route.fulfill({ response });
    });
    await radio('Shown').click();
    await expect.poll(() => sent.length).toBe(1);
    await radio('Hidden').click();
    await setViewing({ not_moving: 'hidden' });
    release();
    await expect.poll(() => answers).toEqual([412]);
    // What the server has is the latest choice: nothing to send, so nothing is offered. Hidden shows, with no line.
    await expect.poll(async () => viewing.locator('[data-viewing-page]').getAttribute('data-viewing-version')).toBe(String(start + 1));
    await page.waitForTimeout(500);
    await expect(line).toHaveCount(0);
    await expect(radio('Hidden')).toBeChecked();
    await expect(radio('Hidden')).toBeEnabled();
    expect(sent).toEqual(['shown']);
    expect((await viewingNow()).not_moving).toBe('hidden');
    await page.unroute('**/v0/viewing');
    await check('viewing latest already saved');
    await setViewing(SEED);
  });

  test('search: on an upgraded server whose stored Viewing item has no tile switch yet, search finds the switch the page shows', async ({ context, page }) => {
    await setViewing(SEED);
    await open(context, page);
    const check = await watch(page);
    // The snapshot sends the stored item as it was before the upgrade, without plain_motion_tiles; GET /viewing answers
    // as the server does, with the field filled in.
    let stripped = 0;
    const strip = (node: unknown): void => {
      if (Array.isArray(node)) return node.forEach(strip);
      if (!node || typeof node !== 'object') return;
      const record = node as Record<string, unknown>;
      const data = record.data as Record<string, unknown> | undefined;
      if (record.kind === 'viewing' && data && 'plain_motion_tiles' in data) {
        delete data.plain_motion_tiles;
        stripped++;
      }
      Object.values(record).forEach(strip);
    };
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      const json = await response.json() as unknown;
      strip(json);
      await route.fulfill({ response, json });
    });
    await page.goto(`${fixture.origin}/settings/recording`);
    await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
    await expect.poll(() => stripped).toBeGreaterThan(0);
    const hits = page.locator('[data-search-results] [data-search-hit]');
    // Searched before Viewing was opened: the switch is found.
    await search(page).fill('Plain motion lights tiles');
    await expect(hits.filter({ hasText: 'Plain motion lights tiles' })).toHaveCount(1);
    await expect(hits.filter({ hasText: 'Plain motion lights tiles' })).toContainText('Viewing');
    // Opened from there: Viewing shows it.
    await hits.filter({ hasText: 'Plain motion lights tiles' }).click();
    await expect(page).toHaveURL(new RegExp(`/settings/viewing(\\?row=plain-motion-tiles)?$`));
    await expect(settingsPage(page, 'viewing').getByRole('switch', { name: 'Plain motion lights tiles', exact: true })).toBeVisible();
    // And searched again from there: still found.
    await search(page).fill('lights tiles');
    await expect(hits.filter({ hasText: 'Plain motion lights tiles' })).toHaveCount(1);
    await page.unroute('**/v0/snapshot*');
    await check('search upgraded');
  });

  test('search finds rows of the sections this person may see and opens the page at the row', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/recording`);
    await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
    // / focuses search.
    await page.keyboard.press('/');
    await expect(search(page)).toBeFocused();
    // Viewing's tile switch outlines a tile too, and Viewing comes before This device.
    await search(page).fill('outline');
    const hits = page.locator('[data-search-results] [data-search-hit]');
    await expect(hits).toHaveCount(2);
    await expect(hits.first()).toContainText('Plain motion lights tiles');
    await expect(hits.first()).toContainText('Viewing');
    await expect(hits.nth(1)).toContainText('Activity on camera tiles');
    await expect(hits.nth(1)).toContainText('This device');
    await search(page).fill('activity');
    await expect(hits).toHaveCount(1);
    await expect(hits.first()).toContainText('Activity on camera tiles');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    const row = settingsPage(page, 'device').locator('[data-settings-row="tile-activity"]');
    await expect(row).toHaveAttribute('data-found', '');
    await expect(row).toBeInViewport();
    // The search is done with: the sections are back.
    await expect(search(page)).toHaveValue('');
    await expect(links(page)).toHaveCount(9);

    // Cameras' Remove first, then People (removing a person).
    await search(page).fill('remove');
    await expect(hits).toHaveCount(2);
    await expect(hits.nth(1)).toContainText('People');
    await hits.first().click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-row="remove"]')).toHaveAttribute('data-found', '');

    // "Parked" finds both Viewing controls for things that aren't moving.
    await search(page).fill('parked');
    await expect(hits).toHaveCount(2);
    await expect(hits.nth(1)).toContainText('Labels when not moving');
    await expect(hits.first()).toContainText('Not moving');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/settings/viewing`);
    await expect(settingsPage(page, 'viewing').locator('[data-settings-row="not-moving"]')).toHaveAttribute('data-found', '');

    await search(page).fill('zzzz');
    await expect(page.locator('[data-search-results]')).toContainText('No settings match “zzzz”.');
    await page.keyboard.press('Escape');
    await expect(search(page)).toHaveValue('');
    await expect(links(page)).toHaveCount(9);
    await check('search');
  });

  test('on a phone Settings is a list, and each section a page with a way back', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true });
    try {
      const page = await context.newPage();
      await open(context, page, { width: 390, height: 844 });
      const check = await watch(page);
      await page.goto(`${fixture.origin}/settings`);
      await expect(page.locator('[data-settings-root]')).toBeVisible();
      await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
      await expect(search(page)).toBeVisible();
      expect(await links(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-settings-link')))).toEqual([...SERVER_SECTIONS, 'device']);
      await expect(page.locator('nav[data-settings-nav] h2')).toHaveText(['This server']);
      await expect(link(page, 'cameras').locator('[data-attention-count]')).toHaveText('2');
      // No section's page is drawn behind the list.
      await expect(page.locator('[data-settings-page]')).toHaveCount(0);
      for (const id of [...SERVER_SECTIONS, 'device']) {
        const box = (await link(page, id).boundingBox())!;
        expect(box.height, id).toBeGreaterThanOrEqual(44);
      }
      await stamp(page);

      expect((await search(page).boundingBox())!.height).toBeGreaterThanOrEqual(44);

      // Focus follows each navigation to the destination's heading.
      await link(page, 'recording').tap();
      await expect(page).toHaveURL(`${fixture.origin}/settings/recording`);
      await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
      await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeFocused();
      await expect(page.locator('[data-settings-root]')).toHaveCount(0);
      const back = page.locator('[data-settings-back]');
      await expect(back).toHaveText('Settings');
      expect((await back.boundingBox())!.height).toBeGreaterThanOrEqual(44);
      await back.tap();
      await expect(page).toHaveURL(`${fixture.origin}/settings`);
      await expect(page.locator('[data-settings-root]')).toBeVisible();
      await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeFocused();

      // On a section page, / opens the list with its search focused.
      await link(page, 'storage').tap();
      await expect(settingsPage(page, 'storage')).toBeVisible();
      await page.keyboard.press('/');
      await expect(page).toHaveURL(`${fixture.origin}/settings`);
      await expect(search(page)).toBeFocused();

      // Viewing's options are a finger's target each: plain motion's and the box rules'.
      await link(page, 'viewing').tap();
      const options = settingsPage(page, 'viewing').locator('[data-viewing-page] .nf-seg-option');
      await expect(options).toHaveCount(10);
      for (const option of await options.all()) {
        expect((await option.boundingBox())!.height, await option.innerText()).toBeGreaterThanOrEqual(44);
        // Each choice's words stay on one line: the control takes the row's width.
        const lines = await option.locator('span').evaluate((el) => {
          const range = document.createRange();
          range.selectNodeContents(el);
          return new Set([...range.getClientRects()].filter((rect) => rect.width > 1).map((rect) => Math.round(rect.top))).size;
        });
        expect(lines, await option.innerText()).toBe(1);
      }
      const segment = settingsPage(page, 'viewing').locator('[data-viewing-control="labels"]');
      const row = settingsPage(page, 'viewing').locator('[data-settings-row="labels"]');
      expect((await segment.boundingBox())!.width).toBeGreaterThan((await row.boundingBox())!.width * 0.7);
      await back.tap();
      await expect(page.locator('[data-settings-root]')).toBeVisible();

      // The tab bar's Settings goes back to the list.
      await link(page, 'cameras').tap();
      await expect(settingsPage(page, 'cameras')).toBeVisible();
      await page.locator('nav.tabbar a[href="/settings"]').tap();
      await expect(page).toHaveURL(`${fixture.origin}/settings`);
      await expect(page.locator('[data-settings-root]')).toBeVisible();
      await sameDocument(page);

      // Search on the list opens the page at the row too.
      await search(page).fill('activity');
      await page.locator('[data-search-results] [data-search-hit]').first().tap();
      await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
      await expect(page.locator('[data-settings-row="tile-activity"]')).toBeInViewport();
      await expect(page.locator('[data-settings-row="tile-activity"]')).toBeFocused();
      await check('phone');
    } finally {
      await context.close();
    }
  });

  test('while the server isn’t answering: the banner, controls dimmed, This device still works, and Retry Now', async ({ context, page }) => {
    await open(context, page);
    let blocked = false;
    let attempts = 0;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) {
        attempts++;
        ws.close();
        return;
      }
      sockets.push(ws);
      ws.connectToServer();
    });
    // The browser's own lines for the event socket closed by this test.
    const check = await watch(page, [/\/v0\/events/]);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await expect(banner(page)).toHaveCount(0);

    // A sheet open when the socket drops: it says so, its server writes are disabled, and Cancel still works.
    const [, B] = fixture.cameras.map((camera) => camera.id);
    await page.locator(`[data-settings-camera="${B}"] [data-remove-camera]`).click();
    await expect(page.locator('[data-remove-lines]')).toBeVisible();
    await expect(page.locator('[data-remove-confirm]')).toBeEnabled();
    const writes: string[] = [];
    page.on('request', (request) => { if (request.method() !== 'GET') writes.push(`${request.method()} ${new URL(request.url()).pathname}`); });
    blocked = true;
    for (const ws of sockets) await ws.close();
    await expect(page.locator('[data-sheet-offline]')).toHaveText('Can’t reach the server. Settings can’t be changed until it answers.', { timeout: 15_000 });
    await expect(page.locator('[data-remove-confirm]')).toBeDisabled();
    await expect(page.locator('[data-remove-disable-instead]')).toBeDisabled();
    await page.locator('[data-remove-confirm]').click({ force: true });
    await page.locator('[data-dialog-cancel]').click();
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    expect(writes).toEqual([]);
    await expect(banner(page)).toBeVisible({ timeout: 15_000 });
    await expect(banner(page)).toContainText('Can’t reach the server. Settings can’t be changed until it answers.');
    await expect(banner(page)).toContainText(/Trying again( in \d+ s\.|…)/);
    // Values stay as last known, and the controls are dimmed and out of reach.
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await expect(page.locator('[data-settings-body]')).toHaveAttribute('inert', '');
    await expect(page.locator('[data-settings-body]')).toHaveAttribute('data-offline', '');
    // Every server page says it.
    await link(page, 'storage').click();
    await expect(banner(page)).toBeVisible();

    // This device keeps working: its settings are in this browser.
    await link(page, 'device').click();
    await expect(banner(page)).toHaveCount(0);
    const tileActivity = page.getByRole('switch', { name: 'Activity on camera tiles' });
    const was = await tileActivity.isChecked();
    await tileActivity.click();
    await expect(tileActivity).toBeChecked({ checked: !was });
    await tileActivity.click();
    await expect(tileActivity).toBeChecked({ checked: was });

    await link(page, 'cameras').click();
    await expect(banner(page)).toBeVisible();
    // Retry Now tries at once: with the next try at least 4 s away, a new attempt comes within 2.5 s. The socket stays
    // refused for this, so the banner (and its button) stays put; mirror.test.ts pins the timing exactly.
    const seconds = async () => Number((await page.locator('[data-offline-retry]').textContent())?.match(/in (\d+) s/)?.[1] ?? 0);
    await expect.poll(seconds, { timeout: 60_000 }).toBeGreaterThanOrEqual(4);
    const before = attempts;
    await banner(page).getByRole('button', { name: 'Retry Now' }).click();
    await expect.poll(() => attempts, { timeout: 2_500 }).toBeGreaterThan(before);
    // The banner goes by itself after the next retry, which can take 18 s with the reconnect spread.
    blocked = false;
    await expect(banner(page)).toHaveCount(0, { timeout: 20_000 });
    await expect(page.locator('[data-settings-body]')).not.toHaveAttribute('inert', '');
    await check('offline');
  });

  test('a 403 from a camera control goes to the access check; a failed check keeps admin content hidden, with Try Again', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/status of (403|503)/]);
    const [A] = fixture.cameras.map((camera) => camera.id);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);

    let refuse = true;
    await page.route(`**/v0/cameras/${A}/state`, async (route) => {
      if (!refuse) return route.fallback();
      refuse = false;
      await route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ code: 'forbidden', message: 'Not allowed.' }) });
    });
    let failSession = true;
    await page.route('**/v0/session', async (route) => {
      if (!failSession) return route.fallback();
      failSession = false;
      await route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Busy.' }) });
    });

    await page.locator(`[data-state-control="${A}"] [data-state-option="hidden"]`).click();
    // The check failed: still checking, nothing of the admin pages, and a way to try again.
    await expect(page.locator('[data-access-again]')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-access-checking]')).toContainText('Checking your access…');
    await expect(page.locator('[data-settings-camera]')).toHaveCount(0);
    await expect(page.locator('[data-attention-count]')).toHaveCount(0);
    await page.locator('[data-access-again]').click();
    // A fresh /session says admin: the page is back, with no line from the refused change.
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await expect(page.locator('[data-access-checking]')).toHaveCount(0);
    await expect(page.locator(`[data-state-control="${A}"]`)).toHaveAttribute('data-state', 'active');
    await expect(page.locator('[data-state-line]')).toHaveCount(0);
    await check('forbidden');
  });

  test('demotion at the Settings list: the reason on a wide screen, and “Checking your access…” on the phone’s list while it is checked', async ({ browser }) => {
    for (const phone of [false, true]) {
      const id = crypto.randomUUID();
      const created = await fixture.user(id, { role: 'admin', name: phone ? 'Phone admin' : 'Desk admin', grants: [] });
      const cookie = await fixture.sessionCookie(id);
      const context = await browser.newContext(phone ? { ignoreHTTPSErrors: true, hasTouch: true, isMobile: true } : { ignoreHTTPSErrors: true });
      try {
        const page = await context.newPage();
        await open(context, page, phone ? { width: 390, height: 844 } : { width: 1440, height: 900 }, cookie);
        const check = await watch(page);
        // The first mirror snapshot is taken as an admin, and the event socket opened from it, before the demotion:
        // otherwise the snapshot can already be the viewer's and no reset follows.
        const snapshot = page.waitForResponse((response) => new URL(response.url()).pathname === '/v0/snapshot' && response.ok());
        const socket = page.waitForEvent('websocket', (ws) => /\/v0\/events/.test(ws.url()));
        // The sidebar's notification feed reads as the page opens, as an admin. Let those reads be
        // answered before the demotion, so none of them reaches the server after it.
        let feedOut = 0;
        page.on('request', (request) => { if (request.url().includes('/v0/notification-deliveries')) feedOut++; });
        const feedDone = (request: { url(): string }) => { if (request.url().includes('/v0/notification-deliveries')) feedOut--; };
        page.on('requestfinished', feedDone);
        page.on('requestfailed', feedDone);
        await page.goto(`${fixture.origin}/settings`);
        await expect(link(page, 'cameras')).toBeVisible();
        expect((await (await snapshot).json()).generation).toBeDefined();
        await socket;
        await expect.poll(() => feedOut).toBe(0);
        // On a wide screen Settings opens on Cameras, whose stills are read as it loads: demoted while a read is
        // still on its way, it would answer 404, as a viewer without grants is answered. Let them all load first.
        if (!phone) {
          await expect(page.locator('[data-camera-still="picture"] img')).toHaveCount(fixture.cameras.length);
          await page.waitForFunction(() => [...document.querySelectorAll('[data-camera-still] img')].every((img) => (img as HTMLImageElement).complete));
        }
        let releaseSession!: () => void;
        const held = new Promise<void>((done) => { releaseSession = done; });
        await page.route('**/v0/session', async (route) => {
          await held;
          await route.fallback();
        });
        await fixture.user(id, { role: 'viewer', name: 'Demoted', grants: [] }, created.etag ?? '"1"');
        if (phone) await expect(page.locator('[data-settings-root] [data-access-checking]')).toHaveText('Checking your access…', { timeout: 15_000 });
        else await expect(page.locator('[data-access-checking]')).toHaveText('Checking your access…', { timeout: 15_000 });
        await expect(link(page, 'cameras')).toHaveCount(0);
        releaseSession();
        await expect(page.locator('[data-access-line]')).toHaveText('You can’t change this server’s settings any more.');
        if (phone) {
          await expect(page.locator('[data-settings-root] [data-access-line]')).toBeVisible();
          await expect(page).toHaveURL(`${fixture.origin}/settings`);
        } else {
          await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
        }
        await expect(link(page, 'cameras')).toHaveCount(0);
        await check(phone ? 'phone root demotion' : 'root demotion');
      } finally {
        await context.close();
      }
    }
  });

  test('an admin deep link with a sheet open during demotion, an admin answer still on its way: access is checked, then This device', async ({ context, page }) => {
    const id = crypto.randomUUID();
    const created = await fixture.user(id, { role: 'admin', name: 'Second admin', grants: [] });
    const cookie = await fixture.sessionCookie(id);
    await open(context, page, { width: 1440, height: 900 }, cookie);
    const check = await watch(page);
    const [A, B] = fixture.cameras.map((camera) => camera.id);

    // An admin's answer held on its way back: Camera 1's state change.
    let releaseAnswer!: () => void;
    const answerHeld = new Promise<void>((done) => { releaseAnswer = done; });
    let answered = false;
    await page.route(`**/v0/cameras/${A}/state`, async (route) => {
      const response = await route.fetch();
      await answerHeld;
      await route.fulfill({ response });
      answered = true;
    });

    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await page.locator(`[data-state-control="${A}"] [data-state-option="hidden"]`).click();
    // A sheet open: Remove for Camera 2, with its count.
    await page.locator(`[data-settings-camera="${B}"] [data-remove-camera]`).click();
    await expect(page.locator('[data-settings-dialog="remove"]')).toBeVisible();

    // Hold the session's read for a moment, so "Checking your access…" can be seen.
    let releaseSession!: () => void;
    const sessionHeld = new Promise<void>((done) => { releaseSession = done; });
    await page.route('**/v0/session', async (route) => {
      await sessionHeld;
      await route.fallback();
    });

    await fixture.user(id, { role: 'viewer', name: 'Second admin', grants: [] }, created.etag ?? '"1"');
    await expect(page.locator('[data-access-checking]')).toHaveText('Checking your access…', { timeout: 15_000 });
    // Cleared at once: the admin page, the open sheet, counts and the admin sections.
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(0);
    await expect(page.locator('[data-attention-count]')).toHaveCount(0);
    await expect(links(page)).toHaveCount(1);
    await search(page).fill('remove');
    await expect(page.locator('[data-search-results] [data-search-hit]')).toHaveCount(0);
    await search(page).fill('');

    releaseSession();
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await expect(page.locator('[data-access-line]')).toHaveText('You can’t change this server’s settings any more.');
    expect(await links(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-settings-link')))).toEqual(['device', 'account']);

    // The admin answer arrives after: nothing of it shows.
    releaseAnswer();
    await expect.poll(() => answered).toBe(true);
    await page.waitForTimeout(500);
    await expect(page.locator('[data-settings-camera], [data-state-line], [data-settings-dialog]')).toHaveCount(0);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await link(page, 'account').click();
    await expect(page.getByRole('heading', { level: 1, name: 'Account' })).toBeVisible();
    // A viewer following an admin's link lands on This device.
    await page.goto(`${fixture.origin}/settings/recording`);
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    await check('demotion');
    await fixture.setCameraState(A, 'active');
    const user = await fixture.api<Item_for_User>('GET', '/users/' + id);
    expect(user.value.value.role).toBe('viewer');
  });

  const forbidden = { status: 403, contentType: 'application/json', body: JSON.stringify({ code: 'forbidden', message: 'Not allowed.' }) };
  const busy = { status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Busy.' }) };
  /** Counts reads of /session from now on. */
  function sessionReads(page: Page) {
    const reads = { count: 0 };
    page.on('request', (request) => { if (new URL(request.url()).pathname === '/v0/session') reads.count++; });
    return reads;
  }

  test('a removal held until the session ended, then failing as a network failure, is not sent again', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/Failed to load resource/]);
    const [, B] = fixture.cameras.map((camera) => camera.id);
    let posts = 0;
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route(`**/v0/cameras/${B}/remove`, async (route) => {
      posts++;
      await held;
      await route.abort('failed');
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await page.locator(`[data-settings-camera="${B}"] [data-remove-camera]`).click();
    await expect(page.locator('[data-remove-lines]')).toBeVisible();
    await page.locator('[data-remove-confirm]').click();
    await expect.poll(() => posts).toBe(1);
    // The session ends while the removal is out: the signed-out sheet.
    await page.evaluate(() => window.dispatchEvent(new Event('sw-media-signed-out')));
    await expect(page.getByRole('dialog', { name: 'You’ve been signed out' })).toBeVisible();
    release();
    await page.waitForTimeout(1_000);
    expect(posts).toBe(1);
    await check('removal after the session ended');
  });

  test('a camera-state 403 held until the page changed to Recording starts no access check and hides nothing', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/status of 403/]);
    const [A] = fixture.cameras.map((camera) => camera.id);
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let answered = false;
    await page.route(`**/v0/cameras/${A}/state`, async (route) => {
      await held;
      await route.fulfill(forbidden);
      answered = true;
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await page.locator(`[data-state-control="${A}"] [data-state-option="hidden"]`).click();
    await link(page, 'recording').click();
    await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
    const reads = sessionReads(page);
    release();
    await expect.poll(() => answered).toBe(true);
    await page.waitForTimeout(500);
    expect(reads.count).toBe(0);
    await expect(page.locator('[data-access-checking]')).toHaveCount(0);
    await expect(page.getByRole('heading', { level: 1, name: 'Recording' })).toBeVisible();
    await check('403 after the page changed');
  });

  test('a reset’s access check that keeps failing offers Try Again; a 403 counting a removal goes to the access check', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/status of (403|503)/, /\/v0\/events/]);
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      sockets.push(ws);
      ws.connectToServer();
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    let failures = 0;
    let failSession = true;
    await page.route('**/v0/session', async (route) => {
      if (!failSession) return route.fallback();
      failures++;
      await route.fulfill(busy);
    });
    // An event the mirror can't read: it throws its entries away, and access is checked again with its new snapshot.
    sockets.at(-1)!.send('not an event');
    await expect(page.locator('[data-access-checking]')).toContainText('Checking your access…', { timeout: 15_000 });
    await expect(page.locator('[data-access-again]')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-settings-camera]')).toHaveCount(0);
    // The automatic retries go on, further apart: after five the next is 8 s away, so the page coming back sooner is Try Again's doing.
    await expect.poll(() => failures, { timeout: 15_000 }).toBeGreaterThanOrEqual(5);
    failSession = false;
    await page.locator('[data-access-again]').click();
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2, { timeout: 3_000 });
    await expect(page.locator('[data-access-checking]')).toHaveCount(0);

    // The Remove dialog's count refused with a 403: the access check, not a count error.
    const [A] = fixture.cameras.map((camera) => camera.id);
    let refuse = true;
    await page.route(`**/v0/cameras/${A}/removal`, async (route) => {
      if (!refuse) return route.fallback();
      refuse = false;
      await route.fulfill(forbidden);
    });
    const reads = sessionReads(page);
    await page.locator(`[data-settings-camera="${A}"] [data-remove-camera]`).click();
    await expect.poll(() => reads.count).toBeGreaterThan(0);
    await expect(page.locator('[data-settings-dialog="remove"]')).toHaveCount(0);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await check('reset check and count 403');
  });

  test('Cancel dismisses the disable confirm and the Remove dialog while their request is out, and the row shows what came of it', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/status of 409/]);
    const [A, B] = fixture.cameras.map((camera) => camera.id);
    const control = page.locator(`[data-state-control="${A}"]`);
    let releaseState!: () => void;
    const stateHeld = new Promise<void>((done) => { releaseState = done; });
    await page.route(`**/v0/cameras/${A}/state`, async (route) => {
      const response = await route.fetch();
      await stateHeld;
      await route.fulfill({ response });
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-camera]')).toHaveCount(2);
    await control.locator('[data-state-option="disabled"]').click();
    const confirm = page.locator('[data-settings-dialog="disable"]');
    await confirm.locator('[data-dialog-disable]').click();
    await expect(confirm.locator('[data-dialog-disable]')).toHaveAttribute('aria-busy', 'true');
    await confirm.locator('[data-dialog-cancel]').click({ timeout: 3_000 });
    await expect(confirm).toHaveCount(0);
    // The Disable goes on: the row is busy until it answers, then shows the camera disabled.
    await expect(control).toHaveAttribute('aria-busy', 'true');
    releaseState();
    await expect(control).toHaveAttribute('data-state', 'disabled', { timeout: 15_000 });
    await expect(control).toHaveAttribute('aria-busy', 'false');
    await page.unroute(`**/v0/cameras/${A}/state`);
    await fixture.setCameraState(A, 'active');
    await expect(control).toHaveAttribute('data-state', 'active', { timeout: 15_000 });

    // A removal refused after its dialog was dismissed: the reason under the camera's row.
    let releaseRemove!: () => void;
    const removeHeld = new Promise<void>((done) => { releaseRemove = done; });
    await page.route(`**/v0/cameras/${B}/remove`, async (route) => {
      await removeHeld;
      await route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ code: 'conflict', message: 'Something is in the way.' }) });
    });
    await page.locator(`[data-settings-camera="${B}"] [data-remove-camera]`).click();
    await expect(page.locator('[data-remove-lines]')).toBeVisible();
    await page.locator('[data-remove-confirm]').click();
    await expect(page.locator('[data-remove-confirm]')).toHaveAttribute('aria-busy', 'true');
    await page.locator('[data-settings-dialog="remove"] [data-dialog-cancel]').click({ timeout: 3_000 });
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    releaseRemove();
    await expect(page.locator(`[data-settings-camera="${B}"] [data-row-line="refused"]`)).toHaveText('The server didn’t make the change: Something is in the way.');
    await check('dismissed sheets');
  });

  test('a ↓ that goes nowhere leaves no exception for the next click; on a phone ↓ opens the next section with focus on its heading', async ({ browser, context, page }) => {
    // A wide screen: ↓ on the last section stays where it is, and the next click's page gets the focus on its heading.
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await link(page, 'device').focus();
    await page.keyboard.press('ArrowDown');
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    await expect(link(page, 'device')).toBeFocused();
    await link(page, 'storage').click();
    await expect(page.getByRole('heading', { level: 1, name: 'Storage' })).toBeFocused();
    await check('wide');

    // A phone: the list goes when a section opens, so focus goes to that section's heading.
    const phone = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true });
    try {
      const small = await phone.newPage();
      await open(phone, small, { width: 390, height: 844 });
      const checkPhone = await watch(small);
      await small.goto(`${fixture.origin}/settings`);
      await expect(small.locator('[data-settings-root]')).toBeVisible();
      await link(small, 'cameras').focus();
      await small.keyboard.press('ArrowDown');
      await expect(small).toHaveURL(`${fixture.origin}/settings/recording`);
      await expect(small.getByRole('heading', { level: 1, name: 'Recording' })).toBeFocused();
      await checkPhone('phone');
    } finally {
      await phone.close();
    }
  });

  test('saves the owner’s screenshots at 1440×900 and on a phone in portrait, with no camera picture', async ({ browser, browserName }) => {
    const dir = process.env.SW_SETTINGS_SHOTS;
    test.skip(!dir || browserName !== 'chromium', 'set SW_SETTINGS_SHOTS to a directory to save the screenshots (Chrome only)');
    // No picture can reach a shot: every image or media request other than the app's own SVG is refused, and so is
    // every camera frame (asked for with fetch), and no media socket may open. Only the cameras' thumbnails should be
    // refused; the count says so.
    const refused: string[] = [];
    const sockets: string[] = [];
    async function guard(context: BrowserContext, page: Page) {
      await context.route('**/*', (route) => {
        const request = route.request();
        const kind = request.resourceType();
        if (((kind === 'image' || kind === 'media') && !new URL(request.url()).pathname.endsWith('.svg')) || CAMERA_PICTURE.test(request.url())) {
          refused.push(request.url());
          return route.abort();
        }
        return route.fallback();
      });
      page.on('websocket', (socket) => sockets.push(new URL(socket.url()).pathname));
    }

    const desk = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const page = await desk.newPage();
    await open(desk, page);
    await guard(desk, page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(settingsPage(page, 'cameras')).toBeVisible();
    await page.screenshot({ path: `${dir}/settings-1440-cameras.png` });
    await page.goto(`${fixture.origin}/settings/device`);
    await expect(settingsPage(page, 'device')).toBeVisible();
    await page.screenshot({ path: `${dir}/settings-1440-this-device.png` });
    await page.goto(`${fixture.origin}/settings/recording`);
    await search(page).fill('camera');
    await expect(page.locator('[data-search-hit]').first()).toBeVisible();
    await page.screenshot({ path: `${dir}/settings-1440-search.png` });
    await desk.close();

    const phone = await browser.newContext({
      ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 }, deviceScaleFactor: 3,
    });
    const small = await phone.newPage();
    await open(phone, small, { width: 390, height: 844 });
    await guard(phone, small);
    await small.goto(`${fixture.origin}/settings`);
    await expect(small.locator('[data-settings-root]')).toBeVisible();
    await small.screenshot({ path: `${dir}/settings-phone-list.png` });
    await small.goto(`${fixture.origin}/settings/cameras`);
    await expect(settingsPage(small, 'cameras')).toBeVisible();
    await small.screenshot({ path: `${dir}/settings-phone-cameras.png` });
    await phone.close();

    expect(refused.filter((url) => !CAMERA_PICTURE.test(url))).toEqual([]);
    expect(sockets.filter((path) => path !== '/v0/events')).toEqual([]);
  });

  test('saves the Viewing screenshots: the page at 1440×900, its choices followed by the example, the Boxes menu with viewing.v1, and a phone in portrait', async ({ browser, browserName }) => {
    test.setTimeout(120_000);
    const dir = process.env.SW_VIEWING_SHOTS;
    test.skip(!dir || browserName !== 'chromium', 'set SW_VIEWING_SHOTS to a directory to save the screenshots (Chrome only)');
    await setViewing(SEED);
    // No camera picture can reach a shot: every image or media request is refused (and every camera frame, asked for
    // with fetch), and every socket but the event socket is closed as it opens, so the camera screen behind the Boxes
    // menu has no picture. The counts say what was stopped; the example on the Viewing page paints the app's own sample
    // pictures (SVG files), which are let through.
    const refused: string[] = [];
    const closed: string[] = [];
    async function guard(context: BrowserContext) {
      await context.route('**/*', (route) => {
        const request = route.request();
        const kind = request.resourceType();
        if (((kind === 'image' || kind === 'media') && !new URL(request.url()).pathname.endsWith('.svg')) || CAMERA_PICTURE.test(request.url())) {
          refused.push(new URL(request.url()).pathname);
          return route.abort();
        }
        return route.fallback();
      });
      await context.routeWebSocket((url) => url.pathname !== '/v0/events', (socket: WebSocketRoute) => {
        closed.push(new URL(socket.url()).pathname);
        return socket.close();
      });
    }

    const desk = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
    const page = await desk.newPage();
    await open(desk, page);
    await guard(desk);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const example = settingsPage(page, 'viewing').locator('[data-viewing-example] [data-viewing-camera]');
    const tile = settingsPage(page, 'viewing').locator('[data-viewing-example] [data-viewing-tile]');
    await expect(example).toHaveAttribute('data-example-picture', 'painted');
    await expect(tile).toHaveAttribute('data-example-picture', 'painted');
    await expect(example).toHaveAttribute('data-drawn', '2');
    await page.screenshot({ path: `${dir}/viewing-1440.png` });
    // Other choices, made on another device: the example follows them.
    await setViewing({ not_moving: 'shown', labels: 'class_confidence', tile_boxes: 'never', plain_motion: 'listed', plain_motion_tiles: 'on' });
    await expect(example).toHaveAttribute('data-labels', /%/);
    await expect(settingsPage(page, 'viewing').locator('[data-settings-row="plain-motion-tiles"] [role="switch"]')).toBeChecked();
    await page.screenshot({ path: `${dir}/viewing-1440-other-choices.png` });
    await setViewing(SEED);

    // The Boxes menu on the camera screen, with no picture behind it: what each device still chooses.
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0].id}`);
    await page.locator('[data-boxes-button]').click();
    const menu = page.locator('[data-boxes-menu]');
    await expect(menu.locator('[data-boxes-viewing]')).toBeVisible();
    // Belt and braces: the screen has drawn no picture, and every canvas on it is hidden before the shot, which holds
    // the menu alone.
    expect(await page.evaluate(() => (window as Window & { swCameraPicture?: () => { stats: { drawn: number } | null } }).swCameraPicture?.().stats?.drawn ?? 0)).toBe(0);
    await page.locator('canvas').evaluateAll((canvases) => { for (const canvas of canvases) (canvas as HTMLElement).style.visibility = 'hidden'; });
    await menu.screenshot({ path: `${dir}/boxes-menu-viewing.png` });
    await desk.close();

    const phone = await browser.newContext({
      ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 }, deviceScaleFactor: 3,
    });
    const small = await phone.newPage();
    await open(phone, small, { width: 390, height: 844 });
    await guard(phone);
    await small.goto(`${fixture.origin}/settings/viewing`);
    await expect(settingsPage(small, 'viewing').locator('[data-viewing-example] [data-viewing-camera]')).toHaveAttribute('data-example-picture', 'painted');
    await expect(settingsPage(small, 'viewing').locator('[data-viewing-example] [data-viewing-tile]')).toHaveAttribute('data-example-picture', 'painted');
    await expect(settingsPage(small, 'viewing').locator('[data-viewing-example] [data-viewing-camera]')).toHaveAttribute('data-drawn', '2');
    await small.screenshot({ path: `${dir}/viewing-phone.png` });
    // The page scrolls inside the settings screen, so the lower half is a second shot, scrolled to the footnote.
    await settingsPage(small, 'viewing').getByText('Each device still chooses').scrollIntoViewIfNeeded();
    await small.screenshot({ path: `${dir}/viewing-phone-lower.png` });
    await phone.close();

    // The camera screen's live view and stills were stopped; nothing else was.
    expect(refused.every((path) => path.startsWith('/v0/'))).toBe(true);
    expect(closed.every((path) => path.startsWith('/v0/'))).toBe(true);
  });
});

// Settings → Viewing's example from a camera's own picture, against a server of its own with one simulated
// camera and its test analysis (`{ analysis: true }`), whose decoder makes generated grey pictures with the scripted
// boxes painted on them, so every snapshot is a generated picture, never a frame of a clip. Checks read attributes the
// test build puts on the canvases (`data-example-source`, the snapshot's ID or `illustration`) and the words shown.
test.describe('Viewing example from a camera’s picture', () => {
  test.describe.configure({ mode: 'serial' });
  const S = 1_000_000;
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camera: string;

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camera = fixture.cameras[0].id;
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  const nowUs = async () => (await fixture.api<Info>('GET', '/info')).value.now_us;
  /** A person walking across the picture from `fromUs` for 4 s. */
  const walk = (fromUs: number, y = 0.35) => ({ from_us: fromUs, to_us: fromUs + 4 * S, from: [0.1, y, 0.12, 0.3] as [number, number, number, number], to: [0.6, y, 0.12, 0.3] as [number, number, number, number] });
  /** The newest object incident with a snapshot taken after `afterUs`, once it has ended, so its snapshot is final. */
  async function snapshotAfter(afterUs: number, timeout = 90_000): Promise<IncidentItem> {
    let found: IncidentItem | undefined;
    await expect.poll(async () => {
      const page = (await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=desc&limit=50')).value;
      found = page.items.filter((item) => item.end_us != null && item.snapshot && item.snapshot.at_us > afterUs)
        .sort((a, b) => b.snapshot!.at_us - a.snapshot!.at_us)[0];
      return found?.snapshot?.id ?? null;
    }, { timeout, message: 'an object incident with a snapshot' }).not.toBeNull();
    return found!;
  }
  /** "HH:MM" in the server's time zone, as the label writes it. */
  async function clock(page: Page, us: number) {
    return page.evaluate(async (at) => {
      const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
      return new Intl.DateTimeFormat('en-GB', { timeZone: info.timezone, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(new Date(Math.floor(at / 1000)));
    }, us);
  }
  const example = (page: Page) => settingsPage(page, 'viewing').locator('[data-viewing-example]');
  /** The parked car and walker scene, scripted once for the test that checks it and the screenshots. */
  let parked: IncidentItem | null = null;
  /** A generated 800 × 600 (4:3) picture of flat grey, as WebP bytes, made in the page's own canvas. */
  async function fourByThree(page: Page): Promise<Buffer> {
    const bytes = await page.evaluate(async () => {
      const canvas = new OffscreenCanvas(800, 600);
      const context = canvas.getContext('2d')!;
      context.fillStyle = 'rgb(96, 96, 96)';
      context.fillRect(0, 0, 800, 600);
      const blob = await canvas.convertToBlob({ type: 'image/webp', quality: 1 });
      return [...new Uint8Array(await blob.arrayBuffer())];
    });
    return Buffer.from(bytes);
  }
  /**
   * The box drawn on `canvas` around [x, y, w, h] (fractions of the picture), found from its pixels: where the stroke
   * differs from the flat picture near each expected edge, the sides along the box's middle row, the bottom along its
   * middle column, and the top along a column four fifths across, away from the label at the top left.
   * In CSS px, with the expected edges, for checks within a pixel or two, and whether the top probe's column
   * just above the box is the picture's grey (the label isn't there).
   */
  async function boxOn(canvas: Locator, [x, y, w, h]: readonly number[]) {
    return canvas.evaluate((c: HTMLCanvasElement, box) => {
      const [bx, by, bw, bh] = box;
      const { width, height } = c;
      const scale = width / c.getBoundingClientRect().width;
      const data = c.getContext('2d')!.getImageData(0, 0, width, height).data;
      const at = (px: number, py: number) => [...data.slice((py * width + px) * 4, (py * width + px) * 4 + 3)];
      const ground = at(2, 2);
      const unlike = (px: number, py: number) => at(px, py).some((v, i) => Math.abs(v - ground[i]) > 24);
      const reach = Math.round(8 * scale);
      /** The middle of the stroke's run near `expected` (backing px) along a row or a column, in CSS px. */
      const edge = (expected: number, along: 'row' | 'column', fixed: number) => {
        const hits: number[] = [];
        for (let p = Math.max(0, Math.round(expected) - reach); p <= Math.min((along === 'row' ? width : height) - 1, Math.round(expected) + reach); p++) {
          if (along === 'row' ? unlike(p, fixed) : unlike(fixed, p)) hits.push(p);
        }
        return hits.length ? (hits.reduce((a, b) => a + b, 0) / hits.length + 0.5) / scale : NaN;
      };
      const midRow = Math.round((by + bh / 2) * height);
      const midColumn = Math.round((bx + bw / 2) * width);
      const topColumn = Math.round((bx + bw * 0.8) * width);
      const css = (v: number) => v / scale;
      let clearAbove = true;
      for (let py = Math.round(by * height - 12 * scale); py < Math.round(by * height - reach); py++) if (py >= 0 && unlike(topColumn, py)) clearAbove = false;
      return {
        drawn: [
          edge(bx * width, 'row', midRow), edge((bx + bw) * width, 'row', midRow),
          edge(by * height, 'column', topColumn), edge((by + bh) * height, 'column', midColumn),
        ],
        expected: [css(bx * width), css((bx + bw) * width), css(by * height), css((by + bh) * height)],
        clearAbove,
      };
    }, [x, y, w, h]);
  }
  /** Each confirmed track's sample at `atUs` (fractions), as the server stored it. */
  async function samplesAt(atUs: number) {
    const answer = await fixture.api<{ tracks: { id: string; confirmed_us: number | null; samples?: number[][] }[] }>('GET',
      `/cameras/${camera}/tracks?start_us=${atUs - 10 * S}&end_us=${atUs + 1}&samples=true`);
    return answer.value.tracks.filter((track) => track.confirmed_us != null && track.confirmed_us <= atUs).flatMap((track) => {
      const sample = (track.samples ?? []).find(([t]) => t === atUs);
      return sample ? [sample.slice(1, 5).map((v) => v / 65535)] : [];
    });
  }

  test('with no stored pictures the example is the illustration, said in words, after one read of the incidents', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { const url = new URL(request.url()); if (/^\/v0\/(incidents|cameras\/[^/]+\/tracks|snapshots)/.test(url.pathname)) asked.push(url.pathname); });
    await page.goto(`${fixture.origin}/settings/viewing`);
    for (const canvas of ['[data-viewing-camera]', '[data-viewing-tile]']) {
      await expect(example(page).locator(canvas)).toHaveAttribute('data-example-source', 'illustration');
      await expect(example(page).locator(canvas)).toHaveAttribute('data-example-picture', 'painted');
    }
    await expect(example(page).locator('[data-viewing-source]')).toHaveText('Illustration');
    await expect(example(page).locator('[data-viewing-caption]')).toContainText('The person walking past');
    await expect(example(page).getByRole('button', { name: 'Refresh' })).toBeEnabled();
    expect(asked).toEqual(['/v0/incidents']);
    await check('no pictures');
  });

  test('a stored snapshot with boxes is drawn with its boxes and its label, where its samples say, and kept while the rules change', async ({ context, page }) => {
    const start = await nowUs();
    // A person wide enough that their label covers only the left of the box's top edge, which is probed on its right.
    await fixture.scriptAnalysis([{ from_us: start + 2 * S, to_us: start + 6 * S, from: [0.1, 0.35, 0.36, 0.3], to: [0.5, 0.35, 0.36, 0.3] }]);
    const incident = await snapshotAfter(start);
    await open(context, page);
    const check = await watch(page);
    // The snapshot is served as a generated 4:3 picture: both drawings take its proportions, not the camera's 16:9.
    const picture = await fourByThree(page);
    const pictures: string[] = [];
    await page.route(/\/v0\/snapshots\//, (route) => {
      const url = new URL(route.request().url());
      pictures.push(`${url.pathname}${url.search}`);
      return route.fulfill({ status: 200, contentType: 'image/webp', body: picture });
    });
    await page.goto(`${fixture.origin}/settings/viewing`);
    const cameraView = example(page).locator('[data-viewing-camera]');
    const tile = example(page).locator('[data-viewing-tile]');
    const id = incident.snapshot!.id;
    await expect(cameraView).toHaveAttribute('data-example-source', id);
    await expect(tile).toHaveAttribute('data-example-source', id);
    await expect(cameraView).toHaveAttribute('data-example-picture', 'painted');
    await expect(tile).toHaveAttribute('data-example-picture', 'painted');
    await expect(cameraView).toHaveAttribute('data-drawn', '1');
    await expect(tile).toHaveAttribute('data-drawn', '1');
    await expect(cameraView).toHaveAttribute('data-labels', 'PERSON');
    const time = await clock(page, incident.snapshot!.at_us);
    await expect(example(page).locator('[data-viewing-source]')).toHaveText(new RegExp(`^From Camera 1, (today|yesterday) at ${time}$`));
    await expect(example(page).locator('[data-viewing-caption]')).toContainText('Things that are moving are drawn in full');
    for (const canvas of [cameraView, tile]) {
      expect(await canvas.evaluate((c: HTMLCanvasElement) => [c.width / c.height, c.getBoundingClientRect().width / c.getBoundingClientRect().height]
        .map((r) => r.toFixed(2)))).toEqual(['1.33', '1.33']);
    }
    // The box is drawn where the stored sample at the snapshot's moment puts it, all four edges, in both drawings.
    const [sample] = await samplesAt(incident.snapshot!.at_us);
    expect(sample).toBeDefined();
    for (const canvas of [cameraView, tile]) {
      const { drawn, expected, clearAbove } = await boxOn(canvas, sample);
      expect(drawn).toHaveLength(4);
      drawn.forEach((at, i) => expect(Math.abs(at - expected[i]), `edge ${['left', 'right', 'top', 'bottom'][i]}: drawn ${at}, sample ${expected[i]}`).toBeLessThanOrEqual(2));
      expect(clearAbove, 'the top probe is away from the label').toBe(true);
    }
    // A drawn pixel away from the box is the generated grey picture, not the empty frame.
    const pixel = await cameraView.evaluate((c: HTMLCanvasElement) => [...c.getContext('2d')!.getImageData(Math.floor(c.width * 0.9), Math.floor(c.height * 0.9), 1, 1).data].slice(0, 3));
    expect(pixel.map((v) => Math.abs(v - 96) <= 6)).toEqual([true, true, true]);

    // The rules change: the same picture stays, drawn in the new style, and it was asked for once.
    await settingsPage(page, 'viewing').locator('[data-settings-row="labels"]').getByRole('radio', { name: 'Class and confidence', exact: true }).click();
    await expect(cameraView).toHaveAttribute('data-labels', /^PERSON \d+%$/);
    await expect(cameraView).toHaveAttribute('data-example-source', id);
    await settingsPage(page, 'viewing').locator('[data-settings-row="labels"]').getByRole('radio', { name: 'Class', exact: true }).click();
    await expect(cameraView).toHaveAttribute('data-labels', 'PERSON');

    // Plain motion lighting tiles changes nothing on a camera's picture: no MOTION chip or outline there;
    // the line says what the switch does.
    const lights = settingsPage(page, 'viewing').locator('[data-viewing-control="plain_motion_tiles"]');
    await lights.check();
    await expect(example(page).locator('[data-viewing-caption]')).toContainText('the tile is outlined faintly, with MOTION');
    await expect(example(page).locator('[data-viewing-tile-chip], [data-viewing-tile-outline]')).toHaveCount(0);
    await expect(tile).toHaveAttribute('data-example-source', id);
    // Nor on the empty frame while the first choice is pending: Viewing opened again, with the
    // switch on and the snapshot's read held.
    const again = await context.newPage();
    let held = false;
    await again.route(/\/v0\/snapshots\//, () => { held = true; });
    await again.goto(`${fixture.origin}/settings/viewing`);
    await expect.poll(() => held).toBe(true);
    await expect(settingsPage(again, 'viewing').locator('[data-viewing-control="plain_motion_tiles"]')).toBeChecked();
    await expect(example(again).locator('[data-viewing-tile]')).toBeVisible();
    await expect(example(again).locator('[data-viewing-tile]')).not.toHaveAttribute('data-example-source', /./);
    await expect(example(again).locator('[data-viewing-tile-chip], [data-viewing-tile-outline]')).toHaveCount(0);
    await again.close();
    await lights.uncheck();
    await expect(example(page).locator('[data-viewing-caption]')).toContainText('the tile isn’t outlined');
    expect(pictures).toEqual([`/v0/snapshots/${id}?width=640`]);
    await check('a camera picture');
  });

  test('a mirror that never brings the catalog ends in the illustration once the 10 s are up', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { const url = new URL(request.url()); if (/^\/v0\/(incidents|cameras\/[^/]+\/tracks|snapshots)/.test(url.pathname)) asked.push(url.pathname); });
    // The mirror's first read never answers and the event socket brings nothing: no catalog, ever.
    await page.route(/\/v0\/snapshot(\?|$)/, () => {});
    await page.routeWebSocket(/\/v0\/events/, () => {});
    const opened = Date.now();
    await page.goto(`${fixture.origin}/settings/viewing`);
    const cameraView = example(page).locator('[data-viewing-camera]');
    await expect(cameraView).toBeVisible();
    await expect(cameraView).not.toHaveAttribute('data-example-source', /./);
    await expect(cameraView).toHaveAttribute('data-example-source', 'illustration', { timeout: 15_000 });
    expect(Date.now() - opened).toBeGreaterThan(9_000);
    await expect(example(page).locator('[data-viewing-source]')).toHaveText('Illustration');
    expect(asked).toEqual([]);
    await check('stalled mirror');
  });

  test('Refresh chooses again: a newer picture replaces the one shown, with nothing blank in between once chosen', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const cameraView = example(page).locator('[data-viewing-camera]');
    await expect(cameraView).toHaveAttribute('data-example-source', /^(?!illustration$)/);
    const first = await cameraView.getAttribute('data-example-source');
    const start = await nowUs();
    await fixture.scriptAnalysis([walk(start + 2 * S, 0.5)]);
    const newer = await snapshotAfter(start);
    expect(newer.snapshot!.id).not.toBe(first);
    // Without Refresh, nothing changes under the person.
    await page.waitForTimeout(500);
    await expect(cameraView).toHaveAttribute('data-example-source', first!);
    await example(page).getByRole('button', { name: 'Refresh' }).click();
    await expect(cameraView).toHaveAttribute('data-example-source', newer.snapshot!.id);
    await expect(example(page).locator('[data-viewing-source]')).toHaveText(new RegExp(`^From Camera 1, (today|yesterday) at ${await clock(page, newer.snapshot!.at_us)}$`));
    await expect(example(page).getByRole('button', { name: 'Refresh' })).toBeEnabled();
    await check('refresh');
  });

  test('leaving Viewing while its picture is being read cancels the read, and coming back chooses again', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    // The snapshot's read is held, never answered, while the page is open.
    let asked = false;
    await page.route(/\/v0\/snapshots\//, () => { asked = true; });
    const cancelled: string[] = [];
    page.on('requestfailed', (request) => { if (new URL(request.url()).pathname.startsWith('/v0/snapshots/')) cancelled.push(request.failure()?.errorText ?? ''); });
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect.poll(() => asked).toBe(true);
    await expect(example(page).locator('[data-viewing-camera]')).not.toHaveAttribute('data-example-source', /./);
    expect(cancelled).toEqual([]);
    await link(page, 'device').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    // Leaving cancelled the held read, before any new choice may start.
    await expect.poll(() => cancelled.length).toBe(1);
    await page.unroute(/\/v0\/snapshots\//);
    await link(page, 'viewing').click();
    await expect(example(page).locator('[data-viewing-camera]')).toHaveAttribute('data-example-source', /^(?!illustration$)/);
    await expect(example(page).locator('[data-viewing-camera]')).toHaveAttribute('data-example-picture', 'painted');
    expect(cancelled).toHaveLength(1);
    await check('left during a choice');
  });

  test('the reads a person without the playback grant gets (404) give the illustration: the boxes, or the picture', async ({ browser }) => {
    for (const refused of [/\/v0\/cameras\/[^/]+\/tracks\?/, /\/v0\/snapshots\//]) {
      const context = await browser.newContext({ ignoreHTTPSErrors: true });
      const tab = await context.newPage();
      await open(context, tab);
      const check = await watch(tab, [/status of 404/]);
      await tab.route(refused, (route) => route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ code: 'not_found', message: 'Not found.' }) }));
      await tab.goto(`${fixture.origin}/settings/viewing`);
      await expect(example(tab).locator('[data-viewing-camera]')).toHaveAttribute('data-example-source', 'illustration');
      await expect(example(tab).locator('[data-viewing-camera]')).toHaveAttribute('data-example-picture', 'painted');
      await expect(example(tab).locator('[data-viewing-source]')).toHaveText('Illustration');
      await check(`refused ${refused}`);
      await context.close();
    }
  });

  test('a viewer is not offered Viewing, so never sees the example', async ({ browser }) => {
    const id = crypto.randomUUID();
    await fixture.user(id, { name: 'No grants', role: 'viewer', grants: [] });
    const viewer = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await viewer.newPage();
    await useLoopbackApp(viewer, fixture.origin);
    await viewer.addCookies([await fixture.sessionCookie(id)]);
    const asked: string[] = [];
    page.on('request', (request) => { const url = new URL(request.url()); if (/^\/v0\/(incidents|cameras\/[^/]+\/tracks|snapshots)/.test(url.pathname)) asked.push(url.pathname); });
    await page.goto(`${fixture.origin}/settings/viewing`);
    // A viewer following an admin's link lands on This device.
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await expect(link(page, 'viewing')).toHaveCount(0);
    await expect(page.locator('[data-viewing-example]')).toHaveCount(0);
    // And no example read was made on the way: no incidents, tracks or snapshot.
    await page.waitForTimeout(1_000);
    expect(asked).toEqual([]);
    await viewer.close();
  });

  /** A car parked for 70 s (still after 30 s, as the server decides) and a person walking past it after 36 s. */
  async function parkedScene() {
    if (parked) return parked;
    const start = await nowUs();
    await fixture.scriptAnalysis([
      { from_us: start, to_us: start + 70 * S, from: [0.06, 0.42, 0.38, 0.3], to: [0.06, 0.42, 0.38, 0.3], class: 2 },
      walk(start + 36 * S, 0.3),
    ]);
    parked = await snapshotAfter(start + 36 * S, 150_000);
    return parked;
  }

  test('a parked car beside a person: its box is drawn as still, faint, hidden or alike as Not moving says', async ({ context, page }) => {
    test.setTimeout(240_000);
    const incident = await parkedScene();
    await setViewingOf(fixture, { not_moving: 'faint', not_moving_labels: 'off' });
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const cameraView = example(page).locator('[data-viewing-camera]');
    await expect(cameraView).toHaveAttribute('data-example-source', incident.snapshot!.id);
    // Faint: both boxes, the car's drawn faintly as still.
    await expect(cameraView).toHaveAttribute('data-drawn', '2');
    await expect(cameraView).toHaveAttribute('data-faint', '1');
    await expect(cameraView).toHaveAttribute('data-labels', 'PERSON');
    const row = settingsPage(page, 'viewing').locator('[data-settings-row="not-moving"]');
    // Hidden: the still car has no box; the person walking past keeps theirs.
    await row.getByRole('radio', { name: 'Hidden', exact: true }).click();
    await expect(cameraView).toHaveAttribute('data-drawn', '1');
    await expect(cameraView).toHaveAttribute('data-labels', 'PERSON');
    // Shown: both, alike.
    await row.getByRole('radio', { name: 'Shown', exact: true }).click();
    await expect(cameraView).toHaveAttribute('data-drawn', '2');
    await expect(cameraView).toHaveAttribute('data-faint', '0');
    await row.getByRole('radio', { name: 'Faint', exact: true }).click();
    await expect(cameraView).toHaveAttribute('data-faint', '1');
    await check('parked car');
  });

  test('saves the example screenshots: a camera’s generated picture with a parked car and a person, and the illustration', async ({ browser, browserName }) => {
    test.setTimeout(240_000);
    const dir = process.env.SW_VIEWING_SHOTS;
    test.skip(!dir || browserName !== 'chromium', 'set SW_VIEWING_SHOTS to a directory to save the screenshots (Chrome only)');
    // The parked car and the person walking past it; the pictures are the test decoder's generated grey frames with
    // the boxes painted on them.
    const incident = await parkedScene();
    // No camera video can reach a shot: every image or media request is refused (the snapshot is fetched, not an
    // image request), the camera frames too, and every socket but the event socket.
    async function guard(context: BrowserContext) {
      await context.route('**/*', (route) => {
        const request = route.request();
        const kind = request.resourceType();
        if (((kind === 'image' || kind === 'media') && !new URL(request.url()).pathname.endsWith('.svg')) || CAMERA_PICTURE.test(request.url())) return route.abort();
        return route.fallback();
      });
      await context.routeWebSocket((url) => url.pathname !== '/v0/events', (socket: WebSocketRoute) => socket.close());
    }
    await setViewingOf(fixture, { not_moving: 'faint', labels: 'class', tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off' });
    for (const [name, refuse] of [['viewing-example-camera', false], ['viewing-example-illustration', true]] as const) {
      const desk = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
      const page = await desk.newPage();
      await open(desk, page);
      await guard(desk);
      if (refuse) await page.route(/\/v0\/incidents\?/, (route) => route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [] }) }));
      await page.goto(`${fixture.origin}/settings/viewing`);
      const cameraView = example(page).locator('[data-viewing-camera]');
      await expect(cameraView).toHaveAttribute('data-example-source', refuse ? 'illustration' : incident.snapshot!.id);
      await expect(cameraView).toHaveAttribute('data-example-picture', 'painted');
      if (!refuse) await expect(cameraView).toHaveAttribute('data-drawn', '2');
      await example(page).scrollIntoViewIfNeeded();
      await page.screenshot({ path: `${dir}/${name}.png` });
      await example(page).screenshot({ path: `${dir}/${name}-close.png` });
      await desk.close();
    }
  });

  // Last: it removes the fixture's only camera.
  test('the example’s camera removed on another device: its picture goes at once, for the illustration', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/viewing`);
    const cameraView = example(page).locator('[data-viewing-camera]');
    await expect(cameraView).toHaveAttribute('data-example-source', /^(?!illustration$)/);
    await expect(example(page).locator('[data-viewing-source]')).toHaveText(/^From Camera 1, /);
    await fixture.removeCamera(0);
    await expect(cameraView).toHaveAttribute('data-example-source', 'illustration');
    await expect(example(page).locator('[data-viewing-tile]')).toHaveAttribute('data-example-source', 'illustration');
    await expect(example(page).locator('[data-viewing-source]')).toHaveText('Illustration');
    await expect(example(page).getByRole('button', { name: 'Refresh' })).toBeEnabled();
    await check('camera removed');
  });
});

/** Replaces fields of a server's Viewing, as an admin on another device would. */
async function setViewingOf(fixture: RecorderFixture, change: Partial<Viewing>) {
  const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
  await fixture.api('PUT', '/viewing', { ...current.value.value, ...change }, { 'If-Match': current.etag ?? '' });
}
