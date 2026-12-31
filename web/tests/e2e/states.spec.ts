import { mkdir, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type BrowserContext, type Cookie, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

// The whole application's states, each brought about the way it happens: the
// server stopped and started again, a request held or answered with an error by Playwright's routing, the event
// socket's health rewritten on its way to the page. Every context goes through useLoopbackApp before its first page,
// so nothing outside 127.0.0.1 is contacted. Screenshots go to web/test-results/shots/p11 (Chrome only), with
// every tile's picture replaced by a generated test picture: never a camera's video.

const SHOTS = join(root, 'web/test-results/shots/p11');

type Watched = { errors: string[]; check: (where: string) => Promise<void> };

/**
 * Page errors and content-policy violations, from before the first page load. The console is not read: with the
 * server stopped, the browser logs every failed request and socket, which is what these tests do on purpose.
 */
async function watch(page: Page): Promise<Watched> {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as Window & { swDiagnostics?: boolean; __cspViolations?: string[]; __seen?: Record<string, number> };
    w.swDiagnostics = true;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    // When each of the link's marks first appeared, by the page's own clock (the reconnecting line, the banner).
    const seen: Record<string, number> = {};
    w.__seen = seen;
    new MutationObserver(() => {
      for (const name of ['data-link-line', 'data-link-banner']) {
        if (seen[name] === undefined && document.querySelector(`[${name}]`)) seen[name] = performance.now();
      }
    }).observe(document, { subtree: true, childList: true });
  });
  return {
    errors,
    check: async (where: string) => {
      const violations = await page.evaluate(() => (window as Window & { __cspViolations?: string[] }).__cspViolations ?? []);
      expect({ violations, errors }, where).toEqual({ violations: [], errors: [] });
    },
  };
}

/** Waits until every tile has drawn its first picture. */
async function picturesUp(page: Page, count: number) {
  await expect.poll(() => page.evaluate(() => Object.values(
    (window as Window & { swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> } }).swGridPictures?.().cameras ?? {},
  ).filter((camera) => camera.pictured).length), { timeout: 40_000 }).toBe(count);
}

/**
 * Covers every tile's picture with a generated test picture (a grey and copper checkerboard, numbered), in the same
 * place and with the same classes as the real canvas, so the tile's own dimming applies to it. For screenshots only.
 */
