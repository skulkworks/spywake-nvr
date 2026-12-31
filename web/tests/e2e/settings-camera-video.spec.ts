import { access, mkdir, rm, writeFile } from 'node:fs/promises';
import type { ChildProcess } from 'node:child_process';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request, type Route } from '@playwright/test';
import type { Info, Item_for_Camera, Item_for_VideoPlan, PutCamera } from '../../src/lib/sw/api';
import { RecorderFixture, root, until, useLoopbackApp } from './fixture';
import { addFakeCamera } from './fake-camera';
import { CAMERA_PICTURE, expectSampleStills, routeSampleStills, standInPicture } from './sample-stills';

// Settings → a camera's Camera video group, in Chrome and WebKit,
// against the fixture server built with its test hooks. Camera 1 is the fixture's simulated stream (camsim), with no
// management address. The cameras whose video is changed are the loopback fake camera (`tools/fakecam/camera.py`, as
// the server's own plan tests use it), one process per behaviour: one that takes every change (Applied), one that
// acknowledges a change and ignores it (the server puts it back: Undone), one that refuses writes (Not sent), and one
// that drops the answer to its first write (Not known). Answers the server can't be made to give on purpose here (an
// expired plan, a plan used by another request, a refused own-value save) are given by routing that request, and
// timing is shown with held requests, never with real waits for load. Every context goes through useLoopbackApp, so
// nothing outside 127.0.0.1 is contacted, and every camera picture is answered with a generated grey still; the media
// socket is refused, so no camera video is ever shown. The screenshots (only with SW_CAMERA_VIDEO_SHOTS=1, in
// Chrome) are taken in a group of their own, against a fixture server with analysis, so the camera page asks for its
// still: its picture times are routed to one synthetic time, and the still is an illustrated sample scene
// (sample-stills.ts), the 4:3 yard for the fake cameras, whose main streams are 640 × 480.
//
// The fixture server saves verified values as the camera's own itself (`video.save_own`), so the page sends no
// own-value write after Applied and shows what the server's save did. The server's own test points make each of its
// answers on purpose: its hold before a save (`SW_TEST_PLAN_SAVE_HOLD`), during which another device edits the camera
// (a leaf of the save: `changed_since`; an address: `address_changed`), and its writer hold (`SW_TEST_WRITER_HOLD`), which
// keeps the save from the writer past its wait (`not_saved`). Screenshots of the own-value lines are taken only with
// SW_OWN_VALUES_SHOTS=1, in Chrome.
/** A plain grey PNG (16:9), for every camera picture. */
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

