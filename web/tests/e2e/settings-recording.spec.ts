import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request } from '@playwright/test';
import type { Item_for_Camera, Item_for_Profiles_for_Array_of_ReadSetting as Item_for_Profiles, Item_for_Template, PutCamera, RetentionPreview, Status } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, standInPicture } from './sample-stills';

// Settings → Recording, a camera's Recording group and the per-stream pages, in Chrome and WebKit, against the fixture server built with its test hooks. Every context goes through
// useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted. Nothing here saves or attaches a
// picture of a camera: assertions read the address, attributes, text, the requests the page sends and the server's
// answers. The screenshots (only with SW_RECORDING_SHOTS=1) answer every picture request with a generated grey
// still and open no video, so no camera's picture is in them.
//
// The fixture's footage is seconds old, and the server always keeps the newest hour: its own estimate of any change
// is "nothing goes". Where a test needs footage to go, `inflate` lets the real estimate through and adds figures to
// its answer (as a server with days of footage would give); the apply still goes to the real server, which makes the
// change.

type TestWindow = Window & { __cspViolations?: string[] };
const DAY = 86_400_000_000;
const HOUR = 3_600_000_000;
const GB = 1_000_000_000;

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

/** Every write the page sends (method and path), from now on. */
function writes(page: Page) {
  const sent: string[] = [];
  page.on('request', (request: Request) => {
    if (request.method() !== 'GET') sent.push(`${request.method()} ${new URL(request.url()).pathname}`);
  });
  return sent;
}

