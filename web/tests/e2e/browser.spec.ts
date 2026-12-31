import { randomUUID } from 'node:crypto';
import { expect, test } from '@playwright/test';
import type { Page } from '@playwright/test';
import type { MediaCommand, MediaReply, Session } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import type { PlaybackStatus } from '../../src/lib/sw/playback';
import { RecorderFixture, useLoopbackApp, signIn } from './fixture';

let fixture: RecorderFixture;

test.beforeAll(async () => { fixture = await RecorderFixture.start(); });
test.afterAll(async () => { await fixture?.close(); });
const browserErrors = new WeakMap<Page, string[]>();
test.afterEach(async ({ page }, testInfo) => {
  if (testInfo.status !== testInfo.expectedStatus) {
    const errors = browserErrors.get(page) ?? [];
    const diagnostic = fixture ? { ...fixture.diagnostics(), status: (await fixture.api('GET', '/status').catch(() => null))?.value } : null;
    if (diagnostic) console.log(JSON.stringify(diagnostic));
    console.log(await page.locator('main').innerText({ timeout: 1_000 }).catch(() => ''), errors);
    await testInfo.attach('browser-errors', { contentType: 'application/json', body: JSON.stringify(errors) });
  }
});
test.beforeEach(async ({ context, page }) => {
  await useLoopbackApp(context, fixture.origin);
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text());
  });
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('websocket', (socket) => {
    socket.on('socketerror', (error) => errors.push(error));
    if (socket.url().includes('purpose=archive')) {
      const add = (direction: string, data: string | Buffer) => {
        errors.push(direction + (typeof data === 'string' ? data : `binary kind ${data[5]}, ${data.length} bytes`));
      };
      socket.on('framesent', ({ payload }) => add('sent ', payload));
      socket.on('framereceived', ({ payload }) => add('received ', payload));
    }
  });
  browserErrors.set(page, errors);
});

async function stats(page: Page): Promise<LiveStats | null> {
  const result = await page.locator('[data-testid="live-lane"]').evaluateAll((elements) => elements[0]?.getAttribute('data-stats'));
  return result ? JSON.parse(result) : null;
}

async function status(page: Page): Promise<PlaybackStatus | null> {
  const result = await page.locator('[data-testid="archive"]').evaluateAll((elements) => elements[0]?.getAttribute('data-status'));
  return result ? JSON.parse(result) : null;
}

async function canvasShowsVideo(page: Page) {
  return page.locator('canvas').first().evaluate((element) => {
    const preview = document.createElement('canvas');
    preview.width = 24;
    preview.height = 16;
    const context = preview.getContext('2d')!;
    context.drawImage(element as HTMLCanvasElement, 0, 0, preview.width, preview.height);
    const pixels = context.getImageData(0, 0, preview.width, preview.height).data;
    let min = 255;
    let max = 0;
    for (let i = 0; i < pixels.length; i += 4) {
      min = Math.min(min, pixels[i]);
      max = Math.max(max, pixels[i]);
    }
    return max - min > 24;
  });
}

test('signs in through the embedded application and follows a camera change', async ({ page, context }) => {
  const document = await signIn(page, fixture.origin, await fixture.invitation());
  expect(document?.headers()).toMatchObject({ 'cache-control': 'no-cache', 'cross-origin-opener-policy': 'same-origin',
    'cross-origin-resource-policy': 'same-origin', 'referrer-policy': 'same-origin' });
  expect(document?.headers()['content-security-policy']).toContain("worker-src 'self'");
  await expect(page.getByTestId('mirror')).toHaveAttribute('data-phase', 'connected');
  await expect(page.getByText('Camera 1 ·', { exact: false })).toBeVisible();
  const cookie = (await context.cookies()).find((item) => item.name === '__Host-sw_session');
  expect(cookie && { path: cookie.path, secure: cookie.secure, httpOnly: cookie.httpOnly, sameSite: cookie.sameSite })
    .toEqual({ path: '/', secure: true, httpOnly: true, sameSite: 'Strict' });
  await fixture.rename(0, 'Renamed camera');
  await expect(page.getByText('Renamed camera ·', { exact: false })).toBeVisible();
  await fixture.rename(0, 'Camera 1');
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
});

