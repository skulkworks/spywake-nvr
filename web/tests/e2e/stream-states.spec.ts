import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

// The states the server or the live engine has to explain (audit rows 43 to 45
// and 52): too many windows, stepped down to sub, Slow, and a stream this browser cannot play. Late pictures and an
// unplayable codec are brought about by the test build's switches (`swTestLate`, `swMediaTestLate`,
// `swTestRefuseCodecs`, and `swTestFailKeys` for a decoder failing on a stream's first key), the rest by the fixture's server as it is. Every context goes through useLoopbackApp before
// its first page, so nothing outside 127.0.0.1 is contacted. Screenshots go to web/test-results/shots/ss12
// (Chrome only), with the picture replaced by a generated test pattern: never a camera's video.

const SHOTS = join(root, 'web/test-results/shots/ss12');
const AMBER = 'rgb(217, 164, 65)';

type Readout = { pictured: boolean; stats: { profile: string | null; reason: string | null; note: { kind: string; latePercent?: number } | null } | null };

const readout = (page: Page) => page.evaluate(() =>
  (window as Window & { swCameraPicture?: () => Readout }).swCameraPicture?.() ?? null) as Promise<Readout | null>;

/** Waits until every tile on the grid has drawn its first picture. */
async function picturesUp(page: Page, count: number) {
  await expect.poll(() => page.evaluate(() => Object.values(
    (window as Window & { swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> } }).swGridPictures?.().cameras ?? {},
  ).filter((camera) => camera.pictured).length), { timeout: 40_000 }).toBe(count);
}

/** Hides or shows the page as a browser does for a tab in the background. */
async function setHidden(page: Page, hidden: boolean) {
  await page.evaluate((hidden) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

/** Page errors and content-policy violations, from before the first page load. */
async function watch(page: Page) {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as Window & { __cspViolations?: string[] };
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    if (page.isClosed()) return;
    const violations = await page.evaluate(() => (window as Window & { __cspViolations?: string[] }).__cspViolations ?? []);
    expect({ violations, errors }, where).toEqual({ violations: [], errors: [] });
  };
}

/**
 * Hides every canvas showing a picture and puts a generated test pattern (a grey and copper checkerboard) behind it,
 * in its place, for screenshots only. A canvas with no picture yet is left as it is.
 */
async function testPattern(page: Page) {
  await page.evaluate(() => {
    for (const canvas of document.querySelectorAll<HTMLCanvasElement>('canvas.shown[data-live-canvas], canvas.shown[data-recorded-canvas], a.tile canvas.shown')) {
      canvas.style.visibility = 'hidden';
      const holder = canvas.parentElement!;
      if (holder.querySelector(':scope > [data-test-pattern]')) continue;
      const pattern = document.createElement('div');
      pattern.dataset.testPattern = '';
      for (const property of ['left', 'top', 'width', 'height'] as const) pattern.style[property] = canvas.style[property] || '0';
      if (!canvas.style.width) Object.assign(pattern.style, { left: '0', top: '0', width: '100%', height: '100%' });
      Object.assign(pattern.style, {
        position: 'absolute',
        background: 'repeating-conic-gradient(#4a5a6e 0 25%, #3a4757 0 50%) 0 0 / 80px 80px, #3a4757',
        boxShadow: 'inset 0 0 0 6px #8a5a35',
      });
      holder.insertBefore(pattern, canvas);
    }
  });
}

async function shot(page: Page, browserName: string, name: string) {
  if (browserName !== 'chromium') return;
  await mkdir(SHOTS, { recursive: true });
  await testPattern(page);
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
}

/** Rewrites camera `id`'s health on its way to the page, from the snapshot and the event socket. */
type StreamsHealth = Record<'main' | 'sub', { warnings: string[]; state: string }>;
async function rewriteHealth(page: Page, id: string, change: (streams: StreamsHealth) => void) {
  type Item = { id: string; resource: { kind: string; data: { streams: StreamsHealth } } };
  const edit = (item: Item | undefined) => {
    if (item?.id === id && item.resource.kind === 'health') change(item.resource.data.streams);
  };
  await page.route('**/v0/snapshot*', async (route) => {
    const response = await route.fetch();
    const body = await response.json() as { items: Item[] };
    for (const item of body.items) edit(item);
    await route.fulfill({ response, json: body });
  });
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (typeof message !== 'string') return ws.send(message);
      const event = JSON.parse(message) as { changes?: { entry?: Item }[] };
      for (const item of event.changes ?? []) edit(item.entry);
      ws.send(JSON.stringify(event));
    });
  });
}

