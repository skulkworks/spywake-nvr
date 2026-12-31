import { randomUUID } from 'node:crypto';
import { expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The camera screen at /camera/<id>, against a server with simulated cameras. Every context goes through
// useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing outside
// 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture of a camera: every assertion is on numbers
// read in the page (the view's own counters, element geometry, attributes and text).

type Readout = {
  cameraId: string; started: boolean; paused: boolean; pictured: boolean; arriving: boolean; stream: string | null;
  timers: number; stats: LiveStats | null; pageWorkMs: number;
};
type GridTile = { started: boolean; stats: LiveStats | null };

/** The camera screen's view and its counters, or null when the screen has no view (or is not up). */
function readout(page: Page): Promise<Readout | null> {
  return page.evaluate(() => (window as Window & { swCameraPicture?: () => Readout }).swCameraPicture?.() ?? null);
}

/** The grid's tiles' counters by camera ID, or null when the grid has no pictures. */
function gridReadout(page: Page): Promise<Record<string, GridTile> | null> {
  return page.evaluate(() => (window as Window & { swGridPictures?: () => { cameras: Record<string, GridTile> } }).swGridPictures?.().cameras ?? null);
}

const drawnNow = async (page: Page) => (await readout(page))?.stats?.drawn ?? 0;

/** Waits until the camera screen's view has drawn `count` pictures more than `since`. */
async function drawing(page: Page, since = 0, count = 5, timeout = 30_000) {
  await expect.poll(async () => (await drawnNow(page)) - since, { timeout, message: 'the camera screen is not drawing' }).toBeGreaterThanOrEqual(count);
}

/** Waits until every named grid tile has drawn `count` pictures. */
async function gridDrawing(page: Page, ids: readonly string[], count = 3, timeout = 30_000) {
  await expect.poll(async () => {
    const tiles = (await gridReadout(page)) ?? {};
    return ids.filter((id) => (tiles[id]?.stats?.drawn ?? 0) < count);
  }, { timeout, message: 'grid tiles not drawing' }).toEqual([]);
}

/** Pictures received, decoded and drawn by the camera screen's view: all three stand still for a view doing no work. */
async function work(page: Page) {
  const stats = (await readout(page))?.stats;
  return { received: stats?.received ?? 0, decoded: stats?.decoded ?? 0, drawn: stats?.drawn ?? 0 };
}

/**
 * Collects content-policy violations, page errors and console errors from before the first page load. Only the
 * failed requests a test expects, and only from the server's API, are let through.
 */
async function watchPolicy(page: Page, expected: { origin?: string; statuses?: readonly number[] } = {}) {
  const errors: string[] = [];
  const origin = expected.origin ?? '';
  page.on('console', (message) => {
    if (message.type() !== 'error') return;
    const text = message.text();
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(text);
    if (failed !== null && (expected.statuses ?? []).includes(Number(failed[1])) && message.location().url.startsWith(origin + '/v0/')) return;
    errors.push(`${text} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

/**
 * The cameras each open media socket of the page is subscribed to now: the lanes in its address, replaced by each
 * `subscribe` it sends (a subscription names every lane the socket is to carry).
 */
function watchLanes(page: Page) {
  const sockets: { closed: () => boolean; lanes: string[] }[] = [];
  const everAsked: string[] = [];
  const cameras = (value: unknown) => ((value as { lanes?: { camera_id?: string }[] } | null)?.lanes ?? []).flatMap((lane) => lane.camera_id ? [lane.camera_id] : []);
  page.on('websocket', (socket) => {
    if (!socket.url().includes('/v0/media')) return;
    const initial = new URL(socket.url()).searchParams.get('initial');
    const entry = { closed: () => socket.isClosed(), lanes: initial ? cameras(JSON.parse(initial)) : [] };
    everAsked.push(...entry.lanes);
    sockets.push(entry);
    socket.on('framesent', ({ payload }) => {
      if (typeof payload !== 'string') return;
      const message = JSON.parse(payload) as { type?: string };
      if (message.type !== 'subscribe') return;
      entry.lanes = cameras(message);
      everAsked.push(...entry.lanes);
    });
  });
  return {
    /** Lanes of every open socket, by camera ID, with how many each has. */
    now: () => {
      const count: Record<string, number> = {};
      for (const socket of sockets) if (!socket.closed()) for (const id of socket.lanes) count[id] = (count[id] ?? 0) + 1;
      return count;
    },
    open: () => sockets.filter((socket) => !socket.closed()).length,
    asked: () => [...everAsked],
  };
}

/** Sets document.hidden and visibilityState as a hidden or shown tab has them, and says so to the page's listeners. */
async function setHidden(page: Page, hidden: boolean) {
  await page.evaluate((hidden) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

/** The picture area, the canvas and the window, in CSS pixels, with the device pixel ratio. */
function geometry(page: Page) {
  return page.evaluate(() => {
    const rect = (element: Element | null) => {
      if (!element) return null;
      const r = element.getBoundingClientRect();
      return { x: r.x, y: r.y, w: r.width, h: r.height };
    };
    return {
      ratio: devicePixelRatio, window: { w: innerWidth, h: innerHeight },
      stage: rect(document.querySelector('[data-camera-screen] .stage'))!,
      dock: rect(document.querySelector('[data-camera-screen] [data-dock]'))!,
      canvas: rect(document.querySelector('[data-camera-screen] canvas')),
    };
  });
}

const screen = (page: Page) => page.locator('[data-camera-screen]');
const overlay = (page: Page) => page.locator('[data-camera-screen] .overlay');
const tile = (page: Page, name: string) => page.locator('a.tile', { has: page.locator('.name', { hasText: new RegExp(`^${name}$`) }) });

/** The proportions of each camera's main stream as the server probed it, by camera ID. */
async function mainAspects(fixture: RecorderFixture) {
  type Probe = { width?: number | null; height?: number | null };
  const status = await fixture.api<{ cameras: { id: string; value: { streams: { main: { probe: Probe } } } }[] }>('GET', '/status');
  return new Map(status.value.cameras.map((camera) => {
    const probe = camera.value.streams.main.probe;
    return [camera.id, probe.width && probe.height ? probe.width / probe.height : 16 / 9];
  }));
}

/**
 * The whole picture, centred, as large as the picture area allows, on whole device pixels: the canvas inside the
 * area, touching two opposite sides, centred to a device pixel, in the picture's proportions to a device pixel, and
 * its backing store (as the pipeline counts it) the size it is drawn at in device pixels.
 */
function checkFit(g: Awaited<ReturnType<typeof geometry>>, aspect: number, stats: LiveStats | null) {
  const px = 1 / g.ratio + 0.02;
  const { stage, canvas } = g;
  if (!canvas) return 'no canvas';
  const problems: string[] = [];
  if (canvas.x < stage.x - px || canvas.y < stage.y - px || canvas.x + canvas.w > stage.x + stage.w + px || canvas.y + canvas.h > stage.y + stage.h + px) problems.push('outside the area');
  const fullWidth = Math.abs(canvas.w - stage.w) <= px, fullHeight = Math.abs(canvas.h - stage.h) <= px;
  if (!fullWidth && !fullHeight) problems.push('touches neither pair of sides');
  if (Math.abs((canvas.x - stage.x) - (stage.x + stage.w - canvas.x - canvas.w)) > 2 * px) problems.push('not centred across');
  if (Math.abs((canvas.y - stage.y) - (stage.y + stage.h - canvas.y - canvas.h)) > 2 * px) problems.push('not centred down');
  const drawnAspect = canvas.w / canvas.h;
  if (fullWidth ? Math.abs(canvas.h - canvas.w / aspect) > px : Math.abs(canvas.w - canvas.h * aspect) > px) problems.push(`proportions ${drawnAspect.toFixed(4)} not ${aspect.toFixed(4)}`);
  const device = { w: Math.round(canvas.w * g.ratio), h: Math.round(canvas.h * g.ratio) };
  if (Math.abs(canvas.w * g.ratio - device.w) > 0.05 || Math.abs(canvas.h * g.ratio - device.h) > 0.05) problems.push('not whole device pixels');
  if (!stats || stats.canvasBytes / 4 !== device.w * device.h) problems.push(`backing ${stats ? stats.canvasBytes / 4 : 'none'} not ${device.w * device.h}`);
  return problems.length ? problems.join(', ') : 'ok';
}

test.describe('the camera screen', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4);
    admin = await fixture.sessionCookie();
    ids = fixture.cameras.map((camera) => camera.id);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, cookie = admin, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
  }

  test('opening a camera from the grid by a click and by a number key shows its live picture, at the main stream in a large window', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    // The grid's media socket is open before a tile is clicked: WebKit says so in the console when a socket still
    // connecting is closed (the grid's spec waits the same way).
    await gridDrawing(page, ids);

    await tile(page, 'Camera 2').click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await expect(screen(page)).toHaveAttribute('data-camera', ids[1]);
    await drawing(page);
    // Pictures keep arriving: `drawn` counts pictures decoded and painted on this screen's canvas, so a blank canvas
    // cannot raise it.
    await drawing(page, await drawnNow(page), 6);
    const read = (await readout(page))!;
    expect({ camera: read.cameraId, profile: read.stats?.profile, pictured: read.pictured, arriving: read.arriving })
      .toEqual({ camera: ids[1], profile: 'main', pictured: true, arriving: true });
    // One canvas on the page: the grid's went with it.
    await expect(page.locator('canvas')).toHaveCount(1);
    await expect(screen(page)).toHaveAttribute('data-live', 'true');
    await expect(screen(page).locator('[data-state-chip]')).toHaveText('Live');
    // The stream chip says what the view reports on screen.
    const label = (w: number, h: number) => Math.max(w, h) >= 3840 || Math.min(w, h) >= 2160 ? '4K' : Math.max(w, h) >= 1280 || Math.min(w, h) >= 720 ? 'HD' : 'SD';
    await expect(screen(page).locator('[data-stream-chip]')).toHaveText(label(read.stats!.width, read.stats!.height));
    await expect(screen(page)).toHaveAttribute('data-stream', label(read.stats!.width, read.stats!.height));
    await expect(page).toHaveTitle('Camera 2 · Spywake');
    await policy('on camera 2, opened by a click');

    // Back to the grid, then the key 3.
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page, ids);
    await page.keyboard.press('3');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[2]}`);
    await drawing(page);
    expect((await readout(page))!.cameraId).toBe(ids[2]);
    expect((await readout(page))!.stats?.profile).toBe('main');
    await expect(page.locator('canvas')).toHaveCount(1);
    await expect(page).toHaveTitle('Camera 3 · Spywake');
    await policy('on camera 3, opened by its key');
  });

  test('an admin can open this camera’s settings and return with browser Back', async ({ context, page }) => {
    await open(context, page);
    const address = `${fixture.origin}/camera/${ids[1]}`;
    await page.goto(address);
    const settings = screen(page).getByRole('link', { name: 'Camera settings' });
    const documents: string[] = [];
    page.on('request', (request) => { if (request.resourceType() === 'document') documents.push(request.url()); });
    await expect(settings).toHaveAttribute('title', 'Camera settings');
    await settings.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${ids[1]}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Camera 2' })).toBeVisible();
    await page.goBack();
    await expect(page).toHaveURL(address);
    await expect(screen(page)).toHaveAttribute('data-camera', ids[1]);
    expect(documents).toEqual([]);
  });

  test('a viewer cannot open camera settings from the camera screen', async ({ context, page }) => {
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Camera viewer', grants: [{ camera_id: ids[1], live: true, playback: true }] });
    await open(context, page, await fixture.sessionCookie(viewer));
    await page.goto(`${fixture.origin}/camera/${ids[1]}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Camera 2' })).toBeVisible();
    await expect(screen(page).getByRole('link', { name: 'Camera settings' })).toHaveCount(0);
  });

  /** Whole picture chosen on this device, for the tests of its geometry (Fill's are camera-fill.spec's). */
  const chooseWhole = (context: BrowserContext) => context.addInitScript(() => localStorage.setItem('sw.device.cameraFit', '"whole"'));

  test('the picture is whole and centred at 1440 × 900, 390 × 844 and 844 × 390, follows a resize, and its backing store is its box in device pixels', async ({ context, page, browserName, browser }) => {
    test.setTimeout(150_000);
    await open(context, page);
    await chooseWhole(context);
    const policy = await watchPolicy(page);
    const aspects = await mainAspects(fixture);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    await page.evaluate(() => { (window as Window & { __canvas?: Element | null }).__canvas = document.querySelector('[data-camera-screen] canvas'); });
    const sizes = [[1440, 900], [390, 844], [844, 390], [1440, 900], [844, 390], [390, 844]] as const;
    for (const [width, height] of sizes) {
      await page.setViewportSize({ width, height });
      await expect.poll(async () => {
        const g = await geometry(page);
        // The picture area is the whole window: no bars, and the dock region below it has no height.
        const fills = Math.abs(g.stage.w - g.window.w) < 0.5 && Math.abs(g.stage.h - g.window.h) < 0.5 && g.dock.h === 0;
        return `${fills ? 'fills' : 'does not fill'} · ${checkFit(g, aspects.get(ids[0])!, (await readout(page))?.stats ?? null)}`;
      }, { timeout: 10_000, message: `${width} × ${height}` }).toBe('fills · ok');
      // The same canvas, still drawing.
      expect(await page.evaluate(() => (window as Window & { __canvas?: Element | null }).__canvas === document.querySelector('[data-camera-screen] canvas'))).toBe(true);
      await drawing(page, await drawnNow(page), 3);
    }
    await policy('after resizing');

    // At device pixel ratios 2 and 3 the box is on whole device pixels and the backing store follows.
    for (const scale of [2, 3]) {
      const sharp = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 }, deviceScaleFactor: scale });
      try {
        await useLoopbackApp(sharp, fixture.origin);
        await sharp.addCookies([admin]);
        await chooseWhole(sharp);
        const page2 = await sharp.newPage();
        const policy2 = await watchPolicy(page2);
        await page2.goto(`${fixture.origin}/camera/${ids[0]}`);
        await drawing(page2);
        for (const [width, height] of [[390, 844], [844, 390]] as const) {
          await page2.setViewportSize({ width, height });
          await expect.poll(async () => checkFit(await geometry(page2), aspects.get(ids[0])!, (await readout(page2))?.stats ?? null), { timeout: 10_000, message: `${width} × ${height} at ${scale}×` }).toBe('ok');
        }
        await policy2(`at ${scale}×`);
      } finally {
        await sharp.close();
      }
    }
  });

  test('a change of device pixel ratio in an open page refits the picture without rebuilding the size observer', async ({ context, page }) => {
    await open(context, page, admin, { width: 844, height: 390 });
    await chooseWhole(context);
    const policy = await watchPolicy(page);
    const aspects = await mainAspects(fixture);
    // A browser in a test cannot move its window to another screen, and Chrome's emulated ratio fires neither the
    // resolution media query nor resize. So the ratio is the page's own getter, and a change of it is dispatched to
    // every resolution watch as the browser would (the screen's and the live view's). Size observers are counted.
    await page.addInitScript(() => {
      let ratio = 1;
      Object.defineProperty(window, 'devicePixelRatio', { configurable: true, get: () => ratio });
      const watches = new Set<EventListenerOrEventListenerObject>();
      const matchMedia = window.matchMedia.bind(window);
      window.matchMedia = (query: string) => {
        const list = matchMedia(query);
        if (!query.startsWith('(resolution:')) return list;
        const add = list.addEventListener.bind(list), remove = list.removeEventListener.bind(list);
        list.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject, options?: boolean | AddEventListenerOptions) => {
          if (type === 'change') watches.add(listener);
          add(type, listener, options);
        }) as typeof list.addEventListener;
        list.removeEventListener = ((type: string, listener: EventListenerOrEventListenerObject, options?: boolean | EventListenerOptions) => {
          if (type === 'change') watches.delete(listener);
          remove(type, listener, options);
        }) as typeof list.removeEventListener;
        return list;
      };
      const Original = window.ResizeObserver;
      let made = 0;
      window.ResizeObserver = class extends Original {
        constructor(callback: ResizeObserverCallback) { super(callback); made++; }
      };
      Object.assign(window, {
        __ratio: (next: number) => {
          ratio = next;
          for (const listener of [...watches]) {
            const event = new Event('change');
            if (typeof listener === 'function') listener(event); else listener.handleEvent(event);
          }
        },
        __watches: () => watches.size,
        __observersMade: () => made,
      });
    });
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    type Probe = Window & { __ratio: (next: number) => void; __watches: () => number; __observersMade: () => number };
    const counts = () => page.evaluate(() => ({ observers: (window as unknown as Probe).__observersMade(), watches: (window as unknown as Probe).__watches() }));
    const before = await counts();
    expect(before.watches, 'the screen’s resolution watch and the live view’s').toBe(2);
    for (const scale of [2, 3, 1.5, 1]) {
      await page.evaluate((scale) => (window as unknown as Probe).__ratio(scale), scale);
      await expect.poll(async () => {
        const g = await geometry(page);
        return `${g.ratio} · ${checkFit(g, aspects.get(ids[0])!, (await readout(page))?.stats ?? null)}`;
      }, { timeout: 10_000, message: `at ${scale}×` }).toBe(`${scale} · ok`);
      // Each watch moved to the new ratio's query and left the old one; no size observer was made again.
      expect(await counts(), `at ${scale}×`).toEqual(before);
    }
    await drawing(page, await drawnNow(page), 3);
    await policy('after changes of ratio');
  });

  test('the overlay hides when idle and comes back on movement and a key; it stays while focused or hovered', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    // The documented test switch: a 1 s idle time instead of 4 s, long enough that a slow step under load still
    // reads the overlay before it goes.
    await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 1_000; });
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const shown = () => screen(page).getAttribute('data-overlay');
    const back = page.getByRole('link', { name: 'Back to the grid' });
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
    // Hidden: no pointer events, out of the tab order, and still read out (its name and state stay in the tree).
    await expect.poll(() => overlay(page).evaluate((element) => [getComputedStyle(element).pointerEvents, getComputedStyle(element).opacity])).toEqual(['none', '0']);
    await expect(back).toHaveAttribute('tabindex', '-1');
    await expect(page.getByRole('heading', { level: 1, name: 'Camera 1' })).toHaveCount(1);

    // Pointer movement brings it back; it goes again when the pointer is still.
    await page.mouse.move(700, 500);
    await page.mouse.move(720, 520);
    expect(await shown()).toBe('shown');
    await expect(back).not.toHaveAttribute('tabindex', '-1');
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');

    // A key brings it back, and Tab then reaches back; while back has keyboard focus it stays.
    await page.keyboard.press('Shift');
    expect(await shown()).toBe('shown');
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
    // Safari's Tab skips links unless Option is held, as WebKit's does here.
    // The bar's controls come first, then the row under it: the focus keeps both up all the way.
    await page.keyboard.press(browserName === 'webkit' ? 'Alt+Tab' : 'Tab');
    await expect(screen(page).locator('[data-camera-bar]').getByRole('link', { name: 'Spywake' })).toBeFocused();
    await page.waitForTimeout(2_500);
    expect(await shown()).toBe('shown');
    await back.focus();
    await page.waitForTimeout(2_500);
    expect(await shown()).toBe('shown');
    // Focus leaves the overlay: it goes once the idle time has passed.
    await page.locator('main[data-screen="camera"]').focus();
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');

    // While the pointer is over it, it stays; moved away, it goes.
    const box = (await back.boundingBox())!;
    await page.mouse.move(400, 400);
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.waitForTimeout(2_500);
    expect(await shown()).toBe('shown');
    await page.mouse.move(700, 600);
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');

    // A camera that is not live keeps it up whatever happens: moved to an address that never answers, this one says
    // so and the overlay stays. (Turned off it would be Disabled, which shows the disabled page instead.)
    const real = fixture.cameras[0].config.endpoints as { main: string; sub: string };
    try {
      await fixture.updateCamera(0, { endpoints: await fixture.silentEndpoint() });
      await expect(screen(page)).toHaveAttribute('data-live', 'false', { timeout: 15_000 });
      await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');
      await page.waitForTimeout(2_500);
      expect(await shown()).toBe('shown');
    } finally {
      await fixture.updateCamera(0, { endpoints: real });
    }
    await policy('after the overlay came and went');
  });

  test('the overlay comes back on a touch, and under reduced motion changes without a transition', async ({ browser, browserName }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 844, height: 390 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watchPolicy(page);
      await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 1_000; });
      await page.goto(`${fixture.origin}/camera/${ids[0]}`);
      await drawing(page);
      const transition = () => overlay(page).evaluate((element) => getComputedStyle(element).transitionDuration);
      expect(await transition()).toBe('0.18s');
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
      await page.touchscreen.tap(420, 300);
      expect(await screen(page).getAttribute('data-overlay')).toBe('shown');
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');

      await page.emulateMedia({ reducedMotion: 'reduce' });
      await expect(overlay(page)).toHaveAttribute('data-motion', 'none');
      expect(await transition()).toBe('0s');
      await page.touchscreen.tap(420, 300);
      // Shown at once: fully opaque in the same frame, with no transition running.
      expect(await overlay(page).evaluate((element) => [getComputedStyle(element).opacity, element.getAnimations().length])).toEqual(['1', 0]);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
      expect(await overlay(page).evaluate((element) => [getComputedStyle(element).opacity, element.getAnimations().length])).toEqual(['0', 0]);
      await policy('after touches');
    } finally {
      await context.close();
    }
  });

  test('the overlay fades after the real 4 s with nothing happening', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    // When live pictures began and when the overlay went, by the page's clock.
    await page.addInitScript(() => {
      const times: { live?: number; hidden?: number } = {};
      (window as Window & { __overlayTimes?: typeof times }).__overlayTimes = times;
      new MutationObserver(() => {
        const element = document.querySelector('[data-camera-screen]');
        if (!element) return;
        if (times.live === undefined && element.getAttribute('data-live') === 'true') times.live = performance.now();
        if (times.live !== undefined && times.hidden === undefined && element.getAttribute('data-overlay') === 'hidden') times.hidden = performance.now();
      }).observe(document, { subtree: true, attributes: true, childList: true, attributeFilter: ['data-live', 'data-overlay'] });
    });
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden', { timeout: 30_000 });
    const times = await page.evaluate(() => (window as Window & { __overlayTimes?: { live?: number; hidden?: number } }).__overlayTimes!);
    const idle = times.hidden! - times.live!;
    expect(idle).toBeGreaterThanOrEqual(3_990);
    expect(idle).toBeLessThan(5_500);
    await policy('after the overlay faded');
  });

  test('back by the overlay, by Esc and by the browser returns to the grid, whose tiles draw again; number keys replace the address', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await gridDrawing(page, ids);
    const length = () => page.evaluate(() => history.length);

    // The overlay's control: one step back.
    await tile(page, 'Camera 1').click();
    await drawing(page);
    const onCamera = await length();
    await page.getByRole('link', { name: 'Back to the grid' }).click();
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);
    expect(await length()).toBe(onCamera);

    // Esc.
    await tile(page, 'Camera 2').click();
    await drawing(page);
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);

    // The browser's back button.
    await tile(page, 'Camera 3').click();
    await drawing(page);
    await page.goBack();
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);

    // Number keys move between cameras in place of the address: one step back from there reaches the grid.
    await tile(page, 'Camera 1').click();
    await drawing(page);
    const before = await length();
    await page.keyboard.press('2');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await drawing(page);
    await page.keyboard.press('4');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[3]}`);
    await drawing(page);
    // A modifier held: nothing.
    await page.keyboard.press('Control+1');
    await page.keyboard.press('Alt+1');
    await page.waitForTimeout(300);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[3]}`);
    expect(await length()).toBe(before);
    await page.goBack();
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);
    // And by the overlay after number keys.
    await tile(page, 'Camera 1').click();
    await drawing(page);
    await page.keyboard.press('2');
    await drawing(page);
    await page.getByRole('link', { name: 'Back to the grid' }).click();
    await expect(page).toHaveURL(fixture.origin + '/');
    // Every visit went one step forward and one back: history is still the page before, the grid and one camera.
    expect(await length()).toBe(onCamera);
    await page.goBack();
    // Back once more from the grid reaches the page before the app, with no extra grid entry in between.
    await expect(page).toHaveURL('about:blank');
    await policy('after going back every way');
  });

  test('a camera opened by its address with nothing before it goes to the grid on Esc and on back, and stays in the app', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const length = await page.evaluate(() => history.length);
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    expect(await page.evaluate(() => history.length)).toBe(length);
    await gridDrawing(page, ids);

    await page.goto(`${fixture.origin}/camera/${ids[1]}`);
    await drawing(page);
    await page.getByRole('link', { name: 'Back to the grid' }).click();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await policy('after going to the grid from an address');
  });

  test('Esc twice with no wait, and Esc held down, leave once: the grid, with the page before the app one step back', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await gridDrawing(page, ids);
    const length = await page.evaluate(() => history.length);

    await tile(page, 'Camera 1').click();
    await drawing(page);
    await page.keyboard.press('Escape');
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);

    // Real presses each wait for the browser, by when the first back has landed. Two keydowns dispatched in one
    // task, before history can move, are the fastest double press there can be.
    await tile(page, 'Camera 3').click();
    await drawing(page);
    await page.evaluate(() => {
      const target = document.activeElement ?? document.body;
      for (let i = 0; i < 2; i++) target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);

    // Held: the browser repeats the key (`repeat` set on every press after the first).
    await tile(page, 'Camera 2').click();
    await drawing(page);
    await page.keyboard.down('Escape');
    await page.keyboard.down('Escape');
    await page.keyboard.down('Escape');
    await page.keyboard.up('Escape');
    await expect(page).toHaveURL(fixture.origin + '/');
    await gridDrawing(page, ids);
    expect(await page.evaluate(() => history.length)).toBe(length + 1);
    await policy('after Esc twice and held');
    await page.goBack();
    await expect(page).toHaveURL('about:blank');
  });

  test('leaving the screen closes its view: back to the grid, and to another camera; a hidden tab pauses it', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    const lanes = watchLanes(page);
    await page.goto(fixture.origin + '/');
    await gridDrawing(page, ids);
    await tile(page, 'Camera 1').click();
    await drawing(page);
    // On the camera screen: one view and one lane, for this camera only.
    await expect.poll(() => lanes.now()).toEqual({ [ids[0]]: 1 });

    // Back to the grid: the screen's view is gone; the camera has only the grid's own lane, like every other camera.
    await page.keyboard.press('Escape');
    await gridDrawing(page, ids);
    expect(await readout(page)).toBeNull();
    await expect(page.locator('[data-camera-screen]')).toHaveCount(0);
    await expect(page.locator('canvas')).toHaveCount(4);
    await expect(page.locator('a.tile canvas')).toHaveCount(4);
    await expect.poll(() => lanes.now()).toEqual(Object.fromEntries(ids.map((id) => [id, 1])));

    // To another camera: the first's view closes and its lane goes; only the second is asked for.
    await tile(page, 'Camera 1').click();
    await drawing(page);
    await page.keyboard.press('2');
    await drawing(page);
    expect((await readout(page))!.cameraId).toBe(ids[1]);
    await expect(page.locator('canvas')).toHaveCount(1);
    await expect.poll(() => lanes.now()).toEqual({ [ids[1]]: 1 });

    // A hidden tab: the view is paused, receives, decodes and draws nothing, and reads nothing; shown, it resumes.
    await setHidden(page, true);
    // Paused, and steady across 300 ms (three of the worker's stats reports): a reply still on its way when the
    // tab was hidden has landed.
    let hidden0 = await work(page);
    await expect.poll(async () => {
      const before = await work(page);
      await page.waitForTimeout(300);
      hidden0 = await work(page);
      return { paused: (await readout(page))?.paused, steady: JSON.stringify(before) === JSON.stringify(hidden0) };
    }).toEqual({ paused: true, steady: true });
    await page.waitForTimeout(2_000);
    expect(await work(page), 'received, decoded and drawn stand still while hidden').toEqual(hidden0);
    expect((await readout(page))!).toMatchObject({ paused: true, timers: 0 });
    await setHidden(page, false);
    await drawing(page, hidden0.drawn, 5);
    expect((await readout(page))!).toMatchObject({ paused: false, timers: 1, arriving: true });
    await policy('after hiding and showing');
  });

  test('a camera disabled shows the disabled page, and one whose source refuses every connection says so in words, neither asking for a stream; an unknown ID asks for nothing', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    const lanes = watchLanes(page);
    const words = () => screen(page).locator('.message').innerText();

    try {
      // `enabled: false` from an older editor makes it Disabled: the disabled page (4.3).
      await fixture.updateCamera(3, { enabled: false });
      await page.goto(`${fixture.origin}/camera/${ids[3]}`);
      await expect(screen(page)).toHaveAttribute('data-state', 'disabled', { timeout: 15_000 });
      await expect(screen(page).locator('[data-disabled-headline]')).toHaveText(`${fixture.cameras[3].name} is disabled`);
      await page.waitForTimeout(1_500);
      await expect(screen(page).locator('canvas')).toHaveCount(0);
      expect((await readout(page))?.started ?? false).toBe(false);
      expect(lanes.asked()).not.toContain(ids[3]);
      await policy('on a camera disabled');
    } finally {
      await fixture.updateCamera(3, { enabled: true });
    }

    // A camera whose endpoint refuses every connection, so the server never gets a picture from it. The fixture's
    // server says it is connecting, then stalled; it never reports offline for a source that is not there, so the
    // client says offline once the stall has lasted 10 s: since when, with no last picture.
    const camera = await fixture.addCamera('Camera dead', { main: 'rtsp://127.0.0.1:9/dead/main', sub: 'rtsp://127.0.0.1:9/dead/sub' });
    try {
      await page.goto(`${fixture.origin}/camera/${camera.id}`);
      await expect(screen(page).locator('[data-state-chip]')).toHaveText(/^Stalled \d+s$/, { timeout: 30_000 });
      await expect(screen(page).locator('.message .headline')).toHaveText('Stalled');
      expect(await words()).toMatch(/No new picture from the camera for \d+s/);
      await expect(screen(page).locator('.message .headline')).toHaveText('Offline · reconnecting', { timeout: 20_000 });
      expect(await words()).toMatch(/Offline since \d{1,2}:\d{2}.* \(\d+s\)\./);
      await page.waitForTimeout(1_500);
      await expect(screen(page).locator('canvas')).toHaveCount(0);
      expect(lanes.asked()).not.toContain(camera.id);
      await policy('on a camera offline');
    } finally {
      await fixture.removeCamera(fixture.cameras.indexOf(camera));
    }

    // An ID that is not in the catalog: the message, a way back, and nothing asked for at all.
    const opened = lanes.asked().length;
    let sockets = 0;
    page.on('websocket', (socket) => { if (socket.url().includes('/v0/media')) sockets++; });
    await page.goto(`${fixture.origin}/camera/not-a-camera`);
    await expect(page.getByRole('heading', { level: 1, name: 'This camera isn’t on this server' })).toBeVisible();
    await page.waitForTimeout(1_500);
    expect({ asked: lanes.asked().length - opened, sockets, canvases: await page.locator('canvas').count() }).toEqual({ asked: 0, sockets: 0, canvases: 0 });
    await expect(page).toHaveTitle('Camera · Spywake');
    await page.getByRole('link', { name: 'Back to the grid' }).last().click();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await policy('after an unknown camera');
  });

  test('when pictures stop while the screen is open, the last picture stays, dimmed, with the state over it', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    // A source of its own, so stopping it touches no other camera.
    const source = await fixture.separateSource();
    const camera = await fixture.addCamera('Camera stopping', source.endpoints);
    try {
      await page.goto(`${fixture.origin}/camera/${camera.id}`);
      await drawing(page, 0, 5, 40_000);
      await expect(screen(page)).toHaveAttribute('data-live', 'true');
      await expect(screen(page).locator('.message')).toHaveCount(0);
      await source.stop();
      await expect(screen(page)).toHaveAttribute('data-live', 'false', { timeout: 20_000 });
      // The last picture is still on its canvas, shown and dimmed, with the state in words over it.
      const canvas = screen(page).locator('canvas');
      await expect(canvas).toHaveCount(1);
      await expect(canvas).toHaveClass(/\bshown\b/);
      await expect(canvas).toHaveClass(/\bdimmed\b/);
      expect(await canvas.evaluate((element) => getComputedStyle(element).filter)).not.toBe('none');
      await expect(screen(page).locator('.message .note')).toHaveText('The last picture is shown dimmed.');
      // Every line over the dimmed picture carries the overlay's text shadow, not only the headline.
      expect(await screen(page).locator('.message > *').evaluateAll((lines) => lines.map((line) => getComputedStyle(line).textShadow !== 'none'))).toEqual([true, true, true]);
      await expect(screen(page).locator('.message .headline')).toHaveText(/^(Stalled|Waiting for pictures|Offline|Connecting)$/);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');
      expect((await readout(page))!).toMatchObject({ started: true, pictured: true, arriving: false });
      await policy('after the pictures stopped');
    } finally {
      await fixture.removeCamera(fixture.cameras.indexOf(camera));
    }
    // Removed, the camera is gone from the catalog at once (its footage and events are deleted after). A link to it
    // shows the page for a camera that is not on this server, and asks for nothing.
    const catalog = await fixture.api<{ items: { id: string }[] }>('GET', '/catalog');
    expect(catalog.value.items.some((item) => item.id === camera.id)).toBe(false);
    const lanes = watchLanes(page);
    await page.goto(`${fixture.origin}/camera/${camera.id}`);
    await expect(page.getByRole('heading', { level: 1, name: 'This camera isn’t on this server' })).toBeVisible({ timeout: 15_000 });
    await page.waitForTimeout(1_000);
    expect({ asked: lanes.asked(), canvases: await page.locator('canvas').count() }).toEqual({ asked: [], canvases: 0 });
    await policy('on a removed camera');
  });

  test('the signed-out sheet over the camera screen leaves no canvas behind it; signing in again returns to the same camera with pictures', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page, await fixture.sessionCookie());
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [401] });
    const lanes = watchLanes(page);
    await page.goto(`${fixture.origin}/camera/${ids[1]}`);
    await drawing(page);
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    await expect(sheet).toBeVisible({ timeout: 10_000 });
    await expect(page.locator('canvas')).toHaveCount(0);
    expect(await readout(page)).toBeNull();
    await expect.poll(() => lanes.open()).toBe(0);
    await page.waitForTimeout(1_000);
    await expect(page.locator('canvas')).toHaveCount(0);
    // Behind the sheet: the camera's name, nothing pulsing, no connecting words, as the grid's tiles show then.
    await expect(screen(page)).toHaveAttribute('data-state', 'signed-out');
    await expect(screen(page).locator('.pulse')).toHaveCount(0);
    await expect(screen(page)).not.toContainText('Connecting');
    await expect(screen(page).locator('h1')).toHaveText('Camera 2');
    // Keys typed behind the sheet do nothing, not even bringing the overlay back: the address stays.
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await policy('with the sheet up');

    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await drawing(page);
    expect((await readout(page))!.cameraId).toBe(ids[1]);
    await expect(page.locator('canvas')).toHaveCount(1);
    await policy('after signing in again');
  });

  for (const layout of [
    { name: 'desktop', size: { width: 1440, height: 900 }, touch: false, hit: 32, row: 44 },
    { name: 'phone portrait', size: { width: 390, height: 844 }, touch: true, hit: 44, row: 44 },
    { name: 'phone landscape', size: { width: 844, height: 390 }, touch: true, hit: 44, row: 44 },
  ]) {
    test(`${layout.name}: none of the app's own bars, the controls at their size, a long name cut, the title and what a screen reader finds`, async ({ browser, browserName }) => {
      const context = await newContext(browser, layout.size, layout.touch);
      // Near the server's longest name (256 bytes): wider than the overlay at every layout.
      const long = 'The camera above the side gate looking down the whole length of the garden path, past the shed and the old woodpile, to the back fence by the lane, the hedge, the compost heap, the greenhouse and the gate into the field beyond the stream and the lower wood';
      expect(Buffer.byteLength(long)).toBeLessThanOrEqual(256);
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watchPolicy(page);
        await fixture.rename(2, long);
        await page.goto(`${fixture.origin}/camera/${ids[2]}`);
        await drawing(page);
        await page.mouse.move(10, 10);
        await expect(page.locator('header.topbar')).toHaveCount(0);
        await expect(page.locator('nav.tabbar')).toHaveCount(0);
        const back = page.getByRole('link', { name: 'Back to the grid' });
        const box = (await back.boundingBox())!;
        expect([box.width, box.height]).toEqual([layout.row, layout.row]);
        const tool = (await screen(page).locator('[data-timeline-button]').boundingBox())!;
        expect(tool.height).toBe(layout.hit);
        expect(tool.width).toBeGreaterThanOrEqual(layout.hit);
        // Under the desktop's bar the long name is there in whole, on more than one line; over the picture alone it is cut with an
        // ellipsis. What the row still has is all on screen.
        // The name is the camera switcher's button: its label is what is cut.
        const whole = layout.name === 'desktop';
        const name = page.getByRole('heading', { level: 1, name: long });
        await expect(name).toBeVisible();
        const cut = await name.locator('[data-switcher-button] .label').evaluate((element) => ({
          cut: element.scrollWidth > element.clientWidth, ellipsis: getComputedStyle(element).textOverflow, lines: Math.round(element.getBoundingClientRect().height / parseFloat(getComputedStyle(element).lineHeight || '20')),
        }));
        expect(cut.cut).toBe(!whole);
        expect(cut.ellipsis).toBe('ellipsis');
        if (whole) expect(cut.lines).toBeGreaterThan(1);
        else expect(cut.lines).toBe(1);
        const within = await screen(page).locator('.overlay .chip, .overlay .back, .tool, [data-camera-bar] :is(a, button)').evaluateAll((elements) => elements.filter((element) => element.getClientRects().length > 0).map((element) => {
          const r = element.getBoundingClientRect();
          return r.left >= 0 && r.right <= innerWidth && r.width > 0;
        }));
        expect(within.every(Boolean)).toBe(true);
        // Phone portrait moves the stream chip out of the overlay into ⋯, leaving back, state chip and timeline; the tools are in the bar on a desktop.
        expect(within.length).toBeGreaterThanOrEqual(layout.name === 'phone portrait' ? 3 : 4);
        if (layout.name === 'phone portrait') {
          await expect(screen(page).locator('.overlay [data-stream-chip]')).toHaveCount(0);
          await expect(screen(page).locator('.overlay [data-boxes-button]')).toHaveCount(0);
        }
        await expect(page).toHaveTitle(`${long} · Spywake`);
        // A screen reader finds the way back, the camera's name as the heading and the state as text.
        await expect(back).toHaveAccessibleName('Back to the grid');
        await expect(page.getByRole('heading', { level: 1 })).toHaveText(long);
        await expect(screen(page).locator('[data-state-chip]')).toHaveText('Live');
        expect(await screen(page).locator('[data-state-chip]').evaluate((element) => element.closest('[aria-hidden="true"]') === null)).toBe(true);
        // Focus is on the screen's main element, not in the overlay.
        expect(await page.evaluate(() => document.activeElement?.matches('main[data-screen="camera"]'))).toBe(true);
        await policy(layout.name);
      } finally {
        await fixture.rename(2, 'Camera 3');
        await context.close();
      }
    });
  }
});

async function newContext(browser: Browser, viewport: { width: number; height: number }, touch: boolean) {
  return browser.newContext({ ignoreHTTPSErrors: true, viewport, ...(touch ? { hasTouch: true, isMobile: true } : {}) });
}