const isApply = (request: Request) => request.method() === 'POST' && /^\/v0\/retention-previews\/[^/]+\/apply$/.test(new URL(request.url()).pathname);
const isPreview = (request: Request) => request.method() === 'POST' && new URL(request.url()).pathname === '/v0/retention-previews';
const cameraPut = (page: Page, id: string) => page.waitForRequest((request) => request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/cameras/${id}`);

/**
 * The server's estimates, with figures: the real answer, and for each camera in `ids` that it counted nothing for,
 * 192 hours of main and 190 of sub from a month ago and 412 events (`stale` changes the figures for an estimate made
 * again). The apply is the real server's.
 */
async function inflate(page: Page, ids: readonly string[], figures = { main: 192, events: 412 }, gate?: Promise<void>) {
  await page.route('**/v0/retention-previews', async (route) => {
    if (gate) await gate;
    const response = await route.fetch();
    if (response.status() !== 201) {
      await route.fulfill({ response });
      return;
    }
    const preview = await response.json() as RetentionPreview;
    const at = preview.estimate.at_us;
    for (const id of ids) {
      const camera = preview.estimate.cameras.find((each) => each.camera_id === id);
      const streams = [
        { stream: 'main', recorded_us: figures.main * HOUR, bytes: 48 * GB, first_us: at - 31 * DAY, last_us: at - 15 * DAY },
        // Both streams span the same calendar days even when the estimate ran near midnight.
        { stream: 'sub', recorded_us: (figures.main - 2) * HOUR, bytes: 4 * GB, first_us: at - 31 * DAY, last_us: at - 15 * DAY },
      ] as RetentionPreview['estimate']['cameras'][number]['streams'];
      if (camera) Object.assign(camera, { streams, events: figures.events });
      else preview.estimate.cameras.push({ camera_id: id, streams, events: figures.events });
    }
    await route.fulfill({ response, json: preview });
  });
}

/** Opens a pop-up and chooses the option with this value. */
async function choose(page: Page, name: string, value: string) {
  await page.locator(`[data-popup="${name}"] [data-popup-button]`).click();
  await page.locator(`[data-popup="${name}"] [data-popup-list] [data-value="${value}"]`).click();
}

/** Types into a Before / After an event field and leaves it with Return. */
async function enterSeconds(page: Page, id: string, seconds: string) {
  const input = page.locator(`[data-seconds="${id}"]`);
  await input.fill(seconds);
  await input.press('Enter');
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
  header[8] = 8;
  header[9] = 0;
  const raw = Buffer.alloc((width + 1) * height);
  for (let y = 0; y < height; y++) raw.fill(0x5a, y * (width + 1) + 1, (y + 1) * (width + 1));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

type Leaf = { key: string; value: unknown };

test.describe('settings recording', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** Camera 1, Camera 2 and Camera 3, each recording both streams continuously to the fixture's footage location. */
  let A: string, B: string, C: string;

  /** The server takes at most five redemptions a minute from one address: each one here waits until it fits. */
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

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    await redemption();
    fixture = await RecorderFixture.start(3, 'h264');
    await redemption();
    admin = await fixture.sessionCookie();
    [A, B, C] = fixture.cameras.map((camera) => camera.id);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  const cameraItem = async (id: string) => (await fixture.api<Item_for_Camera>('GET', '/cameras/' + id)).value;
  async function putCamera(id: string, change: (value: PutCamera) => PutCamera) {
    const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
    const { enabled: _enabled, ...value } = current.value.value as PutCamera & { enabled?: boolean };
    await fixture.api('PUT', '/cameras/' + id, change(value as PutCamera), { 'If-Match': current.etag ?? '' });
  }
  /** Sets `key` on the camera's streams as its own value (or removes it with `undefined`). */
  const setLeaf = (id: string, key: string, main: unknown, sub: unknown = main) => putCamera(id, (value) => {
    const put = (leaves: Leaf[], to: unknown) => [...leaves.filter((leaf) => leaf.key !== key), ...(to === undefined ? [] : [{ key, value: to }])];
    return { ...value, settings: { main: put(value.settings.main as Leaf[], main), sub: put(value.settings.sub as Leaf[], sub) } } as PutCamera;
  });
  const leaf = (item: Item_for_Camera, stream: 'main' | 'sub', key: string) => (item.value.settings[stream] as Leaf[]).find((each) => each.key === key)?.value;
  /** Back to how the fixture made it: its own location and continuous on both streams, no preset, active. */
  async function restore(id: string) {
    const original = fixture.cameras.find((camera) => camera.id === id)!.config;
    const { enabled: _enabled, ...config } = original as PutCamera & { enabled?: boolean };
    await putCamera(id, (value) => ({ ...config, state: value.state, template_id: null } as PutCamera));
    if ((await cameraItem(id)).value.state !== 'active') await fixture.setCameraState(id, 'active');
  }
  async function addPreset(name: string, main: Leaf[], sub: Leaf[] = []) {
    const id = randomUUID();
    await fixture.api('PUT', '/templates/' + id, { name, settings: { main, sub } }, { 'If-None-Match': '*' });
    return id;
  }
  async function deletePreset(id: string) {
    const current = await fixture.api<Item_for_Template>('GET', '/templates/' + id).catch(() => null);
    if (current) await fixture.api('DELETE', '/templates/' + id, undefined, { 'If-Match': current.etag ?? '' });
  }

  const recording = (page: Page) => page.locator('[data-settings-group="recording"]');
  const row = (page: Page, id: string) => page.locator(`[data-settings-row="${id}"]`);
  const dialog = (page: Page, name: string) => page.locator(`[data-settings-dialog="${name}"]`);

  test('the Record pop-up: the nine combinations both ways, one PUT with both modes, and Stop recording asked first', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const button = recording(page).locator('[data-popup="record"] [data-popup-button]');
      await expect(button).toHaveText('Main and sub all the time');
      // The source of a camera's own value, with Use default.
      await expect(row(page, 'record').locator('[data-source="own"]')).toHaveText('Own value');

      // The list: the five people use, a separator, the other four.
      await button.click();
      const list = recording(page).locator('[data-popup="record"] [data-popup-list]');
      await expect(list.locator('[role="option"]')).toHaveText([
        'Main and sub all the time', 'Sub all the time, main around events', 'Both around events', 'Sub all the time, no main',
        'Don’t record: live only', 'Main all the time, sub around events', 'Main all the time, no sub', 'Main around events, no sub',
        'Sub around events, no main',
      ].map((label) => new RegExp(`^✓?\\s*${label}$`)));
      await expect(list.locator('[role="separator"]')).toHaveCount(1);
      await page.keyboard.press('Escape');
      await expect(list).toHaveCount(0);

      // Each combination set on the server is shown as its words.
      const nine: [string, string, string][] = [
        ['continuous', 'continuous', 'Main and sub all the time'], ['incidents', 'continuous', 'Sub all the time, main around events'],
        ['incidents', 'incidents', 'Both around events'], ['off', 'continuous', 'Sub all the time, no main'], ['off', 'off', 'Don’t record: live only'],
        ['continuous', 'incidents', 'Main all the time, sub around events'], ['continuous', 'off', 'Main all the time, no sub'],
        ['incidents', 'off', 'Main around events, no sub'], ['off', 'incidents', 'Sub around events, no main'],
      ];
      for (const [main, sub, words] of nine) {
        await setLeaf(A, 'mode', main, sub);
        await expect(button, `${main}/${sub}`).toHaveText(words);
      }
      await setLeaf(A, 'mode', 'continuous');
      await expect(button).toHaveText('Main and sub all the time');

      // Choosing one sends one PUT with both streams' modes.
      sent.length = 0;
      const put = cameraPut(page, A);
      await choose(page, 'record', 'both-events');
      const body = (await put).postDataJSON() as PutCamera;
      expect([(body.settings.main as Leaf[]).find((each) => each.key === 'mode')?.value, (body.settings.sub as Leaf[]).find((each) => each.key === 'mode')?.value]).toEqual(['incidents', 'incidents']);
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'mode'), leaf(item, 'sub', 'mode')]; }).toEqual(['incidents', 'incidents']);
      expect(sent.filter((each) => each === `PUT /v0/cameras/${A}`)).toHaveLength(1);
      await expect(button).toHaveText('Both around events');

      // One that stops a stream asks first; Cancel sends nothing.
      sent.length = 0;
      await choose(page, 'record', 'sub-only');
      await expect(dialog(page, 'ask-first')).toContainText('Stop recording Camera 1’s main stream?');
      await dialog(page, 'ask-first').locator('[data-dialog-cancel]').click();
      await expect(dialog(page, 'ask-first')).toHaveCount(0);
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await expect(button).toHaveText('Both around events');
      const stopped = cameraPut(page, A);
      await choose(page, 'record', 'sub-only');
      await dialog(page, 'ask-first').locator('[data-confirm]').click();
      await stopped;
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'mode'), leaf(item, 'sub', 'mode')]; }).toEqual(['off', 'continuous']);
      await expect(button).toHaveText('Sub all the time, no main');
      await policy('after the Record pop-up');
    } finally {
      await restore(A);
    }
  });

  test('a row whose streams differ says so and opens the per-stream page, where each stream has its own rows', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    try {
      await setLeaf(A, 'pre_roll_us', 5_000_000, 8_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(recording(page).locator('[data-sub-differs="before-event"]')).toHaveText('Main stream; sub differs');
      await expect(recording(page).locator('[data-row-value="before-event"]')).toContainText('5 s');
      await expect(recording(page).locator('[data-sub-differs]')).toHaveCount(1);
      await row(page, 'before-event').click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}/streams`);
      await expect(page.locator('[data-seconds="main-before-event"]')).toHaveValue('5');
      await expect(page.locator('[data-seconds="sub-before-event"]')).toHaveValue('8');
      // The sub stream's own value changed here goes to the sub stream alone.
      const put = cameraPut(page, A);
      await enterSeconds(page, 'sub-before-event', '5');
      const body = (await put).postDataJSON() as PutCamera;
      expect((body.settings.main as Leaf[]).find((each) => each.key === 'pre_roll_us')?.value).toBe(5_000_000);
      expect((body.settings.sub as Leaf[]).find((each) => each.key === 'pre_roll_us')?.value).toBe(5_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('5');
      await expect(recording(page).locator('[data-sub-differs]')).toHaveCount(0);
      await policy('the per-stream page');
    } finally {
      await restore(A);
    }
  });

  test('the UI’s limits refuse a new entry outside them and keep a valid stored value outside them until it is changed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      // 30 s before an event, set through the API: more than the UI offers, shown and kept.
      await setLeaf(A, 'pre_roll_us', 30_000_000);
      await setLeaf(A, 'post_roll_us', 900_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('30');
      await expect(page.locator('[data-seconds="after-event"]')).toHaveValue('900');
      // Leaving the field unchanged sends nothing.
      await enterSeconds(page, 'before-event', '30');
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      // A new entry outside the limits is refused, says the limits, and the stored value stays.
      await enterSeconds(page, 'before-event', '25');
      await expect(page.locator('[data-row-line="bad"]').filter({ hasText: 'Before an event' })).toHaveText('Before an event can be 0 to 20 s. This is still 30 s.');
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('30');
      await enterSeconds(page, 'after-event', '700');
      await expect(page.locator('[data-row-line="bad"]').filter({ hasText: 'After an event can be 0 to 10 min. This is still 15 min.' })).toBeVisible();
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      expect(leaf(await cameraItem(A), 'main', 'pre_roll_us')).toBe(30_000_000);
      // One inside them is saved on both streams.
      const put = cameraPut(page, A);
      await enterSeconds(page, 'before-event', '12');
      await put;
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'pre_roll_us'), leaf(item, 'sub', 'pre_roll_us')]; }).toEqual([12_000_000, 12_000_000]);
      await expect(page.locator('[data-row-line="bad"]').filter({ hasText: 'Before an event' })).toHaveCount(0);
      await policy('the limits');
    } finally {
      await restore(A);
    }
  });

  test('a 412 through the engine: a change elsewhere to another field is sent again; to the row’s own field it is the row’s conflict line', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const answers: number[] = [];
    page.on('response', (response) => {
      if (response.request().method() === 'PUT' && new URL(response.url()).pathname === `/v0/cameras/${A}`) answers.push(response.status());
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toBeEnabled();

      // Renamed on another device while this page hears nothing: the change is made on the new item, the name kept.
      mirror.hold();
      await putCamera(A, (value) => ({ ...value, name: 'Porch' }));
      await enterSeconds(page, 'before-event', '6');
      await expect.poll(() => answers).toEqual([412, 200]);
      const renamed = await cameraItem(A);
      expect([renamed.value.name, leaf(renamed, 'main', 'pre_roll_us'), leaf(renamed, 'sub', 'pre_roll_us')]).toEqual(['Porch', 6_000_000, 6_000_000]);
      await expect(page.locator('[data-row-line]')).toHaveCount(0);
      mirror.release();

      // Before an event set on another device: the row's conflict line, nothing overwritten, then Change to 9 s.
      answers.length = 0;
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 3_000_000);
      await enterSeconds(page, 'before-event', '9');
      const conflict = page.locator('[data-row-line="slow"]');
      await expect(conflict).toContainText('Changed on another device a moment ago, to 3 s, so your change to 9 s wasn’t made.');
      expect(answers).toEqual([412]);
      expect(leaf(await cameraItem(A), 'main', 'pre_roll_us')).toBe(3_000_000);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('3');
      mirror.release();
      await conflict.locator('[data-row-line-action="change-to"]').click();
      await expect.poll(async () => leaf(await cameraItem(A), 'sub', 'pre_roll_us')).toBe(9_000_000);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('9');
      await policy('after the 412s');
    } finally {
      mirror.release();
      await restore(A);
    }
  });

  test('Keep footage asks first with the estimate, and makes the change only through its apply once confirmed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    await inflate(page, [A]);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(7 * DAY));
      const sheet = dialog(page, 'retention');
      await expect(sheet).toContainText('Keep Camera 1’s footage for 7 days?');
      await expect(sheet.locator(`[data-retention-camera="${A}"] li`)).toHaveText([
        /^Main stream: about 192 hours of footage, \d{1,2} \w{3}( \d{4})? – \d{1,2} \w{3}( \d{4})?$/,
        'Sub stream: about 190 hours, the same days',
        'About 412 events, with their pictures',
      ]);
      await expect(sheet.locator('[data-retention-incomplete]')).toHaveCount(0);
      await expect(sheet.locator('[data-confirm]')).toHaveText('Delete Older Footage');
      // Cancel: nothing is written.
      await sheet.locator('[data-dialog-cancel]').click();
      await page.waitForTimeout(300);
      expect(sent.filter((each) => !each.endsWith('/retention-previews'))).toEqual([]);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();

      // Confirmed: the change goes through the estimate's apply, never a PUT.
      sent.length = 0;
      await choose(page, 'keep-footage', String(7 * DAY));
      const applied = page.waitForRequest(isApply);
      await dialog(page, 'retention').locator('[data-confirm]').click();
      await applied;
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'max_age_us'), leaf(item, 'sub', 'max_age_us')]; }).toEqual([7 * DAY, 7 * DAY]);
      expect(sent.filter((each) => each.startsWith('PUT'))).toEqual([]);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      await expect(recording(page).locator('[data-popup="keep-footage"] [data-popup-button]')).toHaveText('7 days');
      await policy('the retention sheet');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('Custom… sets Keep footage in days and Use at most in GB, through the row’s own save', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      // Keep footage: 45 days, which the server's estimate says deletes nothing here, so it's applied at once.
      await choose(page, 'keep-footage', 'custom');
      const sheet = dialog(page, 'amount');
      await expect(sheet.locator('[data-amount-set]')).toBeDisabled();
      await sheet.locator('[data-amount]').fill('0');
      await expect(sheet.locator('[data-amount-set]')).toBeDisabled();
      await sheet.locator('[data-amount]').fill('45');
      const applied = page.waitForRequest(isApply);
      await sheet.locator('[data-amount-set]').click();
      await applied;
      await expect.poll(async () => { const item = await cameraItem(B); return [leaf(item, 'main', 'max_age_us'), leaf(item, 'sub', 'max_age_us')]; }).toEqual([45 * DAY, 45 * DAY]);
      await expect(recording(page).locator('[data-popup="keep-footage"] [data-popup-button]')).toHaveText('45 days');
      // Use at most: 300 GB; Custom… starts from the value set, and Return sets it.
      await choose(page, 'use-at-most', 'custom');
      await dialog(page, 'amount').locator('[data-amount]').fill('300');
      const limited = page.waitForRequest(isApply);
      await dialog(page, 'amount').locator('[data-amount]').press('Enter');
      await limited;
      await expect.poll(async () => leaf(await cameraItem(B), 'sub', 'max_bytes')).toBe(300 * GB);
      await expect(recording(page).locator('[data-popup="use-at-most"] [data-popup-button]')).toHaveText('300 GB');
      await choose(page, 'use-at-most', 'custom');
      await expect(dialog(page, 'amount').locator('[data-amount]')).toHaveValue('300');
      await dialog(page, 'amount').getByRole('button', { name: 'Cancel' }).click();
      await expect(dialog(page, 'amount')).toHaveCount(0);
      await policy('Custom…');
    } finally {
      await restore(B);
    }
  });

  test('no sheet when the estimate is complete and nothing goes: the change is applied at once', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const previews: Request[] = [];
    page.on('request', (request) => { if (isPreview(request)) previews.push(request); });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      const applied = page.waitForRequest(isApply);
      await choose(page, 'keep-footage', String(14 * DAY));
      await applied;
      await expect.poll(async () => leaf(await cameraItem(B), 'main', 'max_age_us')).toBe(14 * DAY);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(previews).toHaveLength(1);
      expect(previews[0].postDataJSON()).toMatchObject({ kind: 'camera', id: B });
      await policy('nothing goes');
    } finally {
      await restore(B);
    }
  });

  test('an incomplete estimate always asks, naming the location that isn’t connected', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    await fixture.footageAway(true);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(30 * DAY));
      const sheet = dialog(page, 'retention');
      await expect(sheet.locator('[data-retention-incomplete]')).toContainText('Incomplete.');
      await expect(sheet.locator('[data-retention-incomplete]')).toContainText('“Synthetic footage” isn’t connected');
      await sheet.locator('[data-dialog-cancel]').click();
      await page.waitForTimeout(300);
      expect(sent.filter((each) => each !== 'POST /v0/retention-previews')).toEqual([]);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      // Save to marks the location that isn't connected.
      await recording(page).locator('[data-popup="save-to"] [data-popup-button]').click();
      await expect(recording(page).locator('[data-popup="save-to"] [role="option"]')).toContainText(['Recordings', 'Synthetic footage · not connected']);
      await page.keyboard.press('Escape');
      await policy('the incomplete estimate');
    } finally {
      await fixture.footageAway(false);
      await restore(A);
    }
  });

  test('a preview that went stale asks again with the new figures, and nothing is deleted until confirmed again', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/409/]);
    let figures = { main: 192, events: 412 };
    await page.route('**/v0/retention-previews', async (route) => {
      const response = await route.fetch();
      if (response.status() !== 201) return route.fulfill({ response });
      const preview = await response.json() as RetentionPreview;
      const at = preview.estimate.at_us;
      preview.estimate.cameras = [{ camera_id: A, events: figures.events, streams: [
        { stream: 'main', recorded_us: figures.main * HOUR, bytes: 48 * GB, first_us: at - 31 * DAY, last_us: at - 15 * DAY },
      ] }];
      await route.fulfill({ response, json: preview });
    });
    const applies: number[] = [];
    page.on('response', (response) => { if (isApply(response.request())) applies.push(response.status()); });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(3 * DAY));
      const sheet = dialog(page, 'retention');
      await expect(sheet.locator(`[data-retention-camera="${A}"]`)).toContainText('about 192 hours');
      await expect(sheet.locator('[data-retention-again]')).toHaveCount(0);
      // The camera changes elsewhere while the sheet is open: its apply is stale.
      await putCamera(A, (value) => ({ ...value, name: 'Porch' }));
      figures = { main: 200, events: 430 };
      await sheet.locator('[data-confirm]').click();
      await expect(sheet.locator('[data-retention-again]')).toBeVisible();
      await expect(sheet.locator(`[data-retention-camera="${A}"]`)).toContainText('about 200 hours');
      await expect(sheet.locator(`[data-retention-camera="${A}"]`)).toContainText('About 430 events');
      expect(applies).toEqual([409]);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      await sheet.locator('[data-confirm]').click();
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(applies).toEqual([409, 200]);
      const item = await cameraItem(A);
      expect([item.value.name, leaf(item, 'main', 'max_age_us')]).toEqual(['Porch', 3 * DAY]);
      await policy('the stale preview');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('a busy server (429) says so with Try Again and never saves without asking', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/429/]);
    const sent = writes(page);
    await page.route('**/v0/retention-previews', (route) => route.fulfill({
      status: 429, contentType: 'application/json', headers: { 'Retry-After': '1' },
      body: JSON.stringify({ code: 'rate_limited', message: 'Too many estimates.' }),
    }));
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(3 * DAY));
      const line = page.locator('[data-row-line="bad"]');
      await expect(line).toContainText('The server is busy');
      await expect(line.locator('[data-row-line-action="try-again"]')).toHaveText('Try Again');
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(sent.filter((each) => each !== 'POST /v0/retention-previews')).toEqual([]);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();

      // Try Again estimates again; with figures it asks.
      await page.unroute('**/v0/retention-previews');
      await inflate(page, [A]);
      await line.locator('[data-row-line-action="try-again"]').click();
      await expect(dialog(page, 'retention')).toContainText('Keep Camera 1’s footage for 3 days?');
      await dialog(page, 'retention').locator('[data-dialog-cancel]').click();
      expect(sent.filter((each) => each !== 'POST /v0/retention-previews')).toEqual([]);
      await policy('the busy server');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('a preset: a camera following it asks with the estimate, Use default then shows the preset’s value, and Delete Preset is refused while it’s used', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    const preset = await addPreset('Incident main', [{ key: 'mode', value: 'incidents' }, { key: 'max_age_us', value: DAY }], [{ key: 'max_age_us', value: DAY }]);
    await inflate(page, [B]);
    try {
      // Settings from: following a preset that shortens retention asks with the estimate.
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await choose(page, 'settings-from', preset);
      const sheet = dialog(page, 'retention');
      await expect(sheet).toContainText('Change Camera 2 to follow Incident main?');
      await expect(sheet.locator(`[data-retention-camera="${B}"]`)).toContainText('about 192 hours');
      await sheet.locator('[data-confirm]').click();
      await expect.poll(async () => (await cameraItem(B)).value.template_id).toBe(preset);
      await expect(recording(page).locator('[data-popup="keep-footage"] [data-popup-button]')).toHaveText('1 day');
      await expect(row(page, 'keep-footage').locator('[data-source="preset"]')).toHaveText('From Incident main');

      // The camera's own modes win over the preset's: Use default removes them, and the row shows the preset's source.
      await expect(row(page, 'record').locator('[data-source="own"]')).toHaveText('Own value');
      const put = cameraPut(page, B);
      await row(page, 'record').locator('[data-use-default="record"]').click();
      const body = (await put).postDataJSON() as PutCamera;
      expect((body.settings.main as Leaf[]).some((each) => each.key === 'mode')).toBe(false);
      await expect(row(page, 'record').locator('[data-source="preset"]')).toHaveText('From Incident main');
      // Main from the preset (around events), sub from the defaults.
      const defaults = (await fixture.api<Item_for_Profiles>('GET', '/defaults')).value.value;
      const subMode = (defaults.sub as Leaf[]).find((each) => each.key === 'mode')?.value;
      await expect(recording(page).locator('[data-popup="record"] [data-popup-button]'))
        .toHaveText(subMode === 'continuous' ? 'Sub all the time, main around events' : subMode === 'incidents' ? 'Both around events' : 'Main around events, no sub');

      // The Recording page lists the preset and who follows it.
      await page.goto(`${fixture.origin}/settings/recording`);
      await expect(page.locator(`[data-preset-count="${preset}"]`)).toHaveText('1 camera');
      await row(page, `preset-${preset}`).click();
      await expect(page.locator(`[data-preset-user="${B}"]`)).toHaveText('Camera 2');
      await expect(row(page, 'record').locator('[data-source="own"]')).toHaveText('Set in this preset');

      // Delete Preset is refused while Camera 2 follows it, naming it; nothing is sent.
      sent.length = 0;
      await page.locator('[data-preset-delete]').click();
      await expect(page.locator('[data-row-line="bad"]')).toHaveText('“Incident main” can’t be deleted while Camera 2 follows it. Change its Settings from first.');
      await expect(dialog(page, 'delete-preset')).toHaveCount(0);
      expect(sent).toEqual([]);

      // Rename… renames it everywhere it's shown.
      await page.locator('[data-preset-rename]').click();
      await dialog(page, 'rename').locator('[data-rename-name]').fill('Around events');
      await dialog(page, 'rename').locator('[data-rename-save]').click();
      await expect.poll(async () => (await fixture.api<Item_for_Template>('GET', '/templates/' + preset)).value.value.name).toBe('Around events');
      await expect(page.getByRole('heading', { level: 1, name: 'Around events' })).toBeVisible();

      // Once no camera follows it, it can be deleted.
      await putCamera(B, (value) => ({ ...value, template_id: null }));
      await expect(page.locator(`[data-preset-user="${B}"]`)).toHaveCount(0);
      await page.locator('[data-preset-delete]').click();
      await dialog(page, 'delete-preset').locator('[data-confirm]').click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/recording`);
      await expect(row(page, `preset-${preset}`)).toHaveCount(0);
      expect((await fixture.api('GET', '/templates/' + preset).catch((error: Error) => error)) instanceof Error).toBe(true);
      await policy('the preset');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(B);
      await deletePreset(preset);
    }
  });

  test('New Preset… makes one and opens its page', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    let made: string | null = null;
    try {
      await page.goto(`${fixture.origin}/settings/recording`);
      await page.locator('[data-new-preset]').click();
      await dialog(page, 'new-preset').locator('[data-preset-name]').fill('Driveway');
      await dialog(page, 'new-preset').locator('[data-preset-create]').click();
      await expect(page).toHaveURL(new RegExp(`${fixture.origin}/settings/recording/presets/[0-9a-f-]{36}$`));
      made = new URL(page.url()).pathname.split('/').at(-1)!;
      await expect(page.getByRole('heading', { level: 1, name: 'Driveway' })).toBeVisible();
      expect((await fixture.api<Item_for_Template>('GET', '/templates/' + made)).value.value).toEqual({ name: 'Driveway', settings: { main: [], sub: [] } });
      // A preset's row from the defaults says so, and setting it makes it the preset's own.
      await expect(row(page, 'before-event').locator('[data-source="default"]')).toHaveText('Default');
      await enterSeconds(page, 'before-event', '4');
      await expect.poll(async () => ((await fixture.api<Item_for_Template>('GET', '/templates/' + made!)).value.value.settings.main as Leaf[])
        .find((each) => each.key === 'pre_roll_us')?.value).toBe(4_000_000);
      await expect(row(page, 'before-event').locator('[data-source="own"]')).toHaveText('Set in this preset');
      await policy('New Preset');
    } finally {
      if (made) await deletePreset(made);
    }
  });

  test('Use Defaults that shortens retention asks with the estimate and the values that change', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const preset = await addPreset('One day', [{ key: 'max_age_us', value: DAY }], [{ key: 'max_age_us', value: DAY }]);
    await putCamera(C, (value) => ({ ...value, template_id: preset }));
    await setLeaf(C, 'max_age_us', 90 * DAY);
    await inflate(page, [C]);
    try {
      await page.goto(`${fixture.origin}/settings/recording`);
      // Every fixture camera has its own recording values.
      for (const id of [A, B, C]) await expect(row(page, `own-${id}`)).toBeVisible();
      await expect(row(page, `own-${C}`)).toContainText('Keep footage: 90 days');
      await page.locator(`[data-use-defaults="${C}"]`).click();
      const sheet = dialog(page, 'use-defaults');
      await expect(sheet).toContainText('Use the defaults for Camera 3’s recording?');
      await expect(sheet.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 1 day');
      await sheet.locator('[data-use-defaults-confirm]').click();
      const retention = dialog(page, 'retention');
      await expect(retention.locator(`[data-retention-camera="${C}"]`)).toContainText('about 192 hours');
      await expect(retention.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 1 day');
      const applied = page.waitForRequest(isApply);
      await retention.locator('[data-confirm]').click();
      await applied;
      await expect.poll(async () => { const item = await cameraItem(C); return [item.value.settings.main.length, item.value.settings.sub.length, item.value.template_id]; })
        .toEqual([0, 0, preset]);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      await expect(row(page, `own-${C}`)).toHaveCount(0);
      await policy('Use Defaults');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(C);
      await deletePreset(preset);
    }
  });

  test('Copy to Other Cameras: each section onto a Hidden and a Disabled camera, which keep their states in the camera and the catalog', async ({ context, page }) => {
    test.setTimeout(180_000);
    await open(context, page);
    const policy = await watch(page);
    await fixture.setCameraState(B, 'hidden');
    await fixture.setCameraState(C, 'disabled');
    const states = async () => {
      const catalog = (await fixture.api<{ items: { id: string; value: { state?: string } }[] }>('GET', '/catalog')).value.items;
      return [(await cameraItem(B)).value.state, (await cameraItem(C)).value.state,
        catalog.find((item) => item.id === B)?.value.state, catalog.find((item) => item.id === C)?.value.state];
    };
    try {
      await setLeaf(A, 'pre_roll_us', 7_000_000);
      await setLeaf(A, 'max_age_us', 60 * DAY);
      await setLeaf(A, 'fps', 15);
      await inflate(page, [B, C]);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const sections = {
        recording: (item: Item_for_Camera) => leaf(item, 'main', 'pre_roll_us') === 7_000_000,
        retention: (item: Item_for_Camera) => leaf(item, 'sub', 'max_age_us') === 60 * DAY,
        video: (item: Item_for_Camera) => leaf(item, 'main', 'fps') === 15 && leaf(item, 'main', 'pre_roll_us') === undefined,
      };
      for (const section of ['recording', 'retention', 'video'] as const) {
        // Each section alone: the targets start from the fixture's values, and keep their states.
        for (const id of [B, C]) {
          const { enabled: _enabled, ...config } = fixture.cameras.find((camera) => camera.id === id)!.config as PutCamera & { enabled?: boolean };
          await putCamera(id, (value) => ({ ...config, state: value.state } as PutCamera));
        }
        await recording(page).locator('[data-copy-open]').click();
        const sheet = dialog(page, 'copy');
        for (const each of ['recording', 'retention', 'video'] as const) {
          await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === section);
        }
        await expect(sheet.locator(`[data-copy-target="${B}"] [data-copy-state="hidden"]`)).toHaveText('Hidden');
        await expect(sheet.locator(`[data-copy-target="${C}"] [data-copy-state="disabled"]`)).toHaveText('Disabled');
        await sheet.locator(`[data-copy-target="${B}"] input`).check();
        await sheet.locator(`[data-copy-target="${C}"] input`).check();
        const request = page.waitForRequest((each) => each.method() === 'POST' && ['/v0/settings/copy', '/v0/retention-previews'].includes(new URL(each.url()).pathname));
        await sheet.locator('[data-copy-confirm]').click();
        const sent = await request;
        // Retention goes through the estimate, which asks here (footage goes on both): never straight to the copy.
        expect(new URL(sent.url()).pathname, section).toBe(section === 'retention' ? '/v0/retention-previews' : '/v0/settings/copy');
        const body = sent.postDataJSON() as { sections?: string[]; kind?: string; value?: { sections: string[] } };
        expect(body.sections ?? body.value?.sections).toEqual([section]);
        if (section === 'retention') {
          const retention = dialog(page, 'retention');
          await expect(retention).toContainText('Copy Camera 1’s retention to 2 cameras?');
          await expect(retention.locator(`[data-retention-camera="${B}"]`)).toContainText('about 192 hours');
          await expect(retention.locator(`[data-retention-camera="${C}"]`)).toContainText('about 192 hours');
          const applied = page.waitForRequest(isApply);
          await retention.locator('[data-confirm]').click();
          await applied;
        }
        await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 2 cameras.');
        expect(await states(), section).toEqual(['hidden', 'disabled', 'hidden', 'disabled']);
        for (const id of [B, C]) expect(sections[section](await cameraItem(id)), `${section} on ${id}`).toBe(true);
      }
      // The Cameras list shows them as they were.
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(page.locator(`[data-settings-camera="${B}"]`)).toHaveAttribute('data-state', 'hidden');
      await expect(page.locator(`[data-settings-camera="${C}"]`)).toHaveAttribute('data-state', 'disabled');
      await policy('the copies');
    } finally {
      await restore(A);
      await restore(B);
      await restore(C);
    }
  });

  /** Holds every apply until `release`, then answers it 409 `stale_preview` without reaching the server. */
  async function holdApplies(page: Page) {
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route('**/v0/retention-previews/*/apply', async (route) => {
      await held;
      await route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ code: 'stale_preview', message: 'Stale.' }) });
    });
    return () => release();
  }

  test('Cancel while a row’s apply is out ends the attempt; its 409 starts nothing more', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/409/]);
    await inflate(page, [A]);
    let previews = 0;
    page.on('request', (request) => { if (isPreview(request)) previews++; });
    const release = await holdApplies(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(7 * DAY));
      const sheet = dialog(page, 'retention');
      const applying = page.waitForRequest(isApply);
      await sheet.locator('[data-confirm]').click();
      await applying;
      await sheet.locator('[data-dialog-cancel]').click();
      await expect(sheet).toHaveCount(0);
      expect(previews).toBe(1);
      release();
      await expect(page.locator('[data-row-line]').filter({ hasText: 'Nothing was changed' })).toBeVisible();
      await page.waitForTimeout(500);
      expect(previews).toBe(1);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      await policy('Cancel, then 409');
    } finally {
      await page.unroute('**/v0/retention-previews/*/apply');
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('Cancel while Copy’s apply is out ends the attempt; its 409 starts nothing more', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/409/]);
    await setLeaf(A, 'max_age_us', DAY);
    await inflate(page, [B]);
    let previews = 0;
    page.on('request', (request) => { if (isPreview(request)) previews++; });
    const release = await holdApplies(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      await dialog(page, 'copy').locator(`[data-copy-target="${B}"] input`).check();
      await dialog(page, 'copy').locator('[data-copy-confirm]').click();
      const sheet = dialog(page, 'retention');
      await expect(sheet.locator(`[data-retention-camera="${B}"]`)).toBeVisible();
      const applying = page.waitForRequest(isApply);
      await sheet.locator('[data-confirm]').click();
      await applying;
      await sheet.locator('[data-dialog-cancel]').click();
      await expect(sheet).toHaveCount(0);
      release();
      await expect(dialog(page, 'copy').locator('[data-row-line]')).toContainText('Nothing was changed');
      await page.waitForTimeout(500);
      expect(previews).toBe(1);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(leaf(await cameraItem(B), 'main', 'max_age_us')).toBeUndefined();
      await policy('Copy: Cancel, then 409');
    } finally {
      await page.unroute('**/v0/retention-previews/*/apply');
      await page.unroute('**/v0/retention-previews');
      await restore(A);
      await restore(B);
    }
  });

  /** Holds every apply until `fail`, then drops it before it reaches the server (a lost connection); counts them. */
  async function loseApplies(page: Page) {
    let fail!: () => void;
    const held = new Promise<void>((done) => { fail = done; });
    const sent: string[] = [];
    await page.route('**/v0/retention-previews/*/apply', async (route) => {
      sent.push(route.request().headers()['idempotency-key'] ?? '');
      await held;
      await route.abort('failed');
    });
    return { fail: () => fail(), sent };
  }

  test('Cancel while a row’s apply is out sends nothing more, even when it fails, and the row says what is known', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/ERR_FAILED|Failed to load resource|net::/]);
    await inflate(page, [A]);
    const applies = await loseApplies(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(7 * DAY));
      const sheet = dialog(page, 'retention');
      await sheet.locator('[data-confirm]').click();
      await expect.poll(() => applies.sent.length).toBe(1);
      await sheet.locator('[data-dialog-cancel]').click();
      await expect(sheet).toHaveCount(0);
      applies.fail();
      await expect(row(page, 'keep-footage').locator('[data-row-line]')).toContainText('Couldn’t confirm');
      await page.waitForTimeout(1_000);
      expect(applies.sent).toHaveLength(1);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      await policy('row: Cancel, then the apply lost');
    } finally {
      await page.unroute('**/v0/retention-previews/*/apply');
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('Use Defaults cancelled while its apply is out sends nothing more and says what is known on the camera’s row', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/ERR_FAILED|Failed to load resource|net::/]);
    await setLeaf(C, 'max_age_us', 90 * DAY);
    await inflate(page, [C]);
    const applies = await loseApplies(page);
    try {
      await page.goto(`${fixture.origin}/settings/recording`);
      await page.locator(`[data-use-defaults="${C}"]`).click();
      await dialog(page, 'use-defaults').locator('[data-use-defaults-confirm]').click();
      const sheet = dialog(page, 'retention');
      await sheet.locator('[data-confirm]').click();
      await expect.poll(() => applies.sent.length).toBe(1);
      await sheet.locator('[data-dialog-cancel]').click();
      await expect(sheet).toHaveCount(0);
      await expect(dialog(page, 'use-defaults')).toHaveCount(0);
      applies.fail();
      await expect(row(page, `own-${C}`).locator('[data-row-line]')).toContainText('Couldn’t confirm the change. The server now has its own values.');
      await page.waitForTimeout(1_000);
      expect(applies.sent).toHaveLength(1);
      expect(leaf(await cameraItem(C), 'main', 'max_age_us')).toBe(90 * DAY);
      await policy('Use Defaults: Cancel, then the apply lost');
    } finally {
      await page.unroute('**/v0/retention-previews/*/apply');
      await page.unroute('**/v0/retention-previews');
      await restore(C);
    }
  });

  test('on the per-stream page one retention confirmation at a time, the second made on the version the first left', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    let open1!: () => void;
    const gate = new Promise<void>((done) => { open1 = done; });
    const bodies: { version: number }[] = [];
    page.on('request', (request) => { if (isPreview(request)) bodies.push(request.postDataJSON()); });
    const applies: number[] = [];
    page.on('response', (response) => { if (isApply(response.request())) applies.push(response.status()); });
    await inflate(page, [A], undefined, gate);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}/streams`);
      await choose(page, 'main-keep-footage', String(7 * DAY));
      await expect.poll(() => bodies.length).toBe(1);
      await choose(page, 'sub-keep-footage', String(3 * DAY));
      await page.waitForTimeout(300);
      open1();
      const sheet = dialog(page, 'retention');
      await expect(sheet).toHaveCount(1);
      await expect(sheet).toContainText('main stream footage for 7 days');
      await page.waitForTimeout(500);
      await expect(sheet).toHaveCount(1);
      await sheet.locator('[data-confirm]').click();
      await expect(sheet).toContainText('sub stream footage for 3 days');
      await expect(sheet).toHaveCount(1);
      const first = await cameraItem(A);
      expect(leaf(first, 'main', 'max_age_us')).toBe(7 * DAY);
      expect(bodies).toHaveLength(2);
      expect(bodies[1].version).toBe(first.version);
      await sheet.locator('[data-confirm]').click();
      await expect(sheet).toHaveCount(0);
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'max_age_us'), leaf(item, 'sub', 'max_age_us')]; }).toEqual([7 * DAY, 3 * DAY]);
      expect(applies).toEqual([200, 200]);
      await policy('one confirmation at a time');
    } finally {
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  test('an edit starts from what was shown when the pop-up opened or the field took focus', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const button = () => recording(page).locator('[data-popup="record"] [data-popup-button]');
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(button()).toHaveText('Main and sub all the time');

      // Record open; main changed on another device, and the page hears of it; then a choice: the row's conflict line.
      await button().click();
      await setLeaf(A, 'mode', 'incidents', 'continuous');
      await expect(button()).toHaveText('Sub all the time, main around events');
      await recording(page).locator('[data-popup="record"] [data-value="both-events"]').click();
      const conflict = page.locator('[data-row-line="slow"]');
      await expect(conflict).toContainText('Changed on another device a moment ago');
      let item = await cameraItem(A);
      expect([leaf(item, 'main', 'mode'), leaf(item, 'sub', 'mode')]).toEqual(['incidents', 'continuous']);

      // A pop-up closed without a choice ends its edit: the next opening starts from what it shows then.
      await button().click();
      await page.keyboard.press('Escape');
      await setLeaf(A, 'mode', 'continuous');
      await expect(button()).toHaveText('Main and sub all the time');
      await choose(page, 'record', 'both-events');
      await expect.poll(async () => { const now = await cameraItem(A); return [leaf(now, 'main', 'mode'), leaf(now, 'sub', 'mode')]; }).toEqual(['incidents', 'incidents']);

      // A number field: focused, then changed on another device, then typed into: the conflict line, nothing overwritten.
      const field = page.locator('[data-seconds="before-event"]');
      await field.focus();
      await setLeaf(A, 'pre_roll_us', 3_000_000);
      await expect(field).toHaveValue('3');
      await field.fill('9');
      await field.press('Enter');
      await expect(page.locator('[data-row-line="slow"]').filter({ hasText: 'so your change to 9 s wasn’t made' })).toBeVisible();
      item = await cameraItem(A);
      expect(leaf(item, 'main', 'pre_roll_us')).toBe(3_000_000);
      await policy('edits from what was shown');
    } finally {
      await restore(A);
    }
  });

  test('a conflict on a two-stream row names the stream that moved, under the linked row, with Change to…', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    try {
      await setLeaf(A, 'pre_roll_us', 5_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('5');

      // Only sub's Before an event set on another device while the page hears nothing: the 412's read finds it.
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 5_000_000, 8_000_000);
      await enterSeconds(page, 'before-event', '9');
      const line = page.locator('[data-linked-line="before-event"] [data-row-line="slow"]');
      await expect(line).toContainText('Changed on another device a moment ago, to 8 s on the sub stream, so your change to 9 s wasn’t made.');
      let item = await cameraItem(A);
      expect([leaf(item, 'main', 'pre_roll_us'), leaf(item, 'sub', 'pre_roll_us')]).toEqual([5_000_000, 8_000_000]);
      // The row now differs: main's 5 s beside main's source, a link to the streams, and the line under it, not in it.
      await expect(page.locator('[data-sub-differs="before-event"]')).toBeVisible();
      await expect(row(page, 'before-event').locator('[data-source]')).toHaveText('Own value');
      await expect(row(page, 'before-event').locator('[data-row-line]')).toHaveCount(0);

      // Change to 9 s makes both streams 9 s, from the page it is on.
      mirror.release();
      await line.locator('[data-row-line-action="change-to"]').click();
      await expect.poll(async () => { const now = await cameraItem(A); return [leaf(now, 'main', 'pre_roll_us'), leaf(now, 'sub', 'pre_roll_us')]; }).toEqual([9_000_000, 9_000_000]);
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('9');
      await policy('a conflict on one stream');
    } finally {
      mirror.release();
      await restore(A);
    }
  });

  test('Settings from shows the preset the latest read found, a 412’s read included', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const preset = await addPreset('Night watch', [{ key: 'post_roll_us', value: 12_000_000 }], [{ key: 'post_roll_us', value: 12_000_000 }]);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const from = recording(page).locator('[data-popup="settings-from"] [data-popup-button]');
      await expect(from).toHaveText('Defaults');
      await expect(page.locator('[data-seconds="before-event"]')).toBeEnabled();

      // The camera set to follow Night watch on another device while the page hears nothing; a change here is sent
      // again after its 412, on the item the read found, and Settings from shows that item's preset.
      mirror.hold();
      await putCamera(A, (value) => ({ ...value, template_id: preset }));
      await enterSeconds(page, 'before-event', '6');
      await expect.poll(async () => leaf(await cameraItem(A), 'main', 'pre_roll_us')).toBe(6_000_000);
      await expect(from).toHaveText('Night watch');
      await expect(page.locator('[data-seconds="after-event"]')).toHaveValue('12');
      mirror.release();
      await policy('Settings from after a 412');
    } finally {
      mirror.release();
      await restore(A);
      await deletePreset(preset);
    }
  });

  /** The ID of the footage location with this name, from Save to's list on the page (Escape closes it). */
  async function locationId(page: Page, popup: string, name: string) {
    await page.locator(`[data-popup="${popup}"] [data-popup-button]`).click();
    const id = await page.locator(`[data-popup="${popup}"] [role="option"]`).filter({ hasText: new RegExp(`^✓?\\s*${name}`) }).getAttribute('data-value');
    await page.keyboard.press('Escape');
    return id!;
  }

  test('Save to asks Change Location, then goes through the estimate, whose sheet follows only when something goes', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      // Camera 1 keeps 7 days; back on a drive where it once kept 90, its 7 days would apply to what it recorded there.
      await setLeaf(A, 'max_age_us', 7 * DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const recordings = await locationId(page, 'save-to', 'Recordings');
      const synthetic = await locationId(page, 'save-to', 'Synthetic footage');
      await inflate(page, [A]);
      await choose(page, 'save-to', recordings);
      await expect(dialog(page, 'ask-first')).toContainText('Record Camera 1 to Recordings?');
      await expect(dialog(page, 'ask-first')).toContainText('Footage already on Synthetic footage stays there');
      await dialog(page, 'ask-first').locator('[data-confirm]').click();
      const sheet = dialog(page, 'retention');
      await expect(sheet).toContainText('Record Camera 1’s footage to Recordings?');
      expect(sent).toEqual(['POST /v0/retention-previews']);
      await sheet.locator('[data-confirm]').click();
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'location_id'), leaf(item, 'sub', 'location_id')]; }).toEqual([recordings, recordings]);
      expect(sent.filter((each) => each.startsWith('PUT'))).toEqual([]);
      expect(sent.filter((each) => /apply$/.test(each))).toHaveLength(1);

      // Back again with the server's own estimate (nothing goes): Change Location, then the apply with no second sheet.
      await page.unroute('**/v0/retention-previews');
      sent.length = 0;
      await choose(page, 'save-to', synthetic);
      await dialog(page, 'ask-first').locator('[data-confirm]').click();
      await expect.poll(async () => leaf(await cameraItem(A), 'sub', 'location_id')).toBe(synthetic);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(sent.filter((each) => !/^POST \/v0\/retention-previews/.test(each))).toEqual([]);
      await policy('Save to through the estimate');
    } finally {
      await restore(A);
    }
  });

  test('a sub-only move names the sub stream and the drive it leaves', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const recordings = await locationId(page, 'save-to', 'Recordings');
      const synthetic = await locationId(page, 'save-to', 'Synthetic footage');
      // Main records to Recordings, sub to Synthetic footage; sub's page moves sub to Recordings.
      await setLeaf(A, 'location_id', recordings, synthetic);
      await page.goto(`${fixture.origin}/settings/cameras/${A}/streams`);
      await choose(page, 'sub-save-to', recordings);
      const ask = dialog(page, 'ask-first');
      await expect(ask).toContainText('Record Camera 1’s sub stream to Recordings?');
      await expect(ask).toContainText('Footage already on Synthetic footage stays there and plays as before.');
      await expect(ask).not.toContainText('Footage already on Recordings');
      await ask.locator('[data-dialog-cancel]').click();
      await expect(ask).toHaveCount(0);
      expect(sent).toEqual([]);
      await policy('a sub-only move');
    } finally {
      await restore(A);
    }
  });

  test('Use Defaults lists what it applies, and asks again with the new list when the camera is reassigned before it lands', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const sent = writes(page);
    const month = await addPreset('Thirty days', [{ key: 'max_age_us', value: 30 * DAY }], [{ key: 'max_age_us', value: 30 * DAY }]);
    const day = await addPreset('One day', [{ key: 'max_age_us', value: DAY }], [{ key: 'max_age_us', value: DAY }]);
    try {
      await putCamera(C, (value) => ({ ...value, template_id: month }));
      await setLeaf(C, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/recording`);
      await page.locator(`[data-use-defaults="${C}"]`).click();
      const sheet = dialog(page, 'use-defaults');
      const list = sheet.locator('[data-use-defaults-changes]');
      await expect(list).toContainText('Keep footage: 90 days → 30 days');

      // Reassigned elsewhere while the sheet is open: its list follows.
      await putCamera(C, (value) => ({ ...value, template_id: day }));
      await expect(list).toContainText('Keep footage: 90 days → 1 day');
      await putCamera(C, (value) => ({ ...value, template_id: month }));
      await expect(list).toContainText('Keep footage: 90 days → 30 days');

      // Reassigned while the page hears nothing: the estimate's 412 reads the camera again, and the sheet asks with
      // the list the estimate was made from, though nothing goes.
      mirror.hold();
      await putCamera(C, (value) => ({ ...value, template_id: day }));
      await sheet.locator('[data-use-defaults-confirm]').click();
      const retention = dialog(page, 'retention');
      await expect(retention.locator('[data-retention-again]')).toBeVisible();
      await expect(retention.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 1 day');
      await expect(retention.locator('[data-use-defaults-changes]')).not.toContainText('30 days');
      expect(sent.filter((each) => /apply$/.test(each))).toEqual([]);
      mirror.release();
      await retention.locator('[data-confirm]').click();
      await expect.poll(async () => { const item = await cameraItem(C); return [item.value.settings.main.length, item.value.settings.sub.length, item.value.template_id]; })
        .toEqual([0, 0, day]);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      await policy('Use Defaults asked again');
    } finally {
      mirror.release();
      await restore(C);
      await deletePreset(month);
      await deletePreset(day);
    }
  });

  test('the preset itself changed while Use Defaults’ estimate is held: estimated again, and asked with the list it applies', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const month = await addPreset('Thirty days', [{ key: 'max_age_us', value: 30 * DAY }], [{ key: 'max_age_us', value: 30 * DAY }]);
    let open1!: () => void;
    const gate = new Promise<void>((done) => { open1 = done; });
    await inflate(page, [C], undefined, gate);
    let previews = 0;
    page.on('request', (request) => { if (isPreview(request)) previews++; });
    try {
      await putCamera(C, (value) => ({ ...value, template_id: month }));
      await setLeaf(C, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/recording`);
      await page.locator(`[data-use-defaults="${C}"]`).click();
      const sheet = dialog(page, 'use-defaults');
      await expect(sheet.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 30 days');
      await sheet.locator('[data-use-defaults-confirm]').click();
      await expect.poll(() => previews).toBe(1);
      // The preset itself changes to one day while the estimate is held; the camera's version stays.
      const before = (await cameraItem(C)).version;
      const preset = await fixture.api<Item_for_Template>('GET', '/templates/' + month);
      await fixture.api('PUT', '/templates/' + month, { name: 'Thirty days', settings: { main: [{ key: 'max_age_us', value: DAY }], sub: [{ key: 'max_age_us', value: DAY }] } }, { 'If-Match': preset.etag ?? '' });
      await expect(sheet.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 1 day');
      open1();
      const retention = dialog(page, 'retention');
      await expect(retention.locator('[data-retention-again]')).toBeVisible();
      await expect(retention.locator('[data-use-defaults-changes]')).toContainText('Keep footage: 90 days → 1 day');
      await expect(retention.locator('[data-use-defaults-changes]')).not.toContainText('30 days');
      expect(previews).toBe(2);
      expect((await cameraItem(C)).version).toBe(before);
      await retention.locator('[data-confirm]').click();
      await expect.poll(async () => { const item = await cameraItem(C); return [item.value.settings.main.length, item.value.settings.sub.length, item.value.template_id]; })
        .toEqual([0, 0, month]);
      await policy('Use Defaults: the preset changed while estimated');
    } finally {
      open1();
      await page.unroute('**/v0/retention-previews');
      await restore(C);
      await deletePreset(month);
    }
  });

  test('both stream rows read one item: 5 s, then 6 s unseen, never overwritten by 7 s', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await setLeaf(A, 'pre_roll_us', 5_000_000);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}/streams`);
      const main = page.locator('[data-seconds="main-before-event"]');
      await expect(main).toHaveValue('5');
      // Main changes to 6 s elsewhere while the page hears nothing; then a Sub field saves: its 412 reads the camera.
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 6_000_000, 5_000_000);
      await enterSeconds(page, 'sub-after-event', '9');
      await expect.poll(async () => leaf(await cameraItem(A), 'sub', 'post_roll_us')).toBe(9_000_000);
      // Main shows the item Sub's save read: 6 s, before the mirror says so.
      await expect(main).toHaveValue('6');

      // An edit that began on 5 s, before the writer learned of 6 s, is the row's conflict line, never an overwrite.
      await setLeaf(A, 'pre_roll_us', 5_000_000);
      mirror.release();
      await expect(main).toHaveValue('5');
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 6_000_000, 5_000_000);
      let releasePut!: () => void;
      const held = new Promise<void>((done) => { releasePut = done; });
      await page.route(`**/v0/cameras/${A}`, async (route) => {
        if (route.request().method() === 'PUT') await held;
        await route.fallback();
      });
      const subPut = cameraPut(page, A);
      await enterSeconds(page, 'sub-after-event', '10');
      await subPut;
      await main.focus();
      releasePut();
      await expect.poll(async () => leaf(await cameraItem(A), 'sub', 'post_roll_us')).toBe(10_000_000);
      await main.fill('7');
      await main.press('Enter');
      await expect(row(page, 'main-before-event').locator('[data-row-line]')).toContainText('to 6 s');
      expect(leaf(await cameraItem(A), 'main', 'pre_roll_us')).toBe(6_000_000);
      await expect(main).toHaveValue('6');
      await policy('one item for both streams');
    } finally {
      mirror.release();
      await page.unroute(`**/v0/cameras/${A}`);
      await restore(A);
    }
  });

  test('a draft ends with its pop-up; Use default afterwards starts from what the row shows', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await setLeaf(A, 'max_age_us', 90 * DAY);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await page.locator('[data-popup="keep-footage"] [data-popup-button]').click();
      await expect(page.locator('[data-popup="keep-footage"] [data-popup-list]')).toBeVisible();
      // Sub changes to 60 days elsewhere: the row becomes a link to the per-stream page, and its pop-up goes.
      await setLeaf(A, 'max_age_us', 90 * DAY, 60 * DAY);
      await expect(page.locator('[data-sub-differs="keep-footage"]')).toBeVisible();
      await expect(page.locator('[data-popup="keep-footage"]')).toHaveCount(0);
      // Main changes to 60 days too: the pop-up is back, showing 60 days.
      await setLeaf(A, 'max_age_us', 60 * DAY);
      await expect(page.locator('[data-popup="keep-footage"] [data-popup-button]')).toContainText('60 days');
      // Use default, without opening the pop-up again: from what the row shows, no conflict.
      await page.locator('[data-use-default="keep-footage"]').click();
      await expect.poll(async () => leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      expect(leaf(await cameraItem(A), 'sub', 'max_age_us')).toBeUndefined();
      await expect(row(page, 'keep-footage').locator('[data-row-line]')).toHaveCount(0);
      await policy('a draft ends with its pop-up');
    } finally {
      await restore(A);
    }
  });

  test('one confirmation at a time: an estimate answered while Copy is open waits until Copy closes', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    let open1!: () => void;
    const gate = new Promise<void>((done) => { open1 = done; });
    await inflate(page, [A], undefined, gate);
    let previews = 0;
    page.on('request', (request) => { if (isPreview(request)) previews++; });
    const inert = (name: string) => dialog(page, name).evaluate((node) => node.closest('[inert]') !== null);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await choose(page, 'keep-footage', String(7 * DAY));
      await expect.poll(() => previews).toBe(1);
      await recording(page).locator('[data-copy-open]').click();
      const copy = dialog(page, 'copy');
      await expect(copy).toBeVisible();
      // The estimate answers with footage going while Copy is open: its confirmation waits.
      open1();
      await page.waitForTimeout(1_000);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(await inert('copy')).toBe(false);
      await copy.locator(`[data-copy-target="${B}"] input`).check();
      await expect(copy.locator(`[data-copy-target="${B}"] input`)).toBeChecked();
      // Copy closes: then the confirmation opens, alone and usable.
      await copy.locator('[data-sheet-buttons] .btn:not(.main)').click();
      await expect(copy).toHaveCount(0);
      const sheet = dialog(page, 'retention');
      await expect(sheet.locator(`[data-retention-camera="${A}"]`)).toContainText('about 192 hours');
      expect(await inert('retention')).toBe(false);
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(1);
      await sheet.locator('[data-dialog-cancel]').click();
      await expect(sheet).toHaveCount(0);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBeUndefined();
      await policy('one confirmation at a time');
    } finally {
      open1();
      await page.unroute('**/v0/retention-previews');
      await restore(A);
    }
  });

  type CopyBody = { source: { camera_id: string; version: number }; targets: { camera_id: string; version: number }[]; sections: string[] };
  /** The bodies of every POST /settings/copy and every copy estimate the page sends, from now on. */
  function copies(page: Page) {
    const sent: { path: string; body: CopyBody }[] = [];
    page.on('request', (request) => {
      if (request.method() !== 'POST') return;
      const path = new URL(request.url()).pathname;
      if (path === '/v0/settings/copy') sent.push({ path, body: request.postDataJSON() as CopyBody });
      if (path === '/v0/retention-previews') {
        const change = request.postDataJSON() as { kind: string; value: CopyBody };
        if (change.kind === 'copy') sent.push({ path, body: change.value });
      }
    });
    return sent;
  }

  test('Retention ticked while a Recording-only copy is out isn’t in its retry after a 412', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const sent = copies(page);
    let release = () => {};
    const gate = new Promise<void>((done) => { release = done; });
    let first = true;
    await page.route('**/v0/settings/copy', async (route) => {
      if (!first) return route.continue();
      first = false;
      await gate;
      await route.fulfill({ status: 412, json: { code: 'stale_version', message: 'The item changed.' } });
    });
    try {
      await setLeaf(A, 'max_age_us', DAY);
      await setLeaf(B, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'recording');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      await sheet.locator('[data-copy-confirm]').click();
      await expect.poll(() => sent.length).toBe(1);
      // Retention ticked while the copy is out, then its 412.
      await sheet.locator('[data-copy-section="retention"]').check();
      release();
      await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 1 camera.');
      expect(sent.map((each) => [each.path, each.body.sections])).toEqual([['/v0/settings/copy', ['recording']], ['/v0/settings/copy', ['recording']]]);
      expect(leaf(await cameraItem(B), 'main', 'max_age_us')).toBe(90 * DAY);
      await policy('a Recording-only copy retried');
    } finally {
      release();
      await page.unroute('**/v0/settings/copy');
      await restore(A);
      await restore(B);
    }
  });

  test('targets switched while a copy’s estimate is out: its sheet, apply and line are for the targets it was pressed with', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = copies(page);
    let release = () => {};
    const gate = new Promise<void>((done) => { release = done; });
    await inflate(page, [B], undefined, gate);
    try {
      await setLeaf(A, 'max_age_us', DAY);
      await setLeaf(B, 'max_age_us', 90 * DAY);
      await setLeaf(C, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'retention');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      await sheet.locator('[data-copy-confirm]').click();
      await expect.poll(() => sent.length).toBe(1);
      // Camera 3 instead of Camera 2 while the estimate is worked out.
      await sheet.locator(`[data-copy-target="${B}"] input`).uncheck();
      await sheet.locator(`[data-copy-target="${C}"] input`).check();
      release();
      const retention = dialog(page, 'retention');
      await expect(retention).toContainText('Copy Camera 1’s retention to Camera 2?');
      await expect(retention.locator(`[data-retention-camera="${B}"]`)).toContainText('about 192 hours');
      await retention.locator('[data-confirm]').click();
      await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 1 camera.');
      expect(sent.map((each) => each.body.targets.map((target) => target.camera_id))).toEqual([[B]]);
      expect([leaf(await cameraItem(B), 'main', 'max_age_us'), leaf(await cameraItem(C), 'main', 'max_age_us')]).toEqual([DAY, 90 * DAY]);
      await policy('targets switched while estimated');
    } finally {
      release();
      await page.unroute('**/v0/retention-previews');
      await restore(A);
      await restore(B);
      await restore(C);
    }
  });

  test('after a 412 Copy reads the source and targets again and sends once more with their versions; a copy that would now differ asks again', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const sent = copies(page);
    const copyOnce = async () => {
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'recording');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      return sheet;
    };
    try {
      await setLeaf(A, 'pre_roll_us', 7_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('7');

      // The source renamed while the page hears nothing: the 412's read gives its new version, sent once more.
      let sheet = await copyOnce();
      mirror.hold();
      await putCamera(A, (value) => ({ ...value, name: 'Porch' }));
      const renamed = (await cameraItem(A)).version;
      await sheet.locator('[data-copy-confirm]').click();
      await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 1 camera.');
      expect(sent.map((each) => each.body.source.version)).toEqual([expect.any(Number), renamed]);
      expect(sent[0].body.source.version).toBeLessThan(renamed);
      expect(leaf(await cameraItem(B), 'main', 'pre_roll_us')).toBe(7_000_000);
      mirror.release();

      // Before an event changed on the source while the page hears nothing: the copy would now copy 3 s, so nothing is
      // sent again and the sheet says so; Copy again copies 3 s.
      sent.length = 0;
      await expect(page.locator('[data-seconds="before-event"]')).toBeEnabled();
      sheet = await copyOnce();
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 3_000_000);
      await sheet.locator('[data-copy-confirm]').click();
      await expect(sheet.locator('[data-row-line="slow"]')).toContainText('Changed on another device a moment ago, so nothing was copied.');
      expect(sent).toHaveLength(1);
      expect(leaf(await cameraItem(B), 'main', 'pre_roll_us')).toBe(7_000_000);
      mirror.release();
      await sheet.locator('[data-copy-confirm]').click();
      await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 1 camera.');
      expect(leaf(await cameraItem(B), 'main', 'pre_roll_us')).toBe(3_000_000);
      await policy('a copy retried with fresh versions');
    } finally {
      mirror.release();
      await restore(A);
      await restore(B);
    }
  });

  test('after a 412 Copy adopts the items it read: the stop warning and the next request use the same data', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const sent = copies(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'recording');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      await expect(sheet.locator(`[data-copy-stops="${B}"]`)).toHaveCount(0);
      // Both source streams turned off elsewhere while the page hears nothing: the first Copy's 412 says nothing was copied.
      mirror.hold();
      await setLeaf(A, 'mode', 'off');
      await sheet.locator('[data-copy-confirm]').click();
      await expect(sheet.locator('[data-row-line="slow"]')).toContainText('so nothing was copied');
      expect(sent).toHaveLength(1);
      // With the mirror still held, the sheet shows what the read found: Camera 2 would stop recording both streams.
      await expect(sheet.locator(`[data-copy-stops="${B}"]`)).toContainText('stops recording its main and sub streams');
      await sheet.locator('[data-copy-confirm]').click();
      await expect(recording(page).locator('[data-copy-done]')).toHaveText('Copied to 1 camera.');
      expect(sent).toHaveLength(2);
      expect(sent[1].body.source.version).toBe((await cameraItem(A)).version);
      const item = await cameraItem(B);
      expect([leaf(item, 'main', 'mode'), leaf(item, 'sub', 'mode')]).toEqual(['off', 'off']);
      await policy('Copy adopts what it read');
    } finally {
      mirror.release();
      await restore(A);
      await restore(B);
    }
  });

  test('Try Again after a 429 retries the attempt pressed, not the checkboxes as they are now', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/429/]);
    const sent = copies(page);
    let release = () => {};
    const gate = new Promise<void>((done) => { release = done; });
    let first = true;
    await inflate(page, [B]);
    await page.route('**/v0/retention-previews', async (route) => {
      if (!first) return route.fallback();
      first = false;
      await gate;
      await route.fulfill({ status: 429, json: { code: 'rate_limited', message: 'Busy.' } });
    });
    try {
      await setLeaf(A, 'max_age_us', DAY);
      await setLeaf(B, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'retention');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      await sheet.locator('[data-copy-confirm]').click();
      await expect.poll(() => sent.length).toBe(1);
      // Recording only, to Camera 3, while the estimate is out; then the server is busy.
      await sheet.locator('[data-copy-section="retention"]').uncheck();
      await sheet.locator('[data-copy-section="recording"]').check();
      await sheet.locator(`[data-copy-target="${B}"] input`).uncheck();
      await sheet.locator(`[data-copy-target="${C}"] input`).check();
      release();
      await expect(sheet.locator('[data-row-line="bad"]')).toContainText('The server is busy');
      await sheet.locator('[data-row-line-action="try-again"]').click();
      const retention = dialog(page, 'retention');
      await expect(retention).toContainText('Copy Camera 1’s retention to Camera 2?');
      expect(sent.map((each) => [each.path, each.body.sections, each.body.targets.map((target) => target.camera_id)])).toEqual([
        ['/v0/retention-previews', ['retention'], [B]], ['/v0/retention-previews', ['retention'], [B]],
      ]);
      await retention.locator('[data-dialog-cancel]').click();
      await policy('Try Again keeps its attempt');
    } finally {
      release();
      await page.unroute('**/v0/retention-previews');
      await restore(A);
      await restore(B);
    }
  });

  test('a late answer to a cancelled attempt never closes a newer attempt’s confirmation', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/409/]);
    await inflate(page, [B, C]);
    const release = await holdApplies(page);
    try {
      await setLeaf(A, 'max_age_us', DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).locator('[data-copy-open]').click();
      const sheet = dialog(page, 'copy');
      for (const each of ['recording', 'retention', 'video'] as const) await sheet.locator(`[data-copy-section="${each}"]`).setChecked(each === 'retention');
      await sheet.locator(`[data-copy-target="${B}"] input`).check();
      await sheet.locator('[data-copy-confirm]').click();
      const retention = dialog(page, 'retention');
      await expect(retention.locator(`[data-retention-camera="${B}"]`)).toBeVisible();
      const applying = page.waitForRequest(isApply);
      await retention.locator('[data-confirm]').click();
      await applying;
      // Cancel while Camera 2's apply is held; then Camera 3's confirmation.
      await retention.locator('[data-dialog-cancel]').click();
      await sheet.locator(`[data-copy-target="${B}"] input`).uncheck();
      await sheet.locator(`[data-copy-target="${C}"] input`).check();
      await sheet.locator('[data-copy-confirm]').click();
      await expect(retention.locator(`[data-retention-camera="${C}"]`)).toBeVisible();
      // Camera 2's stale answer arrives: Camera 3's confirmation stays.
      release();
      await page.waitForTimeout(1_000);
      await expect(retention.locator(`[data-retention-camera="${C}"]`)).toBeVisible();
      await expect(retention.locator('[data-confirm]')).toBeEnabled();
      await retention.locator('[data-dialog-cancel]').click();
      await expect(sheet.locator('[data-row-line="slow"]').first()).toContainText('Nothing was changed');
      expect([leaf(await cameraItem(B), 'main', 'max_age_us'), leaf(await cameraItem(C), 'main', 'max_age_us')]).toEqual([undefined, undefined]);
      await policy('a late answer keeps to its attempt');
    } finally {
      await page.unroute('**/v0/retention-previews/*/apply');
      await page.unroute('**/v0/retention-previews');
      await restore(A);
      await restore(B);
      await restore(C);
    }
  });

  test('shortening Keep footage on a preset’s page asks with the estimate for the cameras that follow it', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    const preset = await addPreset('Month', [{ key: 'max_age_us', value: 30 * DAY }], [{ key: 'max_age_us', value: 30 * DAY }]);
    try {
      await putCamera(B, (value) => ({ ...value, template_id: preset }));
      await inflate(page, [B]);
      await page.goto(`${fixture.origin}/settings/recording/presets/${preset}`);
      await choose(page, 'keep-footage', String(7 * DAY));
      const sheet = dialog(page, 'retention');
      await expect(sheet).toContainText('Keep footage for 7 days on cameras that follow Month?');
      await expect(sheet.locator(`[data-retention-camera="${B}"]`)).toContainText('about 192 hours');
      expect(sent).toEqual(['POST /v0/retention-previews']);
      await sheet.locator('[data-confirm]').click();
      await expect.poll(async () => {
        const item = (await fixture.api<Item_for_Template>('GET', '/templates/' + preset)).value;
        return (item.value.settings.main as Leaf[]).find((each) => each.key === 'max_age_us')?.value;
      }).toBe(7 * DAY);
      expect(sent.filter((each) => each.startsWith('PUT'))).toEqual([]);
      await policy('a preset’s Keep footage');
    } finally {
      await restore(B);
      await deletePreset(preset);
    }
  });

  test('shortening Keep footage on the per-stream page asks with the estimate and changes that stream alone', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      await setLeaf(A, 'max_age_us', 90 * DAY);
      await inflate(page, [A]);
      await page.goto(`${fixture.origin}/settings/cameras/${A}/streams`);
      await choose(page, 'main-keep-footage', String(7 * DAY));
      const sheet = dialog(page, 'retention');
      await expect(sheet).toContainText('Keep Camera 1’s main stream footage for 7 days?');
      await expect(sheet.locator(`[data-retention-camera="${A}"]`)).toContainText('about 192 hours');
      await sheet.locator('[data-confirm]').click();
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'max_age_us'), leaf(item, 'sub', 'max_age_us')]; }).toEqual([7 * DAY, 90 * DAY]);
      expect(sent.filter((each) => each.startsWith('PUT'))).toEqual([]);
      await policy('a stream’s Keep footage');
    } finally {
      await restore(A);
    }
  });

  test('a Recording page reads the server’s status from Settings’ one shared poll, which stops once Settings is left', async ({ context, page }) => {
    // Storage's sidebar dot and the Recording pages share one `/status` feed (storage-data.ts): a Recording page adds
    // no poll of its own, so opening one reads once, not twice, and leaving Settings stops the reads.
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    let reads = 0;
    page.on('request', (request) => { if (request.method() === 'GET' && new URL(request.url()).pathname === '/v0/status') reads++; });
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/recording`);
    await expect.poll(() => reads).toBe(1);
    await page.waitForTimeout(500);
    expect(reads).toBe(1);
    await page.clock.runFor(5_500);
    await expect.poll(() => reads).toBe(2);
    await page.waitForTimeout(500);
    expect(reads).toBe(2);
    await page.locator('a.tab[href="/"]').click();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await page.clock.runFor(95_000);
    await page.waitForTimeout(300);
    expect(reads).toBe(2);
    await policy('the status poll');
  });

  test('signed out, the recording sheets close, a held estimate starts nothing, and the status poll stops', async ({ browser }) => {
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    try {
      const page = await context.newPage();
      await useLoopbackApp(context, fixture.origin);
      await redemption();
      await context.addCookies([await fixture.sessionCookie()]);
      await page.setViewportSize({ width: 1440, height: 900 });
      const policy = await watch(page, [/401/]);
      const sent = writes(page);
      let statusReads = 0;
      page.on('request', (request) => { if (request.method() === 'GET' && new URL(request.url()).pathname === '/v0/status') statusReads++; });
      let release = () => {};
      const gate = new Promise<void>((done) => { release = done; });
      await inflate(page, [A], undefined, gate);
      await setLeaf(A, 'max_age_us', 90 * DAY);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect.poll(() => statusReads).toBeGreaterThan(0);

      // Keep footage's estimate held, then the Copy sheet open over the page.
      await choose(page, 'keep-footage', String(7 * DAY));
      await expect.poll(() => sent).toEqual(['POST /v0/retention-previews']);
      await recording(page).locator('[data-copy-open]').click();
      await expect(dialog(page, 'copy')).toBeVisible();

      // This browser signed out elsewhere.
      const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
      await fixture.api('DELETE', '/devices/' + principal);
      await expect(page.getByRole('dialog', { name: 'You’ve been signed out' })).toBeVisible({ timeout: 10_000 });
      await expect(dialog(page, 'copy')).toHaveCount(0);
      const reads = statusReads;
      release();
      await page.waitForTimeout(1_000);
      await expect(dialog(page, 'retention')).toHaveCount(0);
      expect(sent).toEqual(['POST /v0/retention-previews']);
      expect(leaf(await cameraItem(A), 'main', 'max_age_us')).toBe(90 * DAY);
      await page.clock.install();
      await page.clock.runFor(95_000);
      await page.waitForTimeout(300);
      expect(statusReads).toBe(reads);
      await policy('signed out');
    } finally {
      await context.close();
      await restore(A);
    }
  });

  test('the pop-up’s keyboard: open, move, choose, Esc and Tab, with the focus back on its button', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = writes(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const popup = recording(page).locator('[data-popup="record"]');
      const button = popup.locator('[data-popup-button]');
      const list = popup.locator('[data-popup-list]');
      const focused = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.dataset.value ?? (document.activeElement?.hasAttribute('data-popup-button') ? 'button' : document.activeElement?.tagName ?? null));
      await expect(button).toBeEnabled();

      // ↓ opens it on the current choice; End, Home, ↑ at the top, ↓ move; Esc closes it, the focus on its button.
      await button.focus();
      await page.keyboard.press('ArrowDown');
      await expect(list).toBeVisible();
      await expect(button).toHaveAttribute('aria-expanded', 'true');
      expect(await focused()).toBe(await list.locator('[aria-selected="true"]').getAttribute('data-value'));
      await page.keyboard.press('End');
      const last = await list.locator('[role="option"]').last().getAttribute('data-value');
      expect(await focused()).toBe(last);
      await page.keyboard.press('Home');
      const first = await list.locator('[role="option"]').first().getAttribute('data-value');
      expect(await focused()).toBe(first);
      await page.keyboard.press('ArrowUp');
      expect(await focused()).toBe(first);
      await page.keyboard.press('ArrowDown');
      const second = await list.locator('[role="option"]').nth(1).getAttribute('data-value');
      expect(await focused()).toBe(second);
      await page.keyboard.press('Escape');
      await expect(list).toHaveCount(0);
      await expect(button).toBeFocused();
      await expect(button).toHaveAttribute('aria-expanded', 'false');

      // Enter opens it; Space on the current choice closes it without a change, the focus on its button.
      await page.keyboard.press('Enter');
      await expect(list).toBeVisible();
      await page.keyboard.press(' ');
      await expect(list).toHaveCount(0);
      await expect(button).toBeFocused();
      expect(sent).toEqual([]);

      // Tab closes it, and the focus goes on from its button, never lost.
      await page.keyboard.press('Space');
      await expect(list).toBeVisible();
      await page.keyboard.press('Tab');
      await expect(list).toHaveCount(0);
      expect(await page.evaluate(() => document.activeElement !== document.body && document.activeElement !== null)).toBe(true);
      await expect(page.locator('[data-popup-list]')).toHaveCount(0);

      // Space opens it; ↓ and Enter choose: one PUT, the focus back on its button.
      await button.focus();
      await page.keyboard.press('Space');
      await expect(list).toBeVisible();
      await list.locator('[data-value="both-events"]').focus();
      await page.keyboard.press('Enter');
      await expect(list).toHaveCount(0);
      await expect(button).toBeFocused();
      await expect.poll(async () => { const item = await cameraItem(A); return [leaf(item, 'main', 'mode'), leaf(item, 'sub', 'mode')]; }).toEqual(['incidents', 'incidents']);
      expect(sent).toEqual([`PUT /v0/cameras/${A}`]);
      await policy('the pop-up’s keyboard');
    } finally {
      await restore(A);
    }
  });

  test('the Recording page: the defaults without sources, Save to’s locations, and a link to each stream', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/recording`);
    const defaults = page.locator('[data-settings-group="defaults"]');
    // Opened straight from its address, before the mirror has the defaults: the rows enable once it has them.
    await expect(defaults.locator('[data-popup="record"] [data-popup-button]')).toBeEnabled();
    await expect(defaults.locator('[data-seconds="before-event"]')).toBeEnabled();
    await expect(defaults.locator('[data-source]')).toHaveCount(0);
    await expect(defaults.locator('[data-settings-row="streams"]')).toHaveAttribute('href', '/settings/recording/streams');
    await defaults.locator('[data-settings-row="streams"]').click();
    await expect(page.locator('[data-streams-page]')).toBeVisible();
    await expect(page.locator('[data-settings-row="main-record"]')).toBeVisible();
    await expect(page.locator('[data-settings-row="sub-record"]')).toBeVisible();
    await policy('the Recording page');
  });

  test('screenshots, with a grey still for every camera picture and no video', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_RECORDING_SHOTS || browserName !== 'chromium', 'Only with SW_RECORDING_SHOTS=1, in Chrome.');
    test.setTimeout(150_000);
    const still = greyStill();
    await useLoopbackApp(context, fixture.origin);
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(still)));
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const mirror = await holdableMirror(page);
    // The fixture's footage is seconds old, so its status has no 24 hours to go by:
    // the drive line's figures are set here.
    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const status = await response.json() as Status;
      for (const space of status.storage) Object.assign(space, { estimated_days: 72, written_24h_bytes: 104 * GB });
      await route.fulfill({ response, json: status });
    });
    await inflate(page, [A]);
    const presets = [
      await addPreset('Around events', [{ key: 'mode', value: 'incidents' }], [{ key: 'mode', value: 'continuous' }]),
      await addPreset('Short keep', [{ key: 'max_age_us', value: 7 * DAY }], [{ key: 'max_age_us', value: 7 * DAY }]),
    ];
    await putCamera(B, (value) => ({ ...value, template_id: presets[0] }));
    await setLeaf(C, 'max_age_us', 30 * DAY);
    const shots = join(root, 'web/test-results/shots/ui-sw3');
    await mkdir(shots, { recursive: true });
    try {
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/recording`);
      await expect(page.locator('[data-settings-group="defaults"]')).toContainText('holds about 72 days');
      await page.locator('[data-settings-group="defaults"] [data-popup="record"] [data-popup-button]').click();
      await expect(page.locator('[data-popup-list]')).toBeVisible();
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'recording-record-popup.png'), await page.screenshot());
      await page.keyboard.press('Escape');

      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await recording(page).scrollIntoViewIfNeeded();
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'camera-recording-group.png'), await page.screenshot());

      await choose(page, 'keep-footage', String(7 * DAY));
      await expect(dialog(page, 'retention').locator(`[data-retention-camera="${A}"]`)).toBeVisible();
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'retention-sheet.png'), await page.screenshot());
      await dialog(page, 'retention').locator('[data-dialog-cancel]').click();

      // A sub-only move on Camera 1's per-stream page: Change Location names the sub stream and the drive it leaves.
      const recordings = await locationId(page, 'save-to', 'Recordings');
      const synthetic = await locationId(page, 'save-to', 'Synthetic footage');
      await setLeaf(A, 'location_id', recordings, synthetic);
      await page.goto(`${fixture.origin}/settings/cameras/${A}/streams`);
      await choose(page, 'sub-save-to', recordings);
      await expect(dialog(page, 'ask-first')).toContainText('Record Camera 1’s sub stream to Recordings?');
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'change-location-sub.png'), await page.screenshot());
      await dialog(page, 'ask-first').locator('[data-dialog-cancel]').click();
      await restore(A);

      // Sub's Before an event changed on another device while the page heard nothing: the conflict line goes under the
      // row that now says "Main stream; sub differs", naming the sub stream, with Change to….
      await setLeaf(A, 'pre_roll_us', 5_000_000);
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-seconds="before-event"]')).toHaveValue('5');
      mirror.hold();
      await setLeaf(A, 'pre_roll_us', 5_000_000, 8_000_000);
      await enterSeconds(page, 'before-event', '9');
      await expect(page.locator('[data-linked-line="before-event"]')).toContainText('to 8 s on the sub stream');
      await row(page, 'settings-from').scrollIntoViewIfNeeded();
      await page.mouse.move(0, 0);
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'conflict-sub-stream.png'), await page.screenshot());
      mirror.release();
      await restore(A);

      // Use Defaults cancelled while its apply was out, which then failed: the camera's row says what is known.
      await page.unroute('**/v0/retention-previews');
      await setLeaf(C, 'max_age_us', 90 * DAY);
      await inflate(page, [C]);
      const applies = await loseApplies(page);
      await page.goto(`${fixture.origin}/settings/recording`);
      await page.locator(`[data-use-defaults="${C}"]`).click();
      await dialog(page, 'use-defaults').locator('[data-use-defaults-confirm]').click();
      await dialog(page, 'retention').locator('[data-confirm]').click();
      await expect.poll(() => applies.sent.length).toBe(1);
      await dialog(page, 'retention').locator('[data-dialog-cancel]').click();
      applies.fail();
      await expect(row(page, `own-${C}`).locator('[data-row-line]')).toContainText('Couldn’t confirm the change.');
      await row(page, `own-${C}`).scrollIntoViewIfNeeded();
      await page.mouse.move(0, 0);
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'use-defaults-reported.png'), await page.screenshot());
      await page.unroute('**/v0/retention-previews/*/apply');

      await page.setViewportSize({ width: 390, height: 844 });
      await page.goto(`${fixture.origin}/settings/recording`);
      await expect(page.locator('[data-settings-group="defaults"]')).toBeVisible();
      await page.waitForTimeout(400);
      await writeFile(join(shots, 'recording-phone.png'), await page.screenshot());
    } finally {
      mirror.release();
      await page.unroute('**/v0/retention-previews');
      await restore(A);
      await restore(B);
      await restore(C);
      for (const id of presets) await deletePreset(id);
    }
  });
});