test.describe('what the server and the live engine explain', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    // Camera 1's main stream is HEVC and its sub AVC; Camera 2's are both AVC.
    fixture = await RecorderFixture.start(2);
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1280, height: 800 });
    return watch(page);
  }

  test('row 52: a fifth window says four are already streaming, asks the server once meanwhile, and takes over when one closes, on the camera view too; a window hidden 20 s gives its slot back', async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const limit = (await fixture.api<{ limits: { media_instances_per_credential: number | null } }>('GET', '/info')).value.limits.media_instances_per_credential;
    expect(limit).toBe(4);
    // Four windows of the same sign-in, each streaming.
    const windows: Page[] = [page];
    for (let i = 1; i < 4; i++) windows.push(await context.newPage());
    for (const window of windows) {
      await window.setViewportSize({ width: 1280, height: 800 });
      await window.goto(fixture.origin + '/');
      await picturesUp(window, 2);
    }
    const fifth = await context.newPage();
    await fifth.setViewportSize({ width: 1280, height: 800 });
    const checkFifth = await watch(fifth);
    const upgrades: number[] = [];
    fifth.on('websocket', (socket) => { if (/\/v0\/media/.test(socket.url())) upgrades.push(Date.now()); });
    await fifth.goto(fixture.origin + '/');
    const banner = fifth.locator('[data-windows-banner]');
    await expect(banner).toHaveText('Four windows are already streaming. Close one, or wait: this window takes over when a slot frees.', { timeout: 20_000 });
    await expect(banner).toHaveAttribute('role', 'status');
    // Asked once, and not again while every slot stays taken: no storm of retries.
    await fifth.waitForTimeout(8_000);
    expect(upgrades).toHaveLength(1);
    await expect(fifth.locator('[data-link-banner]')).toHaveCount(0);
    for (const window of windows) await picturesUp(window, 2);
    await shot(fifth, browserName, 'too-many-windows-grid');

    // On the camera view too.
    await fifth.locator(`a.tile[data-camera="${fixture.cameras[1].id}"]`).click();
    await expect(fifth.locator('[data-camera-screen]')).toBeVisible();
    await expect(banner).toBeVisible();
    // The camera view says it waits for a slot, not that it is connecting.
    await expect(fifth.locator('[data-camera-screen] .detail')).toHaveText('Waiting for a slot');
    await expect(fifth.locator('[data-camera-screen]')).not.toContainText('Connecting');
    await expect.poll(async () => (await banner.boundingBox())?.y ?? -1).toBeGreaterThanOrEqual(56);
    await fifth.waitForTimeout(2_000);
    await expect(banner).toBeVisible();
    expect(upgrades).toHaveLength(1);
    await fifth.mouse.move(640, 400);
    await shot(fifth, browserName, 'too-many-windows-camera');

    // One window closes: the fifth takes over, told by the closing window, well before its own 15 s fallback.
    const closedAt = Date.now();
    const before = upgrades.length;
    await windows[0].close();
    // Its next upgrade comes on the closing window's notice, within 2 s: well before the 12 s fallback could fire.
    await expect.poll(() => upgrades.length, { timeout: 2_000, intervals: [50], message: 'the fifth asks on the closing window’s notice' })
      .toBeGreaterThan(before);
    expect(upgrades[before] - closedAt).toBeLessThan(2_000);
    await expect.poll(async () => (await readout(fifth))?.pictured ?? false, {
      timeout: 20_000, message: 'the fifth window takes over',
    }).toBe(true);
    const tookOverMs = Date.now() - closedAt;
    await expect(banner).toHaveCount(0);
    expect(upgrades.length).toBeLessThanOrEqual(3);
    test.info().annotations.push({ type: 'took over', description: `${tookOverMs} ms after a window closed, ${upgrades.length} upgrades in all` });
    await checkFifth('the fifth window');

    // A sixth waits; one of the four streaming hides, and gives its slot back after 20 s: the sixth takes over. Shown
    // again, the hidden one now waits in its turn.
    const sixth = await context.newPage();
    await sixth.setViewportSize({ width: 1280, height: 800 });
    await sixth.goto(fixture.origin + '/');
    const sixthBanner = sixth.locator('[data-windows-banner]');
    await expect(sixthBanner).toBeVisible({ timeout: 20_000 });
    const hidden = windows[1];
    const hiddenAt = Date.now();
    await setHidden(hidden, true);
    await sixth.waitForTimeout(15_000);
    await expect(sixthBanner).toBeVisible();
    await picturesUp(sixth, 2);
    // From the client's 20 s, not the server's close of an idle connection at 30 s.
    expect(Date.now() - hiddenAt).toBeGreaterThanOrEqual(19_000);
    expect(Date.now() - hiddenAt).toBeLessThanOrEqual(27_000);
    await expect(sixthBanner).toHaveCount(0);
    await setHidden(hidden, false);
    await expect(hidden.locator('[data-windows-banner]')).toBeVisible({ timeout: 20_000 });
    for (const window of [...windows.slice(1), fifth, sixth]) await window.close();
  });

  test('a window paused in recorded playback, hidden 20 s, gives its live and recorded sockets back; shown again it resumes at the same picture, paused, and plays on from it', async ({ context, page }) => {
    test.setTimeout(150_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    // Three windows on the grid and one on a camera view, paused 30 s back: the four slots are taken.
    const windows: Page[] = [page];
    for (let i = 1; i < 4; i++) windows.push(await context.newPage());
    for (const window of windows.slice(0, 3)) {
      await window.setViewportSize({ width: 1280, height: 800 });
      await window.goto(fixture.origin + '/');
      await picturesUp(window, 2);
    }
    const playback = windows[3];
    await playback.setViewportSize({ width: 1280, height: 800 });
    const check = await watch(playback);
    const screen = playback.locator('[data-camera-screen]');
    await playback.goto(`${fixture.origin}/camera/${fixture.cameras[1].id}`);
    await expect.poll(async () => (await readout(playback))?.pictured ?? false, { timeout: 40_000 }).toBe(true);
    await playback.locator('main[data-screen]').focus();
    await playback.keyboard.press('r');
    await expect(screen).toHaveAttribute('data-playback', /^(playing|paused)$/, { timeout: 15_000 });
    if ((await screen.getAttribute('data-playback')) === 'playing') await playback.keyboard.press(' ');
    await expect(screen).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await expect(screen).not.toHaveAttribute('data-picture-us', '');
    const pausedAt = await screen.getAttribute('data-picture-us');
    const playheadAt = await screen.getAttribute('data-playhead-us');

    const fifth = await context.newPage();
    await fifth.setViewportSize({ width: 1280, height: 800 });
    await fifth.goto(fixture.origin + '/');
    await expect(fifth.locator('[data-windows-banner]')).toBeVisible({ timeout: 20_000 });
    const hiddenAt = Date.now();
    await setHidden(playback, true);
    // Its slot frees only once both its live and its recorded sockets are gone: then the fifth takes over.
    await picturesUp(fifth, 2);
    expect(Date.now() - hiddenAt).toBeGreaterThanOrEqual(19_000);
    expect(Date.now() - hiddenAt).toBeLessThanOrEqual(27_000);
    await expect(fifth.locator('[data-windows-banner]')).toHaveCount(0);
    await fifth.close();

    // Shown again with a slot free: the same picture, still paused, and play goes on from it.
    await setHidden(playback, false);
    await expect(playback.locator('[data-windows-banner]')).toHaveCount(0);
    await expect(screen).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
    await playback.waitForTimeout(3_000);
    await expect(screen).toHaveAttribute('data-playback', 'paused');
    await expect(screen).toHaveAttribute('data-picture-us', pausedAt!);
    await expect(screen).toHaveAttribute('data-playhead-us', playheadAt!);
    await playback.locator('main[data-screen]').focus();
    await playback.keyboard.press(' ');
    await expect.poll(async () => Number(await screen.getAttribute('data-picture-us')), { timeout: 15_000 }).toBeGreaterThan(Number(pausedAt));
    expect(Number(await screen.getAttribute('data-picture-us')) - Number(pausedAt)).toBeLessThan(5_000_000);
    await check('the window shown again');
    for (const window of windows.slice(1)) await window.close();
  });

  test('row 44: pictures falling behind step the camera view down to sub: an amber chip, the note with how many were late, Try again goes back to main, Keep SD stays', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const check = await open(context, page);
    await page.addInitScript(() => { (window as Window & { swTestLate?: number }).swTestLate = 0.14; });
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[1].id}`);
    await expect.poll(async () => (await readout(page))?.stats?.note?.kind ?? null, { timeout: 40_000 }).toBe('stepped-down');
    const late = (await readout(page))!.stats!.note!.latePercent!;
    // At least the share the test counts late; headless browsers draw some late of their own.
    expect(late).toBeGreaterThanOrEqual(12);
    expect(late).toBeLessThanOrEqual(100);
    expect((await readout(page))!.stats!.profile).toBe('sub');
    const chip = page.locator('[data-stream-chip]');
    await page.mouse.move(640, 400);
    await expect(chip).toHaveAttribute('data-stream-note-chip', 'stepped-down', { timeout: 5_000 });
    // The camera's short name in the header is whole, not cut with an ellipsis, with the header free.
    const label = page.locator('[data-switcher-button] .label');
    await expect(label).toHaveText(fixture.cameras[1].name);
    expect(await label.evaluate((element) => element.scrollWidth <= element.clientWidth), 'the name is not cut').toBe(true);
    expect(await chip.evaluate((element) => getComputedStyle(element).color)).toBe(AMBER);
    await chip.click();
    const note = page.locator('[data-stream-note="stepped-down"]');
    await expect(note).toBeVisible();
    await expect(note.locator('[data-stream-note-text]')).toHaveText(
      new RegExp(`^Showing the sub stream\\. The (4K|HD|SD|main) stream fell behind on this connection \\(${late}% of pictures late\\)\\.$`));
    const tryAgain = note.locator('[data-stream-note-action="try-main"]');
    await expect(tryAgain).toHaveText(/^Try (4K|HD|SD|main) again$/);
    await expect(note.locator('[data-stream-note-action="keep-sub"]')).toHaveText('Keep SD');
    await expect(tryAgain).toBeFocused();
    await shot(page, browserName, 'stepped-down-to-sub');

    // Try again, with pictures on time now: back on main, the note and the amber gone.
    await page.evaluate(() => (window as Window & { swMediaTestLate?: (share: number) => void }).swMediaTestLate?.(0));
    await tryAgain.click();
    await expect(note).toHaveCount(0);
    // The chip loses its note, so focus goes to the camera view itself, and stays there.
    const screen = page.locator('main[data-screen]');
    await expect(screen).toBeFocused();
    await expect.poll(async () => (await readout(page))?.stats?.profile, { timeout: 20_000 }).toBe('main');
    expect((await readout(page))!.stats!.note).toBeNull();
    await expect(screen).toBeFocused();
    await page.mouse.move(600, 380);
    await expect(chip).not.toHaveAttribute('data-stream-note-chip', /.*/);

    // Behind again: down again; Keep SD stays on sub, the chip no longer amber, with a note that lets it go.
    await page.evaluate(() => (window as Window & { swMediaTestLate?: (share: number) => void }).swMediaTestLate?.(0.14));
    await expect.poll(async () => (await readout(page))?.stats?.note?.kind ?? null, { timeout: 40_000 }).toBe('stepped-down');
    await page.mouse.move(640, 400);
    await expect(chip).toHaveAttribute('data-stream-note-chip', 'stepped-down', { timeout: 5_000 });
    await chip.click();
    await page.locator('[data-stream-note-action="keep-sub"]').click();
    // The chip stays a button (its note now the stream kept), and has the focus.
    await expect(chip).toBeFocused();
    await expect.poll(async () => (await readout(page))?.stats?.reason, { timeout: 10_000 }).toBe('application');
    await expect(chip).toBeFocused();
    await page.evaluate(() => (window as Window & { swMediaTestLate?: (share: number) => void }).swMediaTestLate?.(0));
    await page.waitForTimeout(3_000);
    expect((await readout(page))!.stats).toMatchObject({ profile: 'sub', note: null });
    await page.mouse.move(600, 380);
    await expect(chip).toHaveAttribute('data-stream-note-chip', 'kept');
    expect(await chip.evaluate((element) => getComputedStyle(element).color)).not.toBe(AMBER);
    await chip.click();
    await expect(page.locator('[data-stream-note="kept"] [data-stream-note-text]')).toHaveText('Kept on the sub stream for this view.');
    await check('stepped down');
  });

  test('row 44: with no usable sub stream, pictures falling behind keep the view on main and the chip says Slow', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    const check = await open(context, page);
    const camera = fixture.cameras[1];
    await rewriteHealth(page, camera.id, (streams) => { streams.sub.warnings = [...streams.sub.warnings, 'no_sub']; });
    await page.addInitScript(() => { (window as Window & { swTestLate?: number }).swTestLate = 0.14; });
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    await expect.poll(async () => (await readout(page))?.stats?.note?.kind ?? null, { timeout: 40_000 }).toBe('slow');
    expect((await readout(page))!.stats!.profile).toBe('main');
    const chip = page.locator('[data-stream-chip]');
    await page.mouse.move(640, 400);
    await expect(chip).toHaveText('Slow');
    expect(await chip.evaluate((element) => getComputedStyle(element).color)).toBe(AMBER);
    await chip.click();
    await expect(page.locator('[data-stream-note="slow"] [data-stream-note-text]')).toHaveText(
      /^Pictures are falling behind on this connection \(\d+% late\)\. This camera has no sub stream to step down to, so the view stays on its main stream\.$/);
    await shot(page, browserName, 'slow-no-sub');
    // Still on main some seconds on.
    await page.waitForTimeout(5_000);
    expect((await readout(page))!.stats!.profile).toBe('main');
    await check('slow');
  });

  test('row 45: a stream this browser cannot play: the note opens by itself with its codec and size; Why? says why; Use the sub stream is kept for the camera on this device, across a reload, until let go', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const check = await open(context, page);
    const camera = fixture.cameras[0];
    type Streams = Record<'main' | 'sub', { probe: { codec: string | null; width: number | null; height: number | null } }>;
    const streams = async () => (await fixture.api<{ value: { streams: Streams } }>('GET', `/cameras/${camera.id}/health`)).value.value.streams;
    await expect.poll(async () => { const now = await streams(); return [now.main.probe.codec, now.sub.probe.codec]; }, { timeout: 30_000 }).toEqual(['hevc', 'avc']);
    const health = await streams();
    await page.addInitScript(() => { (window as Window & { swTestRefuseCodecs?: string[] }).swTestRefuseCodecs = ['hevc']; });
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    const note = page.locator('[data-stream-note="codec"]');
    await expect(note).toBeVisible({ timeout: 40_000 });
    await expect(note.locator('[data-stream-note-text]')).toHaveText(
      `This browser can’t play HEVC. ${camera.name}’s main stream is HEVC ${health.main.probe.width}×${health.main.probe.height}. Its sub stream is AVC and plays here.`);
    expect((await readout(page))!.stats).toMatchObject({ profile: 'sub', reason: 'codec' });
    // Opened by itself, it leaves focus where it was.
    expect(await note.evaluate((element) => element.contains(document.activeElement))).toBe(false);
    await note.locator('[data-stream-note-action="why"]').click();
    await expect(note.locator('[data-stream-note-why]')).toHaveText(/^A browser plays only the codecs this computer decodes for it, and HEVC is often among the missing\./);
    // Why? goes, and the focus stays in the note, on what it opened.
    await expect(note.locator('[data-stream-note-why]')).toBeFocused();
    await shot(page, browserName, 'cannot-play-hevc');

    await note.locator('[data-stream-note-action="use-other"]').click();
    await expect(note).toHaveCount(0);
    await expect(page.locator('[data-stream-chip]')).toBeFocused();
    const installation = (await fixture.api<{ id: string }>('GET', '/info')).value.id;
    expect(await page.evaluate(([server, id]) => localStorage.getItem(`sw.stream-pin.${server}.${id}`), [installation, camera.id])).toBe('sub');
    await expect.poll(async () => (await readout(page))?.stats?.reason, { timeout: 10_000 }).toBe('application');

    // Kept across a reload: the view asks for sub from the start, and no note opens.
    await page.reload();
    await expect.poll(async () => (await readout(page))?.pictured ?? false, { timeout: 40_000 }).toBe(true);
    expect((await readout(page))!.stats).toMatchObject({ profile: 'sub', reason: 'application', note: null });
    await page.waitForTimeout(2_000);
    await expect(page.locator('[data-stream-note]')).toHaveCount(0);
    // The chip opens what was kept, and lets it go: the note comes back, as main still cannot play here.
    await page.mouse.move(640, 400);
    const chip = page.locator('[data-stream-chip]');
    await expect(chip).toHaveAttribute('data-stream-note-chip', 'kept');
    await chip.click();
    const kept = page.locator('[data-stream-note="kept"]');
    await expect(kept.locator('[data-stream-note-text]')).toHaveText(`This device keeps ${camera.name} on its sub stream, as chosen when its main stream couldn’t play here.`);
    await kept.locator('[data-stream-note-action="forget"]').click();
    await expect(page.locator('main[data-screen]')).toBeFocused();
    expect(await page.evaluate(([server, id]) => localStorage.getItem(`sw.stream-pin.${server}.${id}`), [installation, camera.id])).toBeNull();
    await expect(note).toBeVisible({ timeout: 20_000 });
    await check('cannot play');
  });

  test('a decoder failing on the first key of main says so once sub draws, with Use the sub stream; failing on both, the camera view and its tile say neither plays here', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const check = await open(context, page);
    // Camera 2: AVC on both streams, so the browser's codec check passes both and only the decoder fails.
    const camera = fixture.cameras[1];
    await page.addInitScript(() => { (window as Window & { swTestFailKeys?: string[] }).swTestFailKeys = ['main']; });
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    const note = page.locator('[data-stream-note="codec"]');
    await expect(note).toBeVisible({ timeout: 40_000 });
    await expect(note.locator('[data-stream-note-text]')).toHaveText(
      new RegExp(`^This browser can’t decode ${camera.name}’s main stream \\(AVC \\d+×\\d+\\): its decoder failed on the first picture\\. Its sub stream is AVC and plays here\\.$`));
    expect((await readout(page))!.stats).toMatchObject({ profile: 'sub' });
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-state', 'live');
    await note.locator('[data-stream-note-action="why"]').click();
    await expect(note.locator('[data-stream-note-why]')).toHaveText(/^This browser says it plays AVC, but its decoder failed on the first picture of this stream/);
    await expect(note.locator('[data-stream-note-action="use-other"]')).toHaveText('Use the sub stream');
    await shot(page, browserName, 'decoder-failed-main');
    await check('main fails');

    // Both streams failing: no picture is coming, and the camera view and the tile say so plainly.
    const both = await context.newPage();
    const checkBoth = await watch(both);
    await both.addInitScript(() => { (window as Window & { swTestFailKeys?: string[] }).swTestFailKeys = ['main', 'sub']; });
    await both.setViewportSize({ width: 1280, height: 800 });
    await page.close();
    await both.goto(`${fixture.origin}/camera/${camera.id}`);
    const screen = both.locator('[data-camera-screen]');
    await expect(screen).toHaveAttribute('data-state', 'unplayable', { timeout: 40_000 });
    await expect(screen.locator('.message .headline')).toHaveText('This browser can’t play either of this camera’s streams');
    await expect(screen.locator('.message .detail')).toHaveText(
      /^Main stream: AVC \d+×\d+, this browser’s decoder failed on its first picture\. Sub stream: AVC \d+×\d+, this browser’s decoder failed on its first picture\.$/);
    await expect(both.locator('[data-stream-note]')).toHaveCount(0);
    await shot(both, browserName, 'cannot-play-either');
    await both.goto(`${fixture.origin}/`);
    const tile = both.locator(`a.tile[href$="/camera/${camera.id}"]`);
    await expect(tile.locator('.status')).toHaveAttribute('title', /can’t play.*AVC/i, { timeout: 40_000 });
    // Camera 1 too (HEVC and AVC), once it has tried both.
    await expect(both.locator('a.tile .status[title*="can’t play" i]')).toHaveCount(2, { timeout: 40_000 });
    await shot(both, browserName, 'cannot-play-either-grid');
    await checkBoth('both fail');
  });

  test('main offline and sub failing on its first keys is the plain failure, saying each, not Connecting', async ({ context, page }) => {
    test.setTimeout(120_000);
    const check = await open(context, page);
    const camera = fixture.cameras[1];
    await rewriteHealth(page, camera.id, (streams) => { streams.main.state = 'offline'; });
    await page.addInitScript(() => { (window as Window & { swTestFailKeys?: string[] }).swTestFailKeys = ['sub']; });
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    const screen = page.locator('[data-camera-screen]');
    await expect(screen).toHaveAttribute('data-state', 'unplayable', { timeout: 40_000 });
    await expect(screen.locator('.message .headline')).toHaveText('The main stream is offline, and this browser can’t play the sub stream');
    await expect(screen.locator('.message .detail')).toHaveText(
      /^Main stream: AVC \d+×\d+, offline\. Sub stream: AVC \d+×\d+, this browser’s decoder failed on its first picture\.$/);
    await expect(screen).not.toContainText('Connecting');
    // No lane for the offline stream, at any time.
    await page.waitForTimeout(3_000);
    const census = await page.evaluate(() => (window as Window & { swMediaCensus?: () => { lanes: { camera: string; stream: string }[] } | null }).swMediaCensus?.() ?? null);
    expect(census?.lanes.filter((lane) => lane.camera === camera.id && lane.stream === 'main') ?? []).toEqual([]);
    await check('main offline, sub failing');
  });

  test('at 440×760 stepped down to sub, ⋯ Stream item carries the stream state in its accessible name and opens the note with focus', async ({ browser }) => {
    test.setTimeout(150_000);
    // 3× DPR (iPhone Pro Max) requests the main stream so late pictures trigger step-down to sub.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 440, height: 760 }, deviceScaleFactor: 3 });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const check = await watch(page);
      await page.addInitScript(() => { (window as Window & { swDiagnostics?: boolean; swTestLate?: number }).swDiagnostics = true; (window as Window & { swTestLate?: number }).swTestLate = 0.14; });
      await page.goto(`${fixture.origin}/camera/${fixture.cameras[1].id}?panel=1`);
      await expect.poll(async () => (await readout(page))?.stats?.note?.kind ?? null, { timeout: 40_000 }).toBe('stepped-down');
      await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-phone-portrait', 'true');

      const more = page.locator('[data-more]');
      await more.click();
      const item = page.locator('[data-more-stream]');
      await expect(item).toBeVisible();
      await expect(item).toHaveAttribute('aria-label', /^Stream · (SD|HD|4K), Showing the sub stream: the (4K|HD|SD|main) stream fell behind$/);
      await expect.poll(() => item.evaluate((element) => getComputedStyle(element).color)).toBe(AMBER);

      await item.click();
      const note = page.locator('[data-stream-note="stepped-down"]');
      await expect(note).toBeVisible();
      await expect(note.locator('[data-stream-note-action="try-main"]')).toBeFocused();
      await note.locator('[data-stream-note-action="keep-sub"]').click();
      await expect(note).toHaveCount(0);
      await expect(more).toBeFocused();

      await more.click();
      await expect(item).toHaveAttribute('aria-label', /^Stream · (SD|HD|4K), Kept on the sub stream for this view$/);
      await expect.poll(() => item.evaluate((element) => getComputedStyle(element).color)).not.toBe(AMBER);
      await page.keyboard.press('Escape');
      await check('phone portrait stepped down');
    } finally {
      await context.close();
    }
  });

  test('at 440×760 codec fallback auto-opens the dialog with focus inside, Esc closes only the dialog, and focus returns to ⋯', async ({ browser }) => {
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 440, height: 760 }, deviceScaleFactor: 3 });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const check = await watch(page);
      const camera = fixture.cameras[0];
      await page.addInitScript(() => {
        (window as Window & { swDiagnostics?: boolean; swTestRefuseCodecs?: string[] }).swDiagnostics = true;
        (window as Window & { swTestRefuseCodecs?: string[] }).swTestRefuseCodecs = ['hevc'];
      });
      await page.goto(`${fixture.origin}/camera/${camera.id}?panel=1`);
      const screen = page.locator('[data-camera-screen]');
      await expect(screen).toHaveAttribute('data-phone-portrait', 'true');
      const note = page.locator('[data-stream-note="codec"]');
      await expect(note).toBeVisible({ timeout: 40_000 });
      // Auto-opened modal dialog must move focus inside it.
      await expect(note.locator('[data-stream-note-action="use-other"]')).toBeFocused();
      // Esc closes only the dialog, keeping the camera screen and timeline panel up, and returns focus to ⋯.
      await page.keyboard.press('Escape');
      await expect(note).toHaveCount(0);
      await expect(screen).toHaveAttribute('data-panel', 'up');
      await expect(page).toHaveURL(new RegExp(`/camera/${camera.id}`));
      const more = page.locator('[data-more]');
      await expect(more).toBeFocused();

      // The ⋯ item carries the codec reason in its accessible name and reopens the dialog cleanly.
      await more.click();
      const item = page.locator('[data-more-stream]');
      await expect(item).toHaveAttribute('aria-label', /^Stream · (SD|HD|4K), This browser can’t play HEVC$/);
      await item.click();
      await expect(note).toBeVisible();
      await expect(note.locator('[data-stream-note-action="use-other"]')).toBeFocused();
      await note.locator('[data-stream-note-action="use-other"]').click();
      await expect(note).toHaveCount(0);
      await expect(more).toBeFocused();
      await check('phone portrait codec fallback');
    } finally {
      await context.close();
    }
  });
});