test('pauses and resumes a scaled live canvas', async ({ page }) => {
  await signIn(page, fixture.origin, await fixture.invitation());
  await page.getByRole('link', { name: 'Live', exact: true }).click();
  await expect.poll(async () => (await stats(page))?.drawn ?? 0, { timeout: 12_000 }).toBeGreaterThan(4);
  await expect.poll(() => canvasShowsVideo(page)).toBe(true);
  const drawn = (await stats(page))!;
  expect(drawn.canvasBytes).toBeLessThan(drawn.width * drawn.height * 4);
  await page.getByRole('button', { name: 'Pause view' }).click();
  await expect.poll(async () => (await stats(page))?.status).toBe('View paused');
  const pausedAt = (await stats(page))!.received;
  await page.waitForTimeout(350);
  expect((await stats(page))?.received).toBe(pausedAt);
  expect((await stats(page))?.decodedBytes).toBe(0);
  await page.getByRole('button', { name: 'Resume view' }).click();
  await expect.poll(async () => (await stats(page))?.received ?? 0).toBeGreaterThan(pausedAt);
});

test('uses device pixels for grid stream selection', async ({ browser }, testInfo) => {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1600, height: 900 }, deviceScaleFactor: 2 });
  try {
    await useLoopbackApp(context, fixture.origin);
    const page = await context.newPage();
    await signIn(page, fixture.origin, await fixture.invitation());
    await expect(page.getByText('Camera 1 · main live · sub live', { exact: false })).toBeVisible();
    await page.evaluate(() => { location.hash = 'live-grid?count=1&fallback=off'; });
    await expect.poll(async () => (await stats(page))?.profile ?? '', { timeout: 10_000 }).toBe('main');
    await expect.poll(async () => (await stats(page))?.drawn ?? 0).toBeGreaterThan(2);
    const css = await page.locator('canvas').first().boundingBox();
    const pixels = (await stats(page))!.canvasBytes / 4;
    expect(Math.abs(pixels - css!.width * css!.height * 4) / pixels).toBeLessThan(0.01);
    await expect.poll(() => canvasShowsVideo(page)).toBe(true);
    await testInfo.attach('dimensions', { body: JSON.stringify({ css, pixels }), contentType: 'application/json' });
  } finally {
    await context.close();
  }
});

test('decodes live video and reconnects after a real recorder restart', async ({ page, browser, browserName }, testInfo) => {
  test.setTimeout(105_000);
  await signIn(page, fixture.origin, await fixture.invitation());
  const support = await page.evaluate(async () => {
    if (!('VideoDecoder' in globalThis)) return { avc: false, hevc: false };
    const check = async (codec: string) => (await VideoDecoder.isConfigSupported({ codec })).supported;
    return { avc: await check('avc1.42001E'), hevc: await check('hvc1.1.6.L93.B0') };
  });
  test.skip(!support.avc && !support.hevc, 'The browser does not offer AVC or HEVC decoding through WebCodecs.');
  const session = browserName === 'chromium' ? await page.context().newCDPSession(page) : undefined;
  const properties = new Map<string, string>();
  session?.on('Media.playerPropertiesChanged', (event) => {
    for (const property of event.properties) if (/decoder/i.test(property.name)) properties.set(property.name, property.value);
  });
  await session?.send('Media.enable');
  await page.getByRole('link', { name: 'Live', exact: true }).click();
  await expect.poll(async () => (await stats(page))?.drawn ?? 0, { timeout: 12_000, message: 'first live picture' }).toBeGreaterThan(20);
  await expect.poll(() => canvasShowsVideo(page)).toBe(true);
  await expect.poll(async () => (await stats(page))?.clock?.uncertaintyUs ?? Infinity).toBeLessThan(10_000);
  const before = (await stats(page))!;
  await page.waitForTimeout(60_000);
  const after = (await stats(page))!;
  const drawn = after.drawn - before.drawn;
  const received = after.received - before.received;
  expect(drawn).toBeGreaterThan(600);
  // Allow the single-view browser smoke test more scheduling jitter than the grid target.
  expect((after.late - before.late) / drawn).toBeLessThan(0.05);
  expect((after.dropped - before.dropped) / received).toBeLessThan(0.05);
  expect(after.decoderErrors - before.decoderErrors).toBe(0);
  await fixture.restart();
  await expect.poll(async () => (await stats(page))?.reconnectMs ?? 0, { timeout: 14_000 }).toBeGreaterThan(0);
  await expect(page.getByTestId('mirror')).toHaveAttribute('data-phase', 'connected');
  await expect(page.getByTestId('mirror')).toHaveAttribute('data-resets', '0');
  if (support.avc && after.profile === 'main') {
    await page.getByLabel('Profile').selectOption('sub');
    await expect.poll(async () => (await stats(page))?.profile, { timeout: 8_000 }).toBe('sub');
    expect((await stats(page))?.codec).toBe('avc');
  }
  await testInfo.attach('decoder', { contentType: 'application/json', body: JSON.stringify({
    browser: browser.version(), browserName, support, stream: after.profile, codec: after.codec,
    width: after.width, height: after.height, properties: Object.fromEntries(properties),
  }) });
});