/** Content-policy violations, `<style>` elements, page errors and console errors (none expected unless `allowed`). */
async function watch(page: Page, allowed: readonly RegExp[] = []) {
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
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
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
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

const isApply = (request: Request) => request.method() === 'POST' && /\/v0\/video-plans\/[^/]+\/apply$/.test(new URL(request.url()).pathname);
const isPreview = (request: Request) => request.method() === 'POST' && new URL(request.url()).pathname === '/v0/video-plans';
const isCameraPut = (id: string) => (request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/cameras/${id}`;
/** A review's save of a plan's values (POST /video-plans/{id}/save-own). */
const isReviewedSave = (request: Request) => request.method() === 'POST' && /\/v0\/video-plans\/[^/]+\/save-own$/.test(new URL(request.url()).pathname);

/** The server's test points for its own save, as files this test makes and removes. */
type Holds = { readonly save: string; readonly writer: string; readonly invalid: string };

/** New, unused hold paths, and the server environment that names them. */
function newHolds(): { holds: Holds; env: Record<string, string> } {
  const base = join(tmpdir(), `sw-ss10-${randomUUID()}`);
  const holds = { save: `${base}-save`, writer: `${base}-writer`, invalid: `${base}-invalid` };
  return { holds, env: { SW_TEST_PLAN_SAVE_HOLD: holds.save, SW_TEST_WRITER_HOLD: holds.writer, SW_TEST_PLAN_SAVE_INVALID: holds.invalid } };
}

const exists = (path: string) => access(path).then(() => true, () => undefined);

/** Replaces camera `id` at its current version with `edit` applied, as another device would. */
async function editCamera(fixture: RecorderFixture, id: string, edit: (value: PutCamera) => PutCamera) {
  const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
  const { enabled: _enabled, ...value } = current.value.value as PutCamera & { enabled?: boolean };
  await fixture.api('PUT', '/cameras/' + id, edit(value as PutCamera), { 'If-Match': current.etag ?? '' });
}

/**
 * Change… on Main, `fill`, Preview and Apply to Camera, with the server held once the camera has verified, before its
 * save: returns once the server waits there. `letGo` lets the save go.
 */
async function appliedAndHeld(page: Page, holds: Holds, fill: (page: Page) => Promise<void>) {
  await writeFile(holds.save, '');
  const plan = await previewOn(page, fill);
  await sheet(page).locator('[data-video-apply]').click();
  await until(() => exists(`${holds.save}.held`), 90_000, 'The apply never reached its save.');
  return plan;
}
const letGo = (holds: Holds) => rm(holds.save, { force: true });

const group = (page: Page) => page.locator('[data-settings-group="camera-video"]');
const stream = (page: Page, which: 'main' | 'sub' = 'main') => page.locator(`[data-video-stream="${which}"]`);
const sheet = (page: Page) => page.locator('[data-settings-dialog="video-plan"]');

/** Change… on the main stream, `fill` the sheet, Preview, and wait for the plan. */
async function previewOn(page: Page, fill: (page: Page) => Promise<void>) {
  await page.locator('[data-video-change="main"]').click();
  await expect(sheet(page)).toBeVisible();
  await fill(page);
  const answer = page.waitForResponse((response) => isPreview(response.request()));
  await page.locator('[data-video-preview]').click();
  const plan = (await (await answer).json()) as Item_for_VideoPlan;
  await expect(sheet(page).locator('[data-video-plan-review]')).toBeVisible({ timeout: 40_000 });
  return plan;
}

const bitrate = (mbps: string) => async (page: Page) => { await page.locator('[data-video-input="bitrate"]').fill(mbps); };

/** Opens a camera's page on `origin` and waits for its main stream to be measured. */
async function openCameraPage(page: Page, origin: string, id: string) {
  await page.goto(`${origin}/settings/cameras/${id}`);
  await expect(group(page)).toBeVisible();
  await expect(stream(page).locator('[data-video-seen-values]')).toBeVisible({ timeout: 30_000 });
}

test.describe('settings camera video', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** Camera 1: the simulated stream, with no management address. */
  let plain: string;
  const cameras: Record<'applies' | 'ignores' | 'refuses' | 'drops' | 'yard', string> = { applies: '', ignores: '', refuses: '', drops: '', yard: '' };
  const fakes: ChildProcess[] = [];
  const { holds, env } = newHolds();

  const addFake = (name: string, fault?: string) => addFakeCamera(fixture, fakes, name, fault);

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // The verifying stream sample is short in tests, as in the server's own plan tests.
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { serverEnv: { SW_TEST_PLAN_WINDOW_MS: '1500', ...env } });
    admin = await fixture.sessionCookie();
    plain = fixture.cameras[0].id;
    cameras.applies = await addFake('Porch');
    // The own-save lines, on a camera of their own.
    cameras.yard = await addFake('Yard');
    cameras.ignores = await addFake('Barn', 'ignore');
    cameras.refuses = await addFake('Gate', 'refuse-write');
    cameras.drops = await addFake('Shed', 'drop-write');
  });

  test.afterAll(async () => {
    for (const fake of fakes) fake.kill('SIGTERM');
    await fixture?.close();
    await rm(holds.save, { force: true });
    await rm(holds.writer, { force: true });
    await rm(holds.invalid, { force: true });
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    // Every camera picture is a grey still, and no camera video is ever played.
    const still = greyStill();
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(still)));
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    await page.setViewportSize(size);
  }

  /** Opens a camera's page and waits for its main stream to be measured. */
  const cameraPage = (page: Page, id: string) => openCameraPage(page, fixture.origin, id);


  test('a camera without management: what the stream shows, everything else not known, and no Change…', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, plain);
    const main = stream(page);
    await expect(main.locator('[data-video-seen]')).toContainText(/^Seen in the stream: H\.264 · \d+×\d+ · [\d.]+ fps/);
    // The measured bitrate is a measure, never the camera's limit: the limit and the rest stay not known.
    await expect(main.locator('[data-video-unknown]')).toHaveText('Bitrate limit, bitrate control and the rest: not known.');
    await expect(main.locator('[data-video-read]')).toHaveCount(0);
    await expect(main.locator('[data-video-no-management]')).toBeVisible();
    await expect(page.locator('[data-video-change="main"]')).toBeDisabled();
    await expect(page.locator('[data-video-change="sub"]')).toBeDisabled();
    await expect(group(page)).toContainText('Change… asks the camera for its current values');
    // The server saves applied values itself, so leaving the page during an apply loses nothing to warn about.
    await expect(group(page)).not.toContainText('If you leave this page');
    await policy('camera without management');
  });

  test('Settings search finds Camera video and opens where it is', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await page.locator('[data-settings-search] input, input[type="search"]').first().fill('codec');
    const hit = page.locator('[data-search-hit]').first();
    await expect(hit).toContainText('Camera video');
    await hit.click();
    await expect(page.locator('[data-settings-row="camera-video"]')).toBeFocused();
    await expect(page.locator('[data-settings-row="camera-video"]')).toContainText('on each camera’s own page');
  });

  test('a plan with no estimate says nothing about space; the camera’s read-back is shown, the rest not known', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    // This device's clock is 100 minutes fast: when the camera was read is said by the server's clock (CLOCK).
    await page.addInitScript(() => {
      const Real = Date;
      const ahead = 6_000_000;
      // @ts-expect-error a clock running ahead
      window.Date = class extends Real {
        constructor(...args: unknown[]) { super(...(args.length ? args : [Real.now() + ahead]) as []); }
        static override now() { return Real.now() + ahead; }
      };
    });
    const policy = await watch(page);
    await cameraPage(page, cameras.applies);
    await expect(stream(page).locator('[data-video-unknown]')).toContainText('not known until Change… asks the camera');
    const sent: Request[] = [];
    page.on('request', (request) => { if (isApply(request)) sent.push(request); });

    // The fake camera's encoder is VBR, and only a CBR cap gives an estimate: a frame rate change has none.
    await previewOn(page, async (p) => { await p.locator('[data-video-input="fps"]').fill('8'); });
    const review = sheet(page).locator('[data-video-plan-review="ready"]');
    await expect(review.locator('[data-video-plan-row="fps"] [data-video-plan-now]')).toHaveText('10 fps');
    await expect(review.locator('[data-video-plan-row="fps"] [data-video-plan-wanted]')).toContainText('8 fps');
    await expect(review.locator('[data-video-plan-estimate]')).toHaveCount(0);
    await expect(review).not.toContainText(/GB|a day/);
    // Back changes nothing on the camera.
    await sheet(page).locator('[data-video-back]').click();
    await expect(sheet(page).locator('[data-video-plan-edit]')).toBeVisible();
    // The fake camera's 1,024,000 bps cap with 1 Mbit/s typed is a change, never "already set",
    // and the two values read differently.
    await bitrate('1')(page);
    const answer = page.waitForResponse((response) => isPreview(response.request()));
    await page.locator('[data-video-preview]').click();
    await answer;
    const capRow = sheet(page).locator('[data-video-plan-review="ready"] [data-video-plan-row="bitrate_bps"]');
    await expect(capRow.locator('[data-video-plan-now]')).toHaveText('1,024,000 bit/s', { timeout: 40_000 });
    await expect(capRow.locator('[data-video-plan-wanted]')).toHaveText('1,000,000 bit/s');
    await expect(capRow).not.toContainText('already set');
    // Cancel closes, and nothing was ever applied.
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    expect(sent).toEqual([]);
    // What the preview read is now shown as the camera's own value, with when it was read.
    await expect(stream(page).locator('[data-video-read]')).toContainText(/^Read from the camera at \d\d:\d\d: frame rate 10 fps, bitrate limit 1 Mbit\/s\.$/);
    const { now_us: nowUs, timezone } = (await fixture.api<Info>('GET', '/info')).value;
    const minutes = (text: string) => { const [, hour, minute] = /(\d\d):(\d\d)/.exec(text)!; return Number(hour) * 60 + Number(minute); };
    const now = minutes(new Intl.DateTimeFormat('en-GB', { timeZone: timezone, hour: '2-digit', minute: '2-digit' }).format(nowUs / 1000));
    const read = minutes((await stream(page).locator('[data-video-read]').textContent())!);
    expect((now - read + 1_440) % 1_440).toBeLessThanOrEqual(3);
    await policy('no estimate');
  });

  test('a time server the camera has already, with NTP off: the sheet shows NTP turning on', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.applies);
    const sent: Request[] = [];
    page.on('request', (request) => { if (isApply(request)) sent.push(request); });
    // The fake camera starts with time.example set and NTP off; the server's plan turns NTP on with it.
    const plan = await previewOn(page, async (p) => { await p.locator('[data-video-input="time_server"]').fill('time.example'); });
    expect(plan.value.outcomes[0].fields?.map((field) => field.requested.key)).toContain('time_server_enabled');
    const review = sheet(page).locator('[data-video-plan-review="ready"]');
    await expect(review.locator('[data-video-plan-row="time_server"]')).toContainText('already set');
    const ntp = review.locator('[data-video-plan-row="time_server_enabled"]');
    await expect(ntp.locator('th')).toHaveText('Clock set from the time server');
    await expect(ntp.locator('[data-video-plan-now]')).toHaveText('off');
    await expect(ntp.locator('[data-video-plan-wanted]')).toHaveText('on');
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    expect(sent).toEqual([]);
    await policy('ntp');
  });

  test('Applied: the plan with its estimate, Apply to Camera, the Applied line, and the values the server saved as the camera’s own', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.applies);
    const before = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.applies)).value;

    const plan = await previewOn(page, async (p) => {
      await p.locator('[data-video-input="bitrate"]').fill('2');
      await p.locator('[data-video-input="bitrate_mode"]').selectOption('cbr');
    });
    expect(plan.value.request.targets).toEqual([{ camera_id: cameras.applies, version: before.version }]);
    const review = sheet(page).locator('[data-video-plan-review="ready"]');
    await expect(review.locator('[data-video-plan-row="bitrate_bps"] [data-video-plan-now]')).toHaveText('1 Mbit/s');
    await expect(review.locator('[data-video-plan-row="bitrate_mode"] [data-video-plan-now]')).toHaveText('variable (VBR)');
    // The camera is VBR now, so the plan has an estimate for after the change only.
    await expect(review.locator('[data-video-plan-estimate]')).toHaveText('At these values this stream takes about 21.6 GB a day.');

    const applied = page.waitForRequest(isApply);
    const puts: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.applies)(request)) puts.push(request); });
    await review.locator('[data-video-apply]').click();
    await expect(sheet(page)).toHaveCount(0);
    await applied;
    await expect(stream(page).locator('[data-video-outcome="applying"]')).toBeVisible();
    await expect(stream(page).locator('[data-video-outcome="applied"]')).toHaveText(
      'Applied. The camera has bitrate limit 2 Mbit/s, bitrate control constant (CBR): the server read it back and checked a fresh sample of its video.',
      { timeout: 60_000 });
    // The server saved the same values as the camera's own as it verified them; the page sends nothing.
    await expect(stream(page).locator('[data-video-own="saved"]')).toHaveText('Saved as this camera’s own camera video values too.');
    const camera = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.applies)).value;
    expect(camera.version).toBe(before.version + 1);
    expect(camera.value.settings.main).toEqual([
      { key: 'mode', value: 'off' }, { key: 'bitrate_bps', value: 2_000_000 }, { key: 'bitrate_mode', value: 'cbr' },
    ]);
    await expect(stream(page).locator('[data-video-read]')).toContainText('bitrate limit 2 Mbit/s, bitrate control constant (CBR)');
    // Those own values are now wishes the group names, and only Change… sends them.
    await expect(stream(page).locator('[data-video-wanted]')).toHaveText(
      'Wanted, as this camera’s own values: bitrate limit 2 Mbit/s, bitrate control constant (CBR). Only Change… sends values to the camera.');
    const server = (await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value;
    expect(server.value.outcomes[0].state).toBe('verified');
    expect(server.value.outcomes[0].own_save).toEqual({ result: 'saved', version: before.version + 1 });
    expect(puts).toEqual([]);
    await policy('applied');
  });

  test('Undone: a camera that ignores the change is put back, and says what it has', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    await cameraPage(page, cameras.ignores);
    const saves: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.ignores)(request)) saves.push(request); });
    const applies: Request[] = [];
    page.on('request', (request) => { if (isApply(request)) applies.push(request); });
    await previewOn(page, bitrate('3'));
    // Two activations before the first request settles (as a double click) send one apply.
    await sheet(page).locator('[data-video-apply]').evaluate((button: HTMLButtonElement) => {
      button.click();
      button.click();
    });
    await expect(stream(page).locator('[data-video-outcome="undone"]')).toHaveText(
      'Undone. The camera couldn’t be checked with the new values, so the server put it back to bitrate limit 1 Mbit/s and checked that.',
      { timeout: 90_000 });
    expect(applies).toHaveLength(1);
    // Nothing is saved as the camera's own: the camera doesn't have the values.
    expect(saves).toEqual([]);
    await expect(stream(page).locator('[data-video-own]')).toHaveCount(0);
  });

  test('Not sent: a camera that refuses the write is as it was, and nothing is saved', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    await cameraPage(page, cameras.refuses);
    const saves: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.refuses)(request)) saves.push(request); });
    await previewOn(page, bitrate('3'));
    await sheet(page).locator('[data-video-apply]').click();
    const line = stream(page).locator('[data-video-outcome="not-sent"]');
    await expect(line).toHaveText('Not sent. The camera refused the change, so it is as it was.', { timeout: 90_000 });
    await expect(line).toHaveAttribute('data-video-code', 'state:failed');
    expect(saves).toEqual([]);
  });

  test('Not known: a write whose answer was lost and couldn’t be checked or put back', async ({ context, page }) => {
    test.setTimeout(200_000);
    await open(context, page);
    await cameraPage(page, cameras.drops);
    const saves: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.drops)(request)) saves.push(request); });
    await previewOn(page, bitrate('3'));
    await sheet(page).locator('[data-video-apply]').click();
    const line = stream(page).locator('[data-video-outcome="not-known"]');
    await expect(line).toHaveText(
      'Not known. The server couldn’t check what the camera has after writing to it, or after putting it back. Change… reads the camera again.',
      { timeout: 150_000 });
    await expect(line).toHaveAttribute('data-video-code', 'state:rollback_failed');
    // What the preview read is no longer said to be the camera's value.
    await expect(stream(page).locator('[data-video-read]')).toHaveCount(0);
    await expect(stream(page).locator('[data-video-unknown]')).toContainText('Bitrate limit');
    expect(saves).toEqual([]);
  });

  test('a stale plan is Not sent with Preview Again, and never applied as another plan', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    await cameraPage(page, cameras.applies);
    const applies: Request[] = [];
    const previews: Request[] = [];
    page.on('request', (request) => {
      if (isApply(request)) applies.push(request);
      if (isPreview(request)) previews.push(request);
    });
    await previewOn(page, bitrate('1'));
    // The camera changes on another device after the preview.
    const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.applies);
    const { enabled: _enabled, ...value } = current.value.value as PutCamera & { enabled?: boolean };
    await fixture.api('PUT', '/cameras/' + cameras.applies, { ...value, name: 'Porch (renamed)' }, { 'If-Match': current.etag ?? '' });
    await sheet(page).locator('[data-video-apply]').click();
    const line = stream(page).locator('[data-video-outcome="not-sent"]');
    await expect(line).toContainText('Not sent. The camera or its settings changed after the preview, so nothing was sent.', { timeout: 30_000 });
    await expect(line).toHaveAttribute('data-video-code', 'http:409:stale_plan');
    await page.waitForTimeout(1_500);
    expect([applies.length, previews.length]).toEqual([1, 1]);
    // Preview Again opens a fresh sheet: nothing is previewed or applied until the person asks.
    await line.locator('[data-video-again]').click();
    await expect(sheet(page).locator('[data-video-plan-edit]')).toBeVisible();
    expect([applies.length, previews.length]).toEqual([1, 1]);
    await page.keyboard.press('Escape');
    await fixture.api('PUT', '/cameras/' + cameras.applies, { ...value, name: 'Porch' }, { 'If-Match': (await fixture.api('GET', '/cameras/' + cameras.applies)).etag ?? '' });
  });

  test('an expired plan and a plan used by another request are Not sent, and nothing else is sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    await cameraPage(page, cameras.applies);
    for (const [status, code, words] of [
      [410, 'expired', 'The preview was more than five minutes old, so nothing was sent.'],
      [409, 'plan_consumed', 'This preview was already applied by another request, so this one sent nothing.'],
    ] as const) {
      const applies: Request[] = [];
      const listen = (request: Request) => { if (isApply(request)) applies.push(request); };
      page.on('request', listen);
      // The server's answer for a plan five minutes old, or used by another key: given here, since neither can be
      // made on purpose against the running server.
      await page.route(/\/v0\/video-plans\/[^/]+\/apply$/, (route) => route.fulfill({
        status, contentType: 'application/json', body: JSON.stringify({ code, message: 'Refused.' }),
      }));
      await previewOn(page, bitrate('1'));
      await sheet(page).locator('[data-video-apply]').click();
      const line = stream(page).locator('[data-video-outcome="not-sent"]');
      await expect(line).toContainText(words);
      await expect(line).toHaveAttribute('data-video-code', `http:${status}:${code}`);
      expect(applies).toHaveLength(1);
      await page.unroute(/\/v0\/video-plans\/[^/]+\/apply$/);
      page.off('request', listen);
    }
  });

  test('leaving the page while a plan is held applies nothing, and a late answer acts on nothing', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    const applies: Request[] = [];
    const saves: Request[] = [];
    page.on('request', (request) => {
      if (isApply(request)) applies.push(request);
      if (isCameraPut(cameras.applies)(request)) saves.push(request);
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    const goToCamera = async () => {
      await page.locator(`a[href="/settings/cameras/${cameras.applies}"]`).first().click();
      await expect(stream(page).locator('[data-video-seen-values]')).toBeVisible({ timeout: 30_000 });
    };

    // 1. A preview still out when the page goes: its late answer opens nothing, and nothing is applied.
    await goToCamera();
    let release!: () => void;
    const answered = new Promise<void>((done) => { release = done; });
    await page.route('**/v0/video-plans', async (route) => {
      await answered;
      await route.continue().catch(() => {});
    });
    await page.locator('[data-video-change="main"]').click();
    await page.locator('[data-video-input="fps"]').fill('9');
    await page.locator('[data-video-preview]').click();
    await expect(page.locator('[data-video-preview]')).toHaveText('Reading the camera…');
    await page.goBack();
    await expect(page.locator('[data-settings-camera]').first()).toBeVisible();
    release();
    await page.waitForTimeout(1_500);
    await expect(sheet(page)).toHaveCount(0);
    await page.unroute('**/v0/video-plans');

    // 2. A plan held in the sheet when the page goes: never applied, and the server still has it pending.
    await goToCamera();
    const plan = await previewOn(page, async (p) => { await p.locator('[data-video-input="fps"]').fill('9'); });
    await page.goBack();
    await expect(page.locator('[data-settings-camera]').first()).toBeVisible();
    await page.waitForTimeout(1_500);
    expect((await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.state).toBe('pending');

    // 3. An apply accepted, then the page goes while its end is awaited: the late answer shows nothing and the page
    // sends nothing, but the server saves the values as the camera's own all the same.
    await goToCamera();
    const running = await previewOn(page, bitrate('1.1'));
    let hold = true;
    const heldReads: (() => void)[] = [];
    await page.route(/\/v0\/video-plans\/[^/]+$/, (route) => {
      if (!hold) return route.fallback();
      heldReads.push(() => void route.fallback().catch(() => {}));
    });
    await sheet(page).locator('[data-video-apply]').click();
    await expect(stream(page).locator('[data-video-outcome="applying"]')).toBeVisible();
    await expect.poll(() => heldReads.length).toBeGreaterThan(0);
    await page.goBack();
    await expect(page.locator('[data-settings-camera]').first()).toBeVisible();
    await until(async () => {
      const state = (await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + running.id)).value.value.state;
      return state === 'complete' || state === 'failed' ? true : undefined;
    }, 60_000);
    hold = false;
    for (const each of heldReads.splice(0)) each();
    await page.waitForTimeout(1_500);
    expect(saves).toEqual([]);
    const ran = (await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + running.id)).value.value.outcomes[0];
    expect([ran.state, ran.own_save?.result]).toEqual(['verified', 'saved']);
    await goToCamera();
    await expect(stream(page).locator('[data-video-outcome]')).toHaveCount(0);
    // Back on the page, the camera's values are only what health and a new preview say, and the
    // values the server saved are the camera's own, as its wanted values say.
    await expect(stream(page).locator('[data-video-read]')).toHaveCount(0);
    await expect(stream(page).locator('[data-video-wanted]')).toContainText(/^Wanted, as this camera’s own values: .*bitrate limit 1\.1 Mbit\/s/);
    expect((await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.applies)).value.value.settings.main).toContainEqual({ key: 'bitrate_bps', value: 1_100_000 });
    await expect(group(page)).not.toContainText('If you leave this page');
    expect(applies).toHaveLength(1);
    await page.unroute(/\/v0\/video-plans\/[^/]+$/);
    await policy('leaving the page');
  });
  test('a value changed on another device while the camera is changed: not saved over, and Review Changes saves it from what is there now', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.yard);
    const puts: Request[] = [];
    const reviewed: Request[] = [];
    page.on('request', (request) => {
      if (isCameraPut(cameras.yard)(request)) puts.push(request);
      if (isReviewedSave(request)) reviewed.push(request);
    });
    const plan = await appliedAndHeld(page, holds, bitrate('1.6'));
    await editCamera(fixture, cameras.yard, (value) => ({ ...value, settings: { ...value.settings, main: [...value.settings.main, { key: 'bitrate_bps', value: 5_000_000 }] } }));
    await letGo(holds);
    await expect(stream(page).locator('[data-video-outcome="applied"]')).toBeVisible({ timeout: 60_000 });
    const own = stream(page).locator('[data-video-own="slow"]');
    await expect(own).toContainText('The camera has the new values, but this camera’s settings were changed on another device meanwhile, so they aren’t saved as its own camera video values yet.');
    await expect(own.locator('[data-row-line-action]')).toHaveText('Review Changes');
    const server = (await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.outcomes[0];
    expect(server.own_save).toEqual({ result: 'changed_since', leaves: [{ stream: 'main', key: 'bitrate_bps' }] });
    expect(puts).toEqual([]);
    // Review Changes shows the camera's own value now beside the applied one; Save as Own Values is the plan's own save
    // on the server, against the version the review showed, never a PUT of the page's.
    await own.locator('[data-row-line-action]').click();
    const review = page.locator('[data-video-own-review="main"]');
    await expect(review.locator('[data-video-own-review-row]')).toHaveText(['Bitrate limitMain5 Mbit/s1.6 Mbit/s']);
    expect(puts).toEqual([]);
    expect(reviewed).toEqual([]);
    const shown = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.version;
    await page.locator('[data-settings-dialog="video-own-review"]').getByRole('button', { name: 'Save as Own Values' }).click();
    await expect(stream(page).locator('[data-video-own="saved"]')).toHaveText('Saved as this camera’s own camera video values too.');
    expect(puts).toEqual([]);
    expect(reviewed).toHaveLength(1);
    expect(reviewed[0].headers()['if-match']).toBe(`"${shown}"`);
    expect(reviewed[0].postDataJSON()).toEqual({ camera_id: cameras.yard });
    expect((await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.outcomes[0].own_save).toEqual({ result: 'saved', version: shown + 1 });
    const camera = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.value;
    expect(camera.settings.main).toContainEqual({ key: 'bitrate_bps', value: 1_600_000 });
    await policy('changed since');
  });

  test('a changed_since the page couldn’t read: Try Again reads the camera again and nothing is saved before the review', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    // The camera read this test refuses is logged by the browser as a failed resource.
    const policy = await watch(page, [/status of 503/]);
    await cameraPage(page, cameras.yard);
    const sent: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.yard)(request) || isReviewedSave(request)) sent.push(request); });
    await appliedAndHeld(page, holds, bitrate('1.5'));
    // Another device's newer item reaches the page's mirror; then the page can't read the camera.
    await editCamera(fixture, cameras.yard, (value) => ({ ...value, settings: { ...value.settings, main: [...value.settings.main.filter((leaf) => leaf.key !== 'bitrate_bps'), { key: 'bitrate_bps', value: 5_000_000 }] } }));
    await expect(stream(page).locator('[data-video-wanted]')).toContainText('5 Mbit/s');
    let refuse = true;
    const read = `**/v0/cameras/${cameras.yard}`;
    await page.route(read, (route) => {
      if (route.request().method() !== 'GET' || !refuse) return route.fallback();
      return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'unavailable' }) });
    });
    await letGo(holds);
    const own = stream(page).locator('[data-video-own="slow"]');
    await expect(own).toContainText('couldn’t be read to show what is there now', { timeout: 60_000 });
    await expect(own.locator('[data-row-line-action]')).toHaveText('Try Again');
    refuse = false;
    const again = page.waitForRequest((request) => request.method() === 'GET' && new URL(request.url()).pathname === `/v0/cameras/${cameras.yard}`);
    await own.locator('[data-row-line-action]').click();
    await again;
    const review = page.locator('[data-video-own-review="main"]');
    await expect(review.locator('[data-video-own-review-row]')).toHaveText(['Bitrate limitMain5 Mbit/s1.5 Mbit/s']);
    expect(sent).toEqual([]);
    await page.locator('[data-settings-dialog="video-own-review"]').getByRole('button', { name: 'Cancel' }).click();
    await expect(stream(page).locator('[data-video-own]')).toHaveText('Not saved as this camera’s own camera video values: kept what was there.');
    expect(sent).toEqual([]);
    expect((await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.value.settings.main).toContainEqual({ key: 'bitrate_bps', value: 5_000_000 });
    await page.unroute(read);
    await policy('try again reads first');
  });

  test('an address changed while the camera is changed: not saved, and nothing offered', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.yard);
    const before = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.value;
    const puts: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.yard)(request)) puts.push(request); });
    try {
      const plan = await appliedAndHeld(page, holds, bitrate('1.7'));
      await editCamera(fixture, cameras.yard, (value) => ({ ...value, endpoints: { ...value.endpoints, sub: `${value.endpoints.sub}&stream=2` } }));
      await letGo(holds);
      await expect(stream(page).locator('[data-video-outcome="applied"]')).toBeVisible({ timeout: 60_000 });
      const own = stream(page).locator('[data-video-own="slow"]');
      await expect(own).toContainText('Not saved as this camera’s own camera video values: the camera’s address changed after they were applied.');
      await expect(own.locator('[data-row-line-action]')).toHaveCount(0);
      expect((await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.outcomes[0].own_save).toEqual({ result: 'address_changed' });
      expect((await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.value.settings.main).not.toContainEqual({ key: 'bitrate_bps', value: 1_700_000 });
      expect(puts).toEqual([]);
      await policy('address changed');
    } finally {
      await editCamera(fixture, cameras.yard, (value) => ({ ...value, endpoints: before.endpoints }));
    }
  });

  test('a save the server’s writer can’t take in time: not saved, with the reason in words', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.yard);
    const puts: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.yard)(request)) puts.push(request); });
    const plan = await appliedAndHeld(page, holds, bitrate('1.8'));
    // A rename takes the server's writer and keeps it past the save's five-second wait for it. Its own request gives up
    // before then; the server finishes it once the writer is let go.
    await writeFile(holds.writer, '');
    const renamed = editCamera(fixture, cameras.yard, (value) => ({ ...value, name: 'Yard (renamed)' })).catch(() => undefined);
    await page.waitForTimeout(1_000);
    try {
      await letGo(holds);
      const own = stream(page).locator('[data-video-own="bad"]');
      await expect(own).toContainText('The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server was too busy to save them.', { timeout: 60_000 });
      await expect(stream(page).locator('[data-video-outcome="applied"]')).toBeVisible();
      await expect(own.locator('[data-row-line-action]')).toHaveCount(0);
      expect((await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.outcomes[0].own_save).toEqual({ result: 'not_saved', code: 'rate_limited' });
    } finally {
      await rm(holds.writer, { force: true });
      await renamed;
    }
    expect(puts).toEqual([]);
    await until(async () => ((await fixture.api<Item_for_Camera>('GET', '/cameras/' + cameras.yard)).value.value.name === 'Yard (renamed)' ? true : undefined), 20_000);
    await editCamera(fixture, cameras.yard, (value) => ({ ...value, name: 'Yard' }));
    await policy('not saved');
  });

  test('a save the configuration check refuses: the check’s own reason on the line', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, cameras.yard);
    const sent: Request[] = [];
    page.on('request', (request) => { if (isCameraPut(cameras.yard)(request) || isReviewedSave(request)) sent.push(request); });
    // The server's save writes one own value its configuration check refuses (SW_TEST_PLAN_SAVE_INVALID).
    await writeFile(holds.invalid, '');
    try {
      const plan = await previewOn(page, bitrate('1.9'));
      await sheet(page).locator('[data-video-apply]').click();
      const own = stream(page).locator('[data-video-own="bad"]');
      await expect(own).toHaveText('The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server didn’t accept them. One of its own video or recording settings isn’t valid.', { timeout: 60_000 });
      await expect(own.locator('[data-row-line-action]')).toHaveCount(0);
      expect((await fixture.api<Item_for_VideoPlan>('GET', '/video-plans/' + plan.id)).value.value.outcomes[0].own_save).toEqual({
        result: 'not_saved', code: 'invalid_value', reason: 'setting_invalid', field: 'settings', message: 'One of its own video or recording settings is not valid.',
      });
    } finally {
      await rm(holds.invalid, { force: true });
    }
    expect(sent).toEqual([]);
    await policy('refused by the check');
  });
});

test.describe('settings camera video: screenshots', () => {
  test.describe.configure({ mode: 'serial' });
  test.skip(({ browserName }) => !process.env.SW_CAMERA_VIDEO_SHOTS || browserName !== 'chromium', 'Only with SW_CAMERA_VIDEO_SHOTS=1, in Chrome.');
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** A fake camera that takes every change, and one that refuses writes. */
  let applies: string, refuses: string;
  const fakes: ChildProcess[] = [];
  const shots = join(root, 'web/test-results/shots/ui-sw5');
  /** The scene each fake camera's picture is: their main streams are 640 × 480. */
  const SCENE = 'yard-4x3';

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // With analysis, so the camera page asks for its latest still; the verifying stream sample short, as above.
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true, serverEnv: { SW_TEST_PLAN_WINDOW_MS: '1500' } });
    admin = await fixture.sessionCookie();
    applies = await addFakeCamera(fixture, fakes, 'Porch');
    refuses = await addFakeCamera(fixture, fakes, 'Gate', 'refuse-write');
    await mkdir(shots, { recursive: true });
  });

  test.afterAll(async () => {
    for (const fake of fakes) fake.kill('SIGTERM');
    await fixture?.close();
  });

  /** Opens `id`'s page with its still a sample scene, decoded, and no camera video. Returns what the route served. */
  async function open(context: BrowserContext, page: Page, id: string, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    // One synthetic picture time a second before the end of the window asked for, for every camera.
    await context.route(/\/v0\/cameras\/[^/]+\/pictures\?/, (route) => {
      const end = Number(new URL(route.request().url()).searchParams.get('end_us'));
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ times_us: [end - 1_000_000] }) });
    });
    const served = await routeSampleStills(context, { [fixture.cameras[0].id]: 'carport-person' }, SCENE);
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    await page.setViewportSize(size);
    await openCameraPage(page, fixture.origin, id);
    return served;
  }

  /** The camera's still on screen is the 4:3 yard, decoded at 960 × 720; then the page, scrolled to the group. */
  async function shoot(page: Page, served: Awaited<ReturnType<typeof open>>, id: string, name: string) {
    await expectSampleStills(page, served, { [id]: SCENE });
    await page.waitForTimeout(300);
    await writeFile(join(shots, name), await page.screenshot());
  }

  test('Applied, and the plan sheet with an estimate', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page, applies);
    await previewOn(page, async (p) => {
      await p.locator('[data-video-input="bitrate"]').fill('2');
      await p.locator('[data-video-input="bitrate_mode"]').selectOption('cbr');
    });
    await sheet(page).locator('[data-video-plan-review="ready"] [data-video-apply]').click();
    await expect(stream(page).locator('[data-video-outcome="applied"]')).toBeVisible({ timeout: 60_000 });
    await expect(stream(page).locator('[data-video-own="saved"]')).toBeVisible();
    await group(page).scrollIntoViewIfNeeded();
    await shoot(page, served, applies, 'applied.png');
    // The plan sheet with an estimate: back to VBR from CBR at a lower cap.
    await previewOn(page, async (p) => { await p.locator('[data-video-input="bitrate"]').fill('1.5'); });
    await expect(sheet(page).locator('[data-video-plan-estimate]')).toBeVisible();
    await shoot(page, served, applies, 'plan-sheet.png');
    await page.keyboard.press('Escape');
  });

  test('Not sent', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page, refuses);
    await previewOn(page, bitrate('3'));
    await sheet(page).locator('[data-video-apply]').click();
    await expect(stream(page).locator('[data-video-outcome="not-sent"]')).toBeVisible({ timeout: 90_000 });
    await group(page).scrollIntoViewIfNeeded();
    await shoot(page, served, refuses, 'not-sent.png');
  });

  test('the group on a desktop and on a phone, with the camera’s still at the top of its page', async ({ context, page }) => {
    for (const [name, size] of [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]] as const) {
      const served = await open(context, page, applies, size);
      await shoot(page, served, applies, `page-${name}.png`);
      await group(page).scrollIntoViewIfNeeded();
      await shoot(page, served, applies, `group-${name}.png`);
      await context.unrouteAll({ behavior: 'wait' });
    }
  });
});

test.describe('settings camera video: screenshots of the server’s own-value save lines', () => {
  test.describe.configure({ mode: 'serial' });
  test.skip(({ browserName }) => !process.env.SW_OWN_VALUES_SHOTS || browserName !== 'chromium', 'Only with SW_OWN_VALUES_SHOTS=1, in Chrome.');
  let fixture: RecorderFixture;
  let admin: Cookie;
  let yard: string;
  const fakes: ChildProcess[] = [];
  const { holds, env } = newHolds();
  const shots = join(root, 'web/test-results/shots/ss10');
  const SCENE = 'yard-4x3';

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true, serverEnv: { SW_TEST_PLAN_WINDOW_MS: '1500', ...env } });
    admin = await fixture.sessionCookie();
    yard = await addFakeCamera(fixture, fakes, 'Yard');
    await mkdir(shots, { recursive: true });
  });

  test.afterAll(async () => {
    for (const fake of fakes) fake.kill('SIGTERM');
    await fixture?.close();
    await rm(holds.save, { force: true });
    await rm(holds.writer, { force: true });
    await rm(holds.invalid, { force: true });
  });

  /** Opens Yard's page with its still a generated sample scene and no camera video. Returns what the route served. */
  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.route(/\/v0\/cameras\/[^/]+\/pictures\?/, (route) => {
      const end = Number(new URL(route.request().url()).searchParams.get('end_us'));
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ times_us: [end - 1_000_000] }) });
    });
    const served = await routeSampleStills(context, { [fixture.cameras[0].id]: 'carport-person' }, SCENE);
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    await page.setViewportSize({ width: 1440, height: 900 });
    await openCameraPage(page, fixture.origin, yard);
    return served;
  }

  /** The still on screen is the generated yard; then the page, with the main stream's lines in view. */
  async function shoot(page: Page, served: Awaited<ReturnType<typeof open>>, name: string) {
    await expectSampleStills(page, served, { [yard]: SCENE });
    await stream(page).scrollIntoViewIfNeeded();
    await page.waitForTimeout(300);
    await writeFile(join(shots, name), await page.screenshot());
  }

  test('saved', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page);
    await previewOn(page, bitrate('2'));
    await sheet(page).locator('[data-video-apply]').click();
    await expect(stream(page).locator('[data-video-own="saved"]')).toBeVisible({ timeout: 60_000 });
    await shoot(page, served, 'saved.png');
  });

  test('changed since: the line, and its review', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page);
    await appliedAndHeld(page, holds, bitrate('1.6'));
    await editCamera(fixture, yard, (value) => ({ ...value, settings: { ...value.settings, main: [...value.settings.main.filter((leaf) => leaf.key !== 'bitrate_bps'), { key: 'bitrate_bps', value: 5_000_000 }] } }));
    await letGo(holds);
    const own = stream(page).locator('[data-video-own="slow"]');
    await expect(own).toContainText('changed on another device meanwhile', { timeout: 60_000 });
    await shoot(page, served, 'changed-since.png');
    await own.locator('[data-row-line-action]').click();
    await expect(page.locator('[data-video-own-review="main"] [data-video-own-review-row]')).toHaveCount(1);
    await shoot(page, served, 'changed-since-review.png');
    await page.locator('[data-settings-dialog="video-own-review"]').getByRole('button', { name: 'Cancel' }).click();
  });

  test('address changed', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page);
    const before = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + yard)).value.value;
    try {
      await appliedAndHeld(page, holds, bitrate('1.7'));
      await editCamera(fixture, yard, (value) => ({ ...value, endpoints: { ...value.endpoints, sub: `${value.endpoints.sub}&stream=2` } }));
      await letGo(holds);
      await expect(stream(page).locator('[data-video-own="slow"]')).toContainText('address changed', { timeout: 60_000 });
      await shoot(page, served, 'address-changed.png');
    } finally {
      await editCamera(fixture, yard, (value) => ({ ...value, endpoints: before.endpoints }));
    }
  });

  test('not saved', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page);
    await appliedAndHeld(page, holds, bitrate('1.8'));
    await writeFile(holds.writer, '');
    const renamed = editCamera(fixture, yard, (value) => ({ ...value, name: 'Yard (renamed)' })).catch(() => undefined);
    await page.waitForTimeout(1_000);
    try {
      await letGo(holds);
      await expect(stream(page).locator('[data-video-own="bad"]')).toContainText('too busy', { timeout: 60_000 });
      await shoot(page, served, 'not-saved.png');
    } finally {
      await rm(holds.writer, { force: true });
      await renamed;
    }
    await until(async () => ((await fixture.api<Item_for_Camera>('GET', '/cameras/' + yard)).value.value.name === 'Yard (renamed)' ? true : undefined), 20_000);
    await editCamera(fixture, yard, (value) => ({ ...value, name: 'Yard' }));
  });

  test('not saved: refused by the configuration check, with its reason', async ({ context, page }) => {
    test.setTimeout(150_000);
    const served = await open(context, page);
    await writeFile(holds.invalid, '');
    try {
      await previewOn(page, bitrate('1.9'));
      await sheet(page).locator('[data-video-apply]').click();
      await expect(stream(page).locator('[data-video-own="bad"]')).toContainText('isn’t valid', { timeout: 60_000 });
      await shoot(page, served, 'not-saved-check.png');
    } finally {
      await rm(holds.invalid, { force: true });
    }
  });
});