async function testPictures(page: Page) {
  await page.evaluate(() => {
    for (const frame of document.querySelectorAll<HTMLElement>('a.tile .frame')) {
      frame.style.background = '#000';
      frame.style.animation = 'none';
      const real = frame.querySelector<HTMLCanvasElement>('canvas:not([data-test-picture])');
      if (!real) continue;
      real.style.visibility = 'hidden';
      let picture = frame.querySelector<HTMLCanvasElement>('canvas[data-test-picture]');
      if (!picture) {
        picture = document.createElement('canvas');
        picture.dataset.testPicture = '';
        frame.append(picture);
      }
      picture.className = real.className;
      const [left, top, width, height] = frame.dataset.picture!.split(' ').map(Number);
      Object.assign(picture.style, { left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px` });
      picture.style.position = 'absolute';
      picture.style.opacity = '1';
      picture.width = Math.round(width * devicePixelRatio);
      picture.height = Math.round(height * devicePixelRatio);
      const context = picture.getContext('2d')!;
      const cell = picture.width / 16, row = picture.height / 9;
      for (let y = 0; y < 9; y++) {
        for (let x = 0; x < 16; x++) {
          const even = (x + y) % 2 === 0;
          context.fillStyle = y === 0 || y === 8 ? (even ? '#8a5a35' : '#6b4429') : even ? '#4a5a6e' : '#3a4757';
          context.fillRect(x * cell, y * row, cell + 1, row + 1);
        }
      }
      context.fillStyle = 'rgba(255, 255, 255, 0.85)';
      context.font = `600 ${Math.max(8, cell * 0.34)}px system-ui, sans-serif`;
      context.textAlign = 'center';
      context.textBaseline = 'middle';
      for (let y = 0; y < 9; y++) for (let x = 0; x < 16; x++) context.fillText(String(y * 16 + x + 1), (x + 0.5) * cell, (y + 0.5) * row);
    }
  });
}

async function shot(page: Page, browserName: string, name: string) {
  if (browserName !== 'chromium') return;
  await mkdir(SHOTS, { recursive: true });
  await page.mouse.move(1, 1);
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
}

const tiles = (page: Page) => page.locator('a.tile');

/** How a tile's last picture is dimmed: without colour, at 45% over black. */
const dimming = (tile: Locator) => tile.locator('canvas.shown').first().evaluate((canvas) => {
  const { filter, opacity } = getComputedStyle(canvas);
  return { filter, opacity };
});

test.describe('the whole application', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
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

  test('loading the app: the brand on black while the session and /info are read, then the grid’s tiles with their names', async ({ context, page }) => {
    const watched = await open(context, page);
    // Both of the start's reads held; /session let go first, /info a second later.
    const hold = () => {
      let release!: () => void;
      const held = new Promise<void>((done) => { release = done; });
      return { held, release };
    };
    const session = hold(), info = hold();
    let infoAsked = false;
    await page.route('**/v0/session', async (route) => {
      await session.held;
      await route.fallback();
    });
    await page.route('**/v0/info', async (route) => {
      infoAsked = true;
      await info.held;
      await route.fallback();
    });
    await page.goto(fixture.origin + '/');
    const brand = page.locator('.boot[aria-busy="true"]');
    await expect(brand).toBeVisible();
    await expect(brand).toHaveText('Spywake');
    expect(await brand.evaluate((element) => getComputedStyle(element).backgroundColor)).toBe('rgb(0, 0, 0)');
    await expect(tiles(page)).toHaveCount(0);
    session.release();
    await expect.poll(() => infoAsked).toBe(true);
    await page.waitForTimeout(1_000);
    await expect(brand).toBeVisible();
    await expect(tiles(page)).toHaveCount(0);
    info.release();
    await expect(tiles(page)).toHaveCount(2);
    await expect(tiles(page).locator('.name')).toHaveText(fixture.cameras.map((camera) => camera.name));
    await expect(brand).toHaveCount(0);
    await picturesUp(page, 2);
    await watched.check('after loading');
  });

  test('out of reach at start: it says when it tries again, tries by itself and on Retry now, and opens the grid once the server answers', async ({ context, page }) => {
    const watched = await open(context, page);
    let sessions = 0;
    let reachable = false;
    await page.route('**/v0/session', async (route) => {
      sessions++;
      if (reachable) return route.fallback();
      await route.abort('connectionrefused');
    });
    await page.goto(fixture.origin + '/');
    const screen = page.locator('main[data-screen="unreachable"]');
    await expect(screen.locator('b')).toHaveText('Can’t reach the server.');
    await expect(screen.locator('[data-unreachable-retry]')).toHaveText(/^Trying again( in \d+ s\.|…)$/);
    // By itself: one more read once the second has run out.
    await expect.poll(() => sessions, { timeout: 5_000 }).toBeGreaterThanOrEqual(2);
    await expect(screen.locator('[data-unreachable-retry]')).toHaveText(/^Trying again( in \d+ s\.|…)$/);
    const before = sessions;
    await screen.getByRole('button', { name: 'Retry now' }).click();
    await expect.poll(() => sessions, { timeout: 900 }).toBeGreaterThan(before);
    // Retry now starts the wait again from 1 s, spread by up to a fifth either way.
    await expect(screen.locator('[data-unreachable-retry]')).toHaveText(/^Trying again in [12] s\.$/);
    reachable = true;
    await screen.getByRole('button', { name: 'Retry now' }).click();
    await expect(tiles(page)).toHaveCount(2);
    await picturesUp(page, 2);
    await watched.check('after the server answered');
  });

  test('the server going away in use: Reconnecting… and the line for 3 s, then the banner, Offline and grey tiles with their age; Retry now tries at once; back in reach it all goes', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const watched = await open(context, page);
    let eventSockets = 0;
    page.on('websocket', (socket) => { if (socket.url().includes('/v0/events')) eventSockets++; });
    await page.goto(fixture.origin + '/');
    await picturesUp(page, 2);
    await expect(page.locator('[data-link-pill]')).toHaveCount(0);
    await expect(tiles(page).first()).toHaveAttribute('data-tone', 'live', { timeout: 20_000 });

    try {
      await fixture.stopServer();
      // Reconnecting first: the pill and the thin amber line, no banner, pictures held.
      await expect(page.locator('[data-link-pill="reconnecting"]')).toHaveText('Reconnecting…');
      await expect(page.locator('[data-link-line]')).toBeVisible();
      await expect(page.locator('[data-link-banner]')).toHaveCount(0);
      await expect(tiles(page).first()).not.toHaveAttribute('data-stale', '');
      // "Live" is said only while the server is there.
      await expect(page.locator('.grid-live')).toHaveCount(0);

      // Out of reach from 3 s after the drop: the banner, the pill, every tile's last picture dimmed and grey with its age.
      const banner = page.locator('[data-link-banner]');
      await expect(banner).toBeVisible({ timeout: 8_000 });
      const seen = await page.evaluate(() => (window as Window & { __seen?: Record<string, number> }).__seen!);
      expect(seen['data-link-banner'] - seen['data-link-line']).toBeGreaterThanOrEqual(2_900);
      await expect(banner.locator('b')).toHaveText('Can’t reach the server.');
      await expect(banner.locator('[data-link-retry]')).toHaveText(/^Trying again in \d+ s\.$|^Trying again…$/);
      await expect(page.locator('[data-link-line]')).toHaveCount(0);
      await expect(page.locator('[data-link-pill="offline"]')).toHaveText('Offline');
      await expect(page.locator('.grid-live, [data-readout-totals]')).toHaveCount(0);
      await expect(tiles(page).and(page.locator('[data-stale]'))).toHaveCount(2);
      for (const tile of await tiles(page).all()) {
        await expect(tile.locator('.status')).toHaveAttribute('title', /Last picture \d+s ago$/);
        await expect(tile).toHaveAccessibleName(/, Can’t reach the server\. Last picture \d+s ago$/);
        // Its age in words at the bottom left, and no chip: what the camera is doing is not known.
        await expect(tile.locator('.status .detail')).toBeVisible();
        await expect(tile.locator('.status .detail')).toHaveText(/^Last picture \d+s ago$/);
        await expect(tile.locator('.state-chip')).toHaveCount(0);
        expect(await dimming(tile)).toEqual({ filter: 'grayscale(1)', opacity: '0.45' });
      }
      // The age counts up.
      const first = await tiles(page).first().locator('.status').getAttribute('title');
      await expect(tiles(page).first().locator('.status')).not.toHaveAttribute('title', first!, { timeout: 3_000 });

      // Retry now: the event socket is tried at once.
      // The pill, in Live's place, never meets the settings or the tabs beside it.
      for (const width of [800, 860, 1000, 1280]) {
        await page.setViewportSize({ width, height: 800 });
        await expect.poll(() => page.evaluate(() => {
          const right = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
          return right('header.topbar a.settings-link').right <= right('[data-link-pill]').left
            && right('[data-link-pill]').right <= right('header.topbar nav > a.tab').left && right('header.topbar nav').right <= right('header.topbar .bar-tools').left;
        }), { message: `${width} px`, timeout: 2_000 }).toBe(true);
      }
      await page.setViewportSize({ width: 1280, height: 800 });
      const before = eventSockets;
      await banner.getByRole('button', { name: 'Retry now' }).click();
      await expect.poll(() => eventSockets, { timeout: 3_000 }).toBeGreaterThan(before);

      await testPictures(page);
      await shot(page, browserName, 'cant-reach-the-server');
    } finally {
      await fixture.startServer();
    }
    await expect(page.locator('[data-link-banner]')).toHaveCount(0, { timeout: 40_000 });
    await page.goto(fixture.origin + '/');
    await picturesUp(page, 2);
    await expect(page.locator('[data-link-pill]')).toHaveCount(0);
    await expect(tiles(page).and(page.locator('[data-stale]'))).toHaveCount(0);
    await expect(page.locator('.grid-live')).toHaveText('Live');
    await watched.check('after the server came back');
  });

  test('only the event socket refused while /info answers and the pictures play: Reconnecting, never the banner', async ({ context, page }) => {
    test.setTimeout(90_000);
    const watched = await open(context, page);
    // The event socket passes through until the test drops it; from then every new one is closed as it opens. /info
    // and the media sockets are left alone.
    let closedAt: number | null = null;
    const passing: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (closedAt === null) {
        ws.connectToServer();
        passing.push(ws);
      } else void ws.close({ code: 1011, reason: 'Test: refused' });
    });
    const infoAnswers: number[] = [];
    page.on('response', (response) => { if (response.url().endsWith('/v0/info') && response.status() === 200) infoAnswers.push(Date.now()); });
    await page.goto(fixture.origin + '/');
    await picturesUp(page, 2);
    closedAt = Date.now();
    for (const ws of passing) await ws.close({ code: 1011, reason: 'Test: dropped' });
    await expect(page.locator('[data-link-pill="reconnecting"]')).toHaveText('Reconnecting…', { timeout: 20_000 });
    // The session's check, 3 s after the drop, has been answered, and a later round's too.
    await expect.poll(() => closedAt !== null && infoAnswers.filter((at) => at >= closedAt! + 2_900).length, { timeout: 30_000 }).toBeGreaterThanOrEqual(2);
    await expect(page.locator('[data-link-banner]')).toHaveCount(0);
    await expect(page.locator('[data-link-pill="offline"]')).toHaveCount(0);
    await expect(page.locator('[data-link-pill="reconnecting"]')).toBeVisible();
    await expect(tiles(page).and(page.locator('[data-stale]'))).toHaveCount(0);
    await watched.check('event socket refused');
  });

  test('on the camera view the banner shows below the overlay’s row, with no pill; back in reach it goes without a reload', async ({ context, page }) => {
    test.setTimeout(150_000);
    const watched = await open(context, page);
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0].id}`);
    await expect.poll(() => page.evaluate(() =>
      (window as Window & { swCameraPicture?: () => { pictured: boolean } }).swCameraPicture?.().pictured ?? false), { timeout: 30_000 }).toBe(true);
    try {
      await fixture.stopServer();
      await expect(page.locator('[data-link-line]')).toBeVisible();
      const banner = page.locator('[data-link-banner]');
      await expect(banner).toBeVisible({ timeout: 8_000 });
      await expect(banner.locator('b')).toHaveText('Can’t reach the server.');
      // The camera view has no header, so no pill; the banner sits clear of the overlay's top row.
      await expect(page.locator('[data-link-pill]')).toHaveCount(0);
      expect((await banner.boundingBox())!.y).toBeGreaterThanOrEqual(56);
    } finally {
      await fixture.startServer();
    }
    await expect(page.locator('[data-link-banner]')).toHaveCount(0, { timeout: 40_000 });
    await expect(page.locator('[data-link-line]')).toHaveCount(0);
    await watched.check('after the server came back');
  });

  test('a camera whose source stops: Stalled, then offline as the server says it, from 10 s, over its last picture, dimmed, with its age and why; its recorded footage still plays; back live when the source returns', async ({ context, page, browserName }) => {
    test.setTimeout(240_000);
    const watched = await open(context, page);
    // A source of its own, stopped and started again on the same port: no other camera is touched.
    let source = await fixture.separateSource();
    const camera = await fixture.addCamera('Camera 3', source.endpoints);
    const S = 1_000_000;
    try {
      await page.goto(fixture.origin + '/');
      const tile = page.locator(`a.tile[data-camera="${camera.id}"]`);
      await expect(tile).toHaveAttribute('data-tone', 'live', { timeout: 40_000 });
      await picturesUp(page, 3);
      // Some of its footage recorded, so there is something to play back while it is offline.
      const recorded = async () => {
        const now = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
        const items = (await fixture.api<{ items: { start_us: number; end_us: number }[] }>('GET',
          `/cameras/${camera.id}/coverage?stream=main&start_us=${now - 600 * S}&end_us=${now + 10 * S}`)).value.items;
        return items.filter((range) => range.end_us - range.start_us >= 4 * S);
      };
      await expect.poll(async () => (await recorded()).length, { timeout: 60_000 }).toBeGreaterThan(0);

      const stoppedAt = Date.now();
      await source.stop();
      // Stalled first, the picture held and undimmed.
      await expect(tile).toHaveAttribute('data-tone', 'slow', { timeout: 20_000 });
      await expect(tile.locator('.status')).toHaveAttribute('title', /^Stalled for \d+s$/);
      await expect(tile).not.toHaveClass(/\bdim\b/);
      // From 10 s after the last picture: offline, its last picture dimmed, with how long it has had none.
      await expect(tile).toHaveAttribute('data-tone', 'bad', { timeout: 20_000 });
      expect(Date.now() - stoppedAt).toBeGreaterThanOrEqual(9_000);
      // Because the server says so (capability health.offline), with why: the source's port is closed, so
      // each reconnect is refused.
      expect((await fixture.api<{ capabilities: string[] }>('GET', '/info')).value.capabilities).toContain('health.offline');
      const main = (await fixture.api<{ value: { streams: { main: { state: string; offline_reason: string | null } } } }>('GET',
        `/cameras/${camera.id}/health`)).value.value.streams.main;
      expect([main.state, main.offline_reason]).toEqual(['offline', 'refused']);
      await expect(tile).toHaveClass(/\bdim\b/);
      const mark = tile.locator('.status.tone-bad');
      await expect(mark).toBeVisible();
      const age = Number(/No picture for (\d+)s/.exec((await mark.getAttribute('title'))!)![1]);
      expect(Math.abs(age - (Date.now() - stoppedAt) / 1000)).toBeLessThanOrEqual(3);
      await expect(tile).toHaveAccessibleName(/^Camera 3, Offline\. No picture for \d+s, last \d{1,2}:\d{2}\. Connection refused/);
      const held = tile.locator('canvas.shown');
      await expect(held).toHaveCount(1);
      expect(await dimming(tile)).toEqual({ filter: 'grayscale(1)', opacity: '0.45' });
      // In words at its bottom left: the chip at every width, how long from 240 px, and since when and why from 320 px.
      const widths: number[] = [];
      for (const [width, height, most] of [[1440, 900, 720], [900, 300, 300], [640, 220, 214]]) {
        await page.setViewportSize({ width, height });
        await expect.poll(async () => (await tile.boundingBox())!.width).toBeLessThanOrEqual(most);
        const wide = (await tile.boundingBox())!.width;
        widths.push(wide);
        await expect(tile.locator('.state-chip')).toHaveText('Offline');
        await expect(tile.locator('.state-chip')).toBeInViewport({ ratio: 1 });
        await expect(tile.locator('.status .detail')).toHaveText(/^No picture for (\d+s|\d+m( \d+s)?)/);
        await expect(tile.locator('.status .detail')).toBeVisible({ visible: wide >= 240 });
        await expect(tile.locator('.status .more')).toHaveText(/last \d{1,2}:\d{2}.* · Connection refused$/);
        await expect(tile.locator('.status .more')).toBeVisible({ visible: wide >= 320 });
        const [chip, name, all] = [(await tile.locator('.state-chip').boundingBox())!, (await tile.locator('.name').boundingBox())!, (await tile.boundingBox())!];
        expect(chip.x - all.x).toBeLessThanOrEqual(10);
        expect(chip.y).toBeGreaterThanOrEqual(all.y);
        expect(chip.y + chip.height).toBeLessThanOrEqual(name.y + 1);
      }
      expect([widths[0] >= 320, widths[1] >= 240 && widths[1] < 320, widths[2] < 240], `tile widths ${widths}`).toEqual([true, true, true]);
      await page.setViewportSize({ width: 1440, height: 900 });
      // On a low tile the words stay under its top row, where the class, the number and Arrange's buttons are.
      for (const [width, height] of [[320, 135], [240, 101], [320, 88], [160, 90], [160, 67]]) {
        const over = await tile.evaluate((element, [width, height]) => {
          const was = [element.style.width, element.style.height];
          [element.style.width, element.style.height] = [`${width}px`, `${height}px`];
          const top = element.getBoundingClientRect().top;
          const words = [...element.querySelectorAll('.state-chip, .detail, .name')].map((part) => part.getBoundingClientRect()).filter((box) => box.height > 0);
          [element.style.width, element.style.height] = was;
          return { shown: words.length, highest: Math.min(...words.map((box) => box.top - top)), wide: Math.max(...words.map((box) => box.width)) };
        }, [width, height]);
        expect(over.shown, `${width} × ${height}`).toBeGreaterThanOrEqual(2);
        expect(over.highest, `${width} × ${height}`).toBeGreaterThanOrEqual(26);
        expect(over.wide, `${width} × ${height}`).toBeLessThan(width);
      }
      // While arranging, the tile's buttons have the room to themselves.
      await page.keyboard.press('a');
      await expect(tile.locator('.name')).toBeVisible();
      await expect(tile.locator('.status')).toHaveCount(0);
      await page.keyboard.press('Escape');
      await expect(tile.locator('.state-chip')).toBeVisible();
      // The other cameras are live and undimmed.
      for (const other of fixture.cameras.slice(0, 2)) {
        const otherTile = page.locator(`a.tile[data-camera="${other.id}"]`);
        await expect(otherTile).toHaveAttribute('data-tone', 'live');
        await expect(otherTile).not.toHaveClass(/\bdim\b/);
        // A healthy tile has no mark; a screen reader hears that it is live.
        await expect(otherTile.locator('.status')).toHaveCount(0);
        await expect(otherTile).toHaveAccessibleName(`${other.name}, Live`);
      }
      await testPictures(page);
      await shot(page, browserName, 'a-camera-offline');

      // The camera view says the same.
      await page.goto(`${fixture.origin}/camera/${camera.id}`);
      const message = page.locator('.message');
      await expect(message.locator('.headline')).toHaveText('Offline · reconnecting', { timeout: 20_000 });
      await expect(message.locator('.headline')).toHaveClass(/tone-bad/);
      await expect(message.locator('.detail')).toHaveText(/^No picture since \d{1,2}:\d{2}.* \(\d+s\)\. The camera refused the connection\.$/);
      // Its recorded footage plays meanwhile. (This fixture has no analysis.v1: the Events screen's "Analysis
      // unavailable", so this is also that row's "recorded footage still plays".)
      expect((await fixture.api<{ capabilities: string[] }>('GET', '/info')).value.capabilities).not.toContain('analysis.v1');
      const range = (await recorded()).at(-1)!;
      const t = range.start_us + S;
      await page.goto(`${fixture.origin}/camera/${camera.id}?t=${t}`);
      const screen = page.locator('[data-camera-screen]');
      await expect(screen).toHaveAttribute('data-playback', /^(paused|playing)$/, { timeout: 30_000 });
      await expect.poll(() => screen.evaluate((element) => Number(element.getAttribute('data-picture-us') || NaN)), { timeout: 30_000 })
        .toBeGreaterThan(t - 2 * S);

      // The source comes back on its port: the camera is live again, undimmed, drawing.
      source = await fixture.separateSource(source.port);
      await page.goto(fixture.origin + '/');
      await expect(tile).toHaveAttribute('data-tone', 'live', { timeout: 90_000 });
      await expect(tile).not.toHaveClass(/\bdim\b/);
      await picturesUp(page, 3);
      expect(await tile.locator('canvas.shown').evaluate((canvas) => getComputedStyle(canvas).filter)).toBe('none');
      await watched.check('a camera offline and back');
    } finally {
      await fixture.removeCamera(fixture.cameras.indexOf(camera));
      await source.stop();
    }
  });

  test('signed out while using it: the sheet over the dimmed grid, with no pictures and no link banner', async ({ context, page, browserName }) => {
    const watched = await open(context, page);
    // A session of its own, so ending it leaves the other tests' cookie alone.
    await context.clearCookies();
    await context.addCookies([await fixture.sessionCookie()]);
    await page.goto(fixture.origin + '/');
    await picturesUp(page, 2);
    const devices = await fixture.api<{ items: { id: string; value: { name: string } }[] }>('GET', '/devices');
    for (const device of devices.value.items.filter((item) => item.value.name === 'Browser test')) {
      await fixture.api('DELETE', '/devices/' + device.id);
    }
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(sheet).toBeVisible();
    await expect(page.locator('[data-link-banner], [data-link-line], [data-link-pill]')).toHaveCount(0);
    await shot(page, browserName, 'signed-out-while-using-it');
    await watched.check('signed out');
    admin = await fixture.sessionCookie();
  });

  test('signed out with the camera list open, the list closes and the camera’s name stays', async ({ context, page }) => {
    // The shared session, ended here and redeemed again at the end: one redemption, as the server allows five a minute
    // and the test before spends two.
    const watched = await open(context, page);
    const camera = fixture.cameras[0];
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    const button = page.locator('[data-switcher-button]');
    await expect(button).toHaveText(camera.name, { timeout: 20_000 });
    await button.click();
    await expect(page.locator('[data-switcher]')).toBeVisible();
    const devices = await fixture.api<{ items: { id: string; value: { name: string } }[] }>('GET', '/devices');
    for (const device of devices.value.items.filter((item) => item.value.name === 'Browser test')) {
      await fixture.api('DELETE', '/devices/' + device.id);
    }
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await expect(page.getByRole('dialog', { name: 'You’ve been signed out' })).toBeVisible();
    await expect(page.locator('[data-switcher], [data-switcher-layer]')).toHaveCount(0);
    await expect(button).toHaveText(camera.name);
    await expect(button).toHaveAttribute('aria-expanded', 'false');
    await watched.check('signed out with the camera list open');
    admin = await fixture.sessionCookie();
  });

  test('the fixture starts its server only when none runs, and keeps hold of the one that does', async () => {
    test.setTimeout(90_000);
    // Twice while it runs: both refused, and the running server is still the fixture's, so stopping it stops what
    // answers on the port.
    await expect(fixture.startServer()).rejects.toThrow(/still running/);
    await expect(fixture.startServer()).rejects.toThrow(/still running/);
    await fixture.stopServer();
    await expect(fixture.api('GET', '/info')).rejects.toThrow();
    await fixture.startServer();
    expect((await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us).toBeGreaterThan(0);
  });
});

test.describe('the fixture’s teardown', () => {
  test('close() during a pending start waits for it and stops what it started; a second start meanwhile is refused', async () => {
    test.setTimeout(180_000);
    const own = await RecorderFixture.start(1, 'h264');
    try {
      await own.stopServer();
      // A start under way: its child is spawned and the fixture waits for it to answer.
      const starting = own.startServer();
      const second = own.startServer();
      await expect(second).rejects.toThrow(/starting|still running/);
      // A separate source asked for too, its port and folder still being set up.
      const source = own.separateSource();
      await own.close();
      await Promise.allSettled([starting, source]);
      // Nothing it started is left running, and nothing starts after.
      await new Promise((done) => setTimeout(done, 1_500));
      expect(own.runningChildren()).toEqual([]);
    } finally {
      // Whatever the fixture left running is its own children: stopped by their handles.
      for (const child of own.runningChildren()) child.kill('SIGKILL');
      await own.close().catch(() => {});
    }
  });
});

test.describe('the Events screen', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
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

  const list = (page: Page) => page.locator('[data-events-browser]');

  test('no events yet: the list says so in the design’s words, with nothing else to do', async ({ context, page, browserName }) => {
    const watched = await open(context, page);
    await page.goto(`${fixture.origin}/events`);
    const empty = list(page).locator('[data-events-empty="no-events"]');
    await expect(empty).toHaveText('No events yet. Events appear when a camera sees a person, a vehicle or an animal. Recording runs either way.', { timeout: 20_000 });
    await expect(list(page).locator('[data-events-failing], [data-events-retry]')).toHaveCount(0);
    await shot(page, browserName, 'events-empty');
    await watched.check('no events yet');
  });

  test('a failed load: the server’s errors say so and keep trying; Retry now asks at once, and the list comes when the server answers', async ({ context, page, browserName }) => {
    const watched = await open(context, page);
    let failing = true;
    let asked = 0;
    await page.route('**/v0/incidents?*', async (route) => {
      asked++;
      if (!failing) return route.fallback();
      await route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ code: 'internal', message: 'Not now' }) });
    });
    await page.goto(`${fixture.origin}/events`);
    const note = list(page).locator('[data-events-failing]');
    await expect(note.locator('p')).toHaveText('The server couldn’t send the events. Trying again…', { timeout: 20_000 });
    await expect(list(page).locator('[data-events-empty]')).toHaveCount(0);
    await shot(page, browserName, 'events-failed-load');
    const before = asked;
    failing = false;
    await note.getByRole('button', { name: 'Retry now' }).click();
    await expect.poll(() => asked, { timeout: 2_000 }).toBeGreaterThan(before);
    await expect(note).toHaveCount(0);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('a failed load');
  });

  test('a refused next page keeps the rows shown, from the refusal through Try again', async ({ context, page }) => {
    const watched = await open(context, page);
    // One row on today's first page with a cursor for more, made up from the API's fixture (this server has no
    // incidents): the second page is refused, then given once Try again asks for it.
    const fixturePage = JSON.parse(await readFile(join(root, 'crates/sw-api/fixtures/incidents-page.json'), 'utf8')) as { items: Record<string, unknown>[] };
    const nowUs = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    const row = { ...fixturePage.items[0], id: '00000000-0000-4000-8000-0000000000a1', camera_id: fixture.cameras[0].id,
      start_us: nowUs - 60_000_000, end_us: nowUs - 40_000_000, activity_start_us: nowUs - 58_000_000, activity_end_us: nowUs - 45_000_000,
      track_ids: [], zone_ids: [], snapshot: null };
    let refusing = true;
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    const asked: string[] = [];
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (url.searchParams.get('kinds') !== 'camera,left_object,object,object_removed' || url.searchParams.get('order') !== 'desc') return route.fallback();
      const cursor = url.searchParams.get('cursor');
      asked.push(cursor ?? '');
      if (!cursor) return route.fulfill({ json: { items: [row], next_cursor: 'c1' } });
      if (refusing) return route.fulfill({ status: 400, json: { code: 'invalid', message: 'No' } });
      await held;
      await route.fulfill({ json: { items: [], next_cursor: null } });
    });
    await page.goto(`${fixture.origin}/events`);
    const rows = list(page).locator('[data-event-row]');
    const more = list(page).locator('[data-events-error]');
    await expect(more).toContainText('Some events could not be loaded.', { timeout: 20_000 });
    await expect(rows).toHaveCount(1);
    await expect(list(page).locator('[data-events-empty]')).toHaveCount(0);
    refusing = false;
    await more.getByRole('button', { name: 'Try again' }).click();
    // The same cursor, asked for again in place, with the row still shown while it is out.
    await expect.poll(() => asked.filter((cursor) => cursor === 'c1').length).toBe(2);
    await expect(rows).toHaveCount(1);
    release();
    await expect(list(page).locator('[data-events-end]')).toBeVisible();
    await expect(rows).toHaveCount(1);
    await expect(more).toHaveCount(0);
    await watched.check('a refused next page');
  });

  test('a refused reload keeps the whole list: two days, a mirror reset, the newer day’s second page refused, every row kept through Try again', async ({ context, page }) => {
    const watched = await open(context, page);
    const fixturePage = JSON.parse(await readFile(join(root, 'crates/sw-api/fixtures/incidents-page.json'), 'utf8')) as { items: Record<string, unknown>[] };
    const nowUs = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    const row = (n: number, camera: number, start: number) => ({ ...fixturePage.items[0], id: `00000000-0000-4000-8000-0000000003${String(n).padStart(2, '0')}`,
      camera_id: fixture.cameras[camera].id, start_us: start, end_us: start + 10_000_000, activity_start_us: start,
      activity_end_us: start + 8_000_000, track_ids: [], zone_ids: [], snapshot: null });
    let todayStart = 0;
    let reset = false;
    let refusing = true;
    const asked: string[] = [];
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (!listRequest(url)) return route.fallback();
      const start = Number(url.searchParams.get('start_us'));
      const end = Number(url.searchParams.get('end_us'));
      const cursor = url.searchParams.get('cursor');
      if (start <= nowUs && nowUs < end) {
        todayStart = start;
        asked.push(cursor ?? '');
        const a = row(1, 0, start + Math.floor((nowUs - start) * 0.6));
        const b = row(2, 1, start + Math.floor((nowUs - start) * 0.3));
        if (!cursor) return route.fulfill({ json: { items: [a], next_cursor: reset ? 'r1' : 'c1' } });
        if (cursor === 'r1' && refusing) return route.fulfill({ status: 400, json: { code: 'invalid', message: 'No' } });
        return route.fulfill({ json: { items: [b], next_cursor: null } });
      }
      if (todayStart && end === todayStart) {
        return route.fulfill({ json: { items: [row(3, 0, start + 20 * 3_600_000_000), row(4, 1, start + 10 * 3_600_000_000)], next_cursor: null } });
      }
      return route.fallback();
    });
    // The mirror's event socket, passed through, with a reset the test sends.
    const toPage = new Set<(message: string) => void>();
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      const server = ws.connectToServer();
      server.onMessage((message) => ws.send(message));
      const send = (message: string) => ws.send(message);
      toPage.add(send);
      ws.onClose(() => toPage.delete(send));
    });
    await page.goto(`${fixture.origin}/events?days=all`);
    const ids = [1, 2, 3, 4].map((n) => `00000000-0000-4000-8000-0000000003${String(n).padStart(2, '0')}`);
    const shown = () => list(page).locator('[data-event-row]').evaluateAll((rows) => rows.map((row) => row.getAttribute('data-event-row')));
    await expect.poll(shown, { timeout: 20_000 }).toEqual(ids);
    await expect.poll(() => toPage.size).toBeGreaterThan(0);

    reset = true;
    for (const send of toPage) send(JSON.stringify({ type: 'reset', reason: 'slow_reader' }));
    const more = list(page).locator('[data-events-error]');
    await expect(more).toContainText('Some events could not be loaded.', { timeout: 20_000 });
    expect(asked.filter((cursor) => cursor === 'r1')).toHaveLength(1);
    // Every row of both days is still there, in order.
    expect(await shown()).toEqual(ids);

    refusing = false;
    await more.getByRole('button', { name: 'Try again' }).click();
    await expect.poll(() => asked.filter((cursor) => cursor === 'r1').length).toBe(2);
    await expect(more).toHaveCount(0);
    expect(await shown()).toEqual(ids);
    await expect(list(page).locator('[data-events-end]')).toBeVisible();
    await watched.check('a refused reload');
  });

  test('the events player’s camera view has no name and no camera list', async ({ context, page }) => {
    const watched = await open(context, page);
    // One row of the first camera, made up from the API's fixture (this server has no incidents).
    const fixturePage = JSON.parse(await readFile(join(root, 'crates/sw-api/fixtures/incidents-page.json'), 'utf8')) as { items: Record<string, unknown>[] };
    const nowUs = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    const row = { ...fixturePage.items[0], id: '00000000-0000-4000-8000-0000000000b1', camera_id: fixture.cameras[0].id,
      start_us: nowUs - 30_000_000, end_us: nowUs - 20_000_000, activity_start_us: nowUs - 29_000_000, activity_end_us: nowUs - 21_000_000,
      track_ids: [], zone_ids: [], snapshot: null };
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname !== '/v0/incidents' || url.searchParams.get('kinds') !== 'camera,left_object,object,object_removed' || url.searchParams.get('order') !== 'desc') return route.fallback();
      await route.fulfill({ json: { items: url.searchParams.get('cursor') ? [] : [row], next_cursor: null } });
    });
    await page.goto(`${fixture.origin}/events`);
    await list(page).locator(`[data-event-row="${row.id}"]`).click({ timeout: 20_000 });
    const player = page.locator('[data-events-player] [data-camera-screen]');
    await expect(player).toBeVisible({ timeout: 20_000 });
    await expect(player.locator('header.overlay')).toHaveCount(1);
    await expect(page.locator('[data-switcher-button], [data-switcher]')).toHaveCount(0);
    await expect(player).not.toContainText(fixture.cameras[0].name);
    await watched.check('the events player');
  });

  /** The list's own requests (`kinds=camera,left_object,object,object_removed`, newest first), apart from counts and lookups. */
  const listRequest = (url: URL) => url.pathname === '/v0/incidents' && url.searchParams.get('kinds') === 'camera,left_object,object,object_removed' && url.searchParams.get('order') === 'desc';

  test('after a 429 with Retry-After, Retry now waits out the server’s time, disabled and counting down', async ({ context, page }) => {
    const watched = await open(context, page);
    let busy = true;
    const asked: number[] = [];
    let answeredAt = 0;
    await page.route('**/v0/incidents?*', async (route) => {
      if (!listRequest(new URL(route.request().url()))) return route.fallback();
      asked.push(Date.now());
      if (!busy) return route.fallback();
      busy = false;
      answeredAt = Date.now();
      await route.fulfill({ status: 429, headers: { 'Retry-After': '6' }, json: { code: 'rate_limited', message: 'Busy' } });
    });
    await page.goto(`${fixture.origin}/events`);
    const note = list(page).locator('[data-events-failing]');
    const retry = note.locator('[data-events-retry-now]');
    await expect(retry).toHaveText(/^Retry in [3-6] s$/, { timeout: 20_000 });
    await expect(retry).toBeDisabled();
    const first = await retry.innerText();
    await expect(retry).not.toHaveText(first, { timeout: 2_500 });
    // A click on it (forced: it is disabled) asks nothing.
    await retry.click({ force: true });
    await page.waitForTimeout(500);
    expect(asked).toHaveLength(1);
    // The server's six seconds over, the list asks again by itself, and not before.
    await expect.poll(() => asked.length, { timeout: 15_000 }).toBe(2);
    expect(asked[1] - answeredAt).toBeGreaterThanOrEqual(5_900);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('a 429 with Retry-After');
  });

  test('Retry-After as an HTTP date holds the list the same way', async ({ context, page }) => {
    const watched = await open(context, page);
    let busy = true;
    const asked: number[] = [];
    let until = 0;
    await page.route('**/v0/incidents?*', async (route) => {
      if (!listRequest(new URL(route.request().url()))) return route.fallback();
      asked.push(Date.now());
      if (!busy) return route.fallback();
      busy = false;
      // Seven seconds ahead, to the whole second (an HTTP date has no fractions).
      until = Math.floor((Date.now() + 7_000) / 1_000) * 1_000;
      await route.fulfill({ status: 429, headers: { 'Retry-After': new Date(until).toUTCString() }, json: { code: 'rate_limited', message: 'Busy' } });
    });
    await page.goto(`${fixture.origin}/events`);
    const retry = list(page).locator('[data-events-failing] [data-events-retry-now]');
    await expect(retry).toHaveText(/^Retry in [3-7] s$/, { timeout: 20_000 });
    await expect(retry).toBeDisabled();
    await retry.click({ force: true });
    await expect.poll(() => asked.length, { timeout: 15_000 }).toBe(2);
    // Not before the date, give or take the reply's own trip.
    expect(asked[1]).toBeGreaterThanOrEqual(until - 300);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('Retry-After as an HTTP date');
  });

  test('a 429 on one day and a 404 on the other: Try again asks for the 404 day, and the held day waits, counting down', async ({ context, page }) => {
    const watched = await open(context, page);
    let heldStart: string | null = null;
    let missingStart: string | null = null;
    let heldAt = 0;
    const heldAsked: number[] = [];
    const missingAsked: number[] = [];
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (!listRequest(url)) return route.fallback();
      const start = url.searchParams.get('start_us');
      if (heldStart === null) {
        heldStart = start;
        heldAsked.push(Date.now());
        heldAt = Date.now();
        return route.fulfill({ status: 429, headers: { 'Retry-After': '8' }, json: { code: 'rate_limited', message: 'Busy' } });
      }
      if (start === heldStart) {
        heldAsked.push(Date.now());
        return route.fallback();
      }
      if (missingStart === null) {
        missingStart = start;
        missingAsked.push(Date.now());
        return route.fulfill({ status: 404, json: { code: 'not_found', message: 'No such camera' } });
      }
      if (start === missingStart) missingAsked.push(Date.now());
      return route.fallback();
    });
    // All 30 days, so the two newest days are asked for at once.
    await page.goto(`${fixture.origin}/events?days=all`);
    const error = list(page).locator('[data-events-empty="error"]');
    await expect(error.locator('.big')).toHaveText('Events could not be loaded', { timeout: 20_000 });
    expect(heldAsked).toHaveLength(1);
    await error.getByRole('button', { name: 'Try again' }).click();
    // The 404 day is asked again at once; the held one is not, and its wait counts down.
    await expect.poll(() => missingAsked.length, { timeout: 3_000 }).toBe(2);
    const retry = list(page).locator('[data-events-failing] [data-events-retry-now]');
    await expect(retry).toHaveText(/^Retry in [1-8] s$/);
    await expect(retry).toBeDisabled();
    expect(heldAsked).toHaveLength(1);
    await expect.poll(() => heldAsked.length, { timeout: 15_000 }).toBe(2);
    expect(heldAsked[1] - heldAt).toBeGreaterThanOrEqual(7_900);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('a 429 and a 404 on two days');
  });

  test('leaving Events and coming back before the hold ends: nothing asked before it does, and the countdown is still there', async ({ context, page }) => {
    const watched = await open(context, page);
    let busy = true;
    const asked: number[] = [];
    let heldAt = 0;
    await page.route('**/v0/incidents?*', async (route) => {
      if (!listRequest(new URL(route.request().url()))) return route.fallback();
      asked.push(Date.now());
      if (!busy) return route.fallback();
      busy = false;
      heldAt = Date.now();
      await route.fulfill({ status: 429, headers: { 'Retry-After': '10' }, json: { code: 'rate_limited', message: 'Busy' } });
    });
    await page.goto(`${fixture.origin}/events`);
    const retry = list(page).locator('[data-events-failing] [data-events-retry-now]');
    await expect(retry).toHaveText(/^Retry in \d+ s$/, { timeout: 20_000 });
    await page.locator('a.tab[href="/"]').click();
    await expect(page.locator('a.tile').first()).toBeVisible();
    await page.waitForTimeout(3_000);
    await page.locator('a.tab[data-events-tab]').first().click();
    await expect(retry).toHaveText(/^Retry in [1-7] s$/, { timeout: 3_000 });
    await expect(retry).toBeDisabled();
    expect(asked.filter((at) => at > heldAt + 300)).toEqual([]);
    await expect.poll(() => asked.length, { timeout: 15_000 }).toBeGreaterThan(1);
    expect(asked[1] - heldAt).toBeGreaterThanOrEqual(9_900);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('leaving Events during a hold');
  });

  test('a 404 on the first page: Try again asks again', async ({ context, page }) => {
    const watched = await open(context, page);
    let missing = true;
    let asked = 0;
    await page.route('**/v0/incidents?*', async (route) => {
      if (!listRequest(new URL(route.request().url()))) return route.fallback();
      asked++;
      if (!missing) return route.fallback();
      await route.fulfill({ status: 404, json: { code: 'not_found', message: 'No such camera' } });
    });
    await page.goto(`${fixture.origin}/events`);
    const error = list(page).locator('[data-events-empty="error"]');
    await expect(error.locator('.big')).toHaveText('Events could not be loaded', { timeout: 20_000 });
    const before = asked;
    missing = false;
    await error.getByRole('button', { name: 'Try again' }).click();
    await expect.poll(() => asked, { timeout: 3_000 }).toBeGreaterThan(before);
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('a 404 on the first page');
  });

  test('leaving Events stops its requests and retries; coming back asks again, with the rows and the scroll kept', async ({ context, page }) => {
    const watched = await open(context, page);
    // Forty rows on today's first page, made up from the API's fixture, and a next page the server keeps failing.
    const fixturePage = JSON.parse(await readFile(join(root, 'crates/sw-api/fixtures/incidents-page.json'), 'utf8')) as { items: Record<string, unknown>[] };
    const nowUs = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    const minute = 60_000_000;
    const rows = Array.from({ length: 40 }, (_, i) => {
      const start = nowUs - (i + 1) * minute;
      return { ...fixturePage.items[0], id: `00000000-0000-4000-8000-0000000002${String(i).padStart(2, '0')}`,
        camera_id: fixture.cameras[i % 2].id, start_us: start, end_us: start + minute / 3, activity_start_us: start,
        activity_end_us: start + minute / 4, track_ids: [], zone_ids: [], snapshot: null };
    });
    const nextAsked: number[] = [];
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (!listRequest(url)) return route.fallback();
      const cursor = url.searchParams.get('cursor');
      if (!cursor) return route.fulfill({ json: { items: rows, next_cursor: 'c1' } });
      nextAsked.push(Date.now());
      await route.fulfill({ status: 503, json: { code: 'unavailable', message: 'Not now' } });
    });
    await page.goto(`${fixture.origin}/events`);
    const shown = list(page).locator('[data-event-row]');
    await expect.poll(() => shown.count(), { timeout: 20_000 }).toBeGreaterThan(10);
    const scroller = list(page).locator('[data-events-scroll]');
    // To the foot, so the next page is asked for and fails, retried by itself; then back up a little.
    await scroller.evaluate((element) => { element.scrollTop = element.scrollHeight; });
    await expect(list(page).locator('[data-events-failing]')).toBeVisible({ timeout: 20_000 });
    await expect.poll(() => nextAsked.length, { timeout: 20_000 }).toBeGreaterThanOrEqual(2);
    await scroller.evaluate((element) => { element.scrollTop = 300; });
    await page.waitForTimeout(400);
    const count = await shown.count();
    const top = await scroller.evaluate((element) => element.scrollTop);

    // Off to the grid: nothing more is asked while away.
    await page.locator('a.tab[href="/"]').click();
    await expect(page.locator('a.tile').first()).toBeVisible();
    const left = Date.now();
    await page.waitForTimeout(12_000);
    expect(nextAsked.filter((at) => at > left + 300)).toEqual([]);

    // Back: the same rows at once, where they were scrolled, and the failing page asked for again.
    const back = Date.now();
    await page.locator('a.tab[data-events-tab]').first().click();
    await expect.poll(() => shown.count(), { timeout: 5_000 }).toBe(count);
    await expect.poll(() => scroller.evaluate((element) => element.scrollTop), { timeout: 5_000 }).toBe(top);
    await expect.poll(() => nextAsked.filter((at) => at >= back).length, { timeout: 5_000 }).toBeGreaterThan(0);
    await watched.check('leaving Events and coming back');
  });

  test('a refused load: the list says it could not be loaded, and Try again asks again', async ({ context, page }) => {
    const watched = await open(context, page);
    let refused = true;
    await page.route('**/v0/incidents?*', async (route) => {
      if (!refused) return route.fallback();
      await route.fulfill({ status: 400, contentType: 'application/json', body: JSON.stringify({ code: 'invalid', message: 'No' }) });
    });
    await page.goto(`${fixture.origin}/events`);
    const error = list(page).locator('[data-events-empty="error"]');
    await expect(error.locator('.big')).toHaveText('Events could not be loaded', { timeout: 20_000 });
    await expect(error).toContainText('The server didn’t give this list. Try again, or reload the page if it keeps happening.');
    refused = false;
    await error.getByRole('button', { name: 'Try again' }).click();
    await expect(list(page).locator('[data-events-empty="no-events"]')).toBeVisible();
    await watched.check('a refused load');
  });
});