test('plays, pauses, seeks, steps in both directions and scrubs an archive', async ({ page, browserName }) => {
  const wire: { command?: MediaCommand; reply?: MediaReply; picture?: { sequence: number; ptsUs: number } }[] = [];
  page.on('websocket', (socket) => {
    if (!socket.url().includes('purpose=archive')) return;
    socket.on('framesent', ({ payload }) => {
      if (typeof payload === 'string') wire.push({ command: JSON.parse(payload) });
    });
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload === 'string') wire.push({ reply: JSON.parse(payload) });
      else if (payload.length >= 28 && payload[5] === 2) {
        wire.push({ picture: { sequence: Number(payload.readBigUInt64BE(12)), ptsUs: Number(payload.readBigInt64BE(20)) } });
      }
    });
  });
  await signIn(page, fixture.origin, await fixture.invitation());
  const avc = await page.evaluate(async () => 'VideoDecoder' in globalThis &&
    (await VideoDecoder.isConfigSupported({ codec: 'avc1.42001E' })).supported);
  test.skip(!avc, 'The archive fixture uses AVC through WebCodecs.');

  const start = Date.now() * 1000 - 60_000_000;
  await expect.poll(async () => {
    const coverage = await fixture.api<{ items: { start_us: number; end_us: number }[] }>('GET',
      `/cameras/${fixture.cameras[0].id}/coverage?stream=sub&start_us=${start}&end_us=${Date.now() * 1000}`);
    return coverage.value.items.reduce((length, item) => length + item.end_us - item.start_us, 0);
  }, { timeout: 18_000 }).toBeGreaterThan(4_000_000);

  await page.getByRole('link', { name: 'Recordings' }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? 0, { timeout: 10_000 }).toBeGreaterThan(0);
  await expect.poll(() => canvasShowsVideo(page)).toBe(true);
  const first = (await status(page))!.displayed!.ptsUs;
  await page.getByRole('button', { name: 'Play', exact: true }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? 0).toBeGreaterThan(first + 200_000);
  await page.getByRole('button', { name: 'Hold', exact: true }).click();
  await expect.poll(async () => (await status(page))?.phase).toBe('held');
  const held = (await status(page))!.displayed!.ptsUs;
  await page.waitForTimeout(250);
  expect((await status(page))!.displayed!.ptsUs).toBe(held);
  await page.getByRole('button', { name: 'Play', exact: true }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? 0).toBeGreaterThan(held);
  await page.getByRole('button', { name: 'Pause', exact: true }).click();
  await expect.poll(async () => (await status(page))?.phase).toBe('paused');
  const saved = (await status(page))!.displayed!;
  await page.waitForTimeout(400);
  expect((await status(page))!.displayed).toEqual(saved);
  const resumeWire = wire.length;
  await page.getByRole('button', { name: 'Play', exact: true }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? 0).toBeGreaterThan(saved.ptsUs);
  if (browserName === 'chromium') expect(wire.slice(resumeWire).some(({ command }) => command?.type === 'playback' &&
    command.action.op === 'play' && command.action.exact_start && command.action.sequence === saved.sequence)).toBe(true);
  await page.getByRole('button', { name: 'Pause', exact: true }).click();
  await expect.poll(async () => (await status(page))?.phase).toBe('paused');
  const paused = (await status(page))!.displayed!.ptsUs;
  await page.getByRole('button', { name: 'Step forward' }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? 0).toBeGreaterThan(paused);
  const stepped = (await status(page))!.displayed!.ptsUs;
  await page.getByRole('button', { name: 'Step backward' }).click();
  await expect.poll(async () => (await status(page))?.displayed?.ptsUs ?? Infinity).toBeLessThan(stepped);
  const timeline = page.getByRole('slider', { name: 'Timeline' });
  const startingWire = wire.length;
  const target = await timeline.evaluate((element) => {
    const input = element as HTMLInputElement;
    const min = Number(input.min);
    const span = Number(input.max) - min;
    for (const fraction of [0.25, 0.35, 0.45, 0.55, 0.65]) {
      input.valueAsNumber = Math.round(min + span * fraction);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    }
    input.dispatchEvent(new Event('change', { bubbles: true }));
    return input.valueAsNumber;
  });
  await expect.poll(async () => {
    const shown = await status(page);
    return shown?.phase === 'paused' && shown.displayed ? Math.abs(shown.displayed.ptsUs - target) : Infinity;
  }).toBeLessThan(100_000);
  if (browserName === 'chromium') {
    let scrub: number | undefined;
    let selected: { sequence: number; target_us: number } | undefined;
    let previews = 0;
    for (const { command, reply, picture } of wire.slice(startingWire)) {
      if (command?.type === 'playback' && command.action.op === 'scrub') {
        expect(scrub).toBeUndefined();
        scrub = command.request;
        previews++;
      }
      if (reply?.type === 'positioned' && reply.request === scrub) selected = reply;
      if (reply?.type === 'rejected' && reply.request === scrub) scrub = undefined;
      if (picture && selected && selected.sequence === picture.sequence && selected.target_us === picture.ptsUs) {
        selected = scrub = undefined;
      }
      if (command?.type === 'playback' && command.action.op === 'seek') expect(scrub).toBeUndefined();
    }
    expect(previews).toBeGreaterThan(0);
    expect(previews).toBeLessThan(5);
    expect(wire.slice(startingWire).filter(({ command }) =>
      command?.type === 'playback' && command.action.op === 'seek')).toHaveLength(1);
    expect(wire.some(({ command }) => command?.type === 'playback' &&
      command.action.op === 'play' && command.action.exact_start === true)).toBe(true);
  }
});

test('takes a fresh snapshot on permission reset and returns to sign-in on revocation', async ({ page }) => {
  const user = randomUUID();
  const grants = [{ camera_id: fixture.cameras[0].id, live: true, playback: true }];
  const created = await fixture.user(user, { role: 'viewer', name: 'Viewer test', grants });
  await signIn(page, fixture.origin, await fixture.invitation(user));
  await expect(page.getByTestId('mirror')).toHaveAttribute('data-phase', 'connected');
  const connection = await page.evaluate(async () => {
    const response = await fetch('/v0/session');
    return response.json() as Promise<Session>;
  });
  await fixture.user(user, { role: 'viewer', name: 'Viewer test', grants: [] }, created.etag ?? '"1"');
  await expect(page.getByTestId('mirror')).toHaveAttribute('data-resets', '1', { timeout: 10_000 });
  await expect(page.getByText('No cameras available.')).toBeVisible();
  await fixture.api('DELETE', '/devices/' + connection.principal_id);
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible({ timeout: 10_000 });
});
