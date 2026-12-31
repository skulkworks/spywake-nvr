import { expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { BOX, boxTier, type BoxProbe } from '../../src/lib/sw/box-paint';
import { DOUBLE_TAP_ZOOM, KEY_ZOOM_STEP, pictureAt, viewOf, zoomToSelection, type Zoom } from '../../src/ui/picture-zoom';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// Zooming into the camera picture, in Chrome and WebKit, against the fixture server with its
// test analysis and a scripted moving box. Every context goes through useLoopbackApp before its first page, and every
// browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens
// or attaches any picture, screenshot, video or canvas export, and no pixel of the camera picture reaches the test: the
// zoom is read from the screen's readout (`swCameraZoom`), and the boxes from the media worker's probe
// (`swCameraProbe`). The probe reads picture pixels inside the worker: along each side of each box's line on the
// canvas, and the same picture drawn again without its boxes to compare them with. Only each box's place in the picture
// and on the canvas, a yes or no per side for whether its line is drawn there, and counts leave the worker.
//
// Input: mouse moves, presses, drags, double-clicks and the wheel (with Control or Meta held), key presses and
// touchscreen taps are real browser input in both browsers. A two-finger pinch is real touch input in Chrome (through
// the DevTools protocol's Input.dispatchTouchEvent); Playwright has no multi-touch for WebKit, so there it is pointer
// events made in the page (pointerType "touch"), which is what the screen listens to, without the browser's own
// touch-to-pointer step.

const SEC = 1_000_000;
type ZoomReadout = Zoom & {
  max: number; zoomed: boolean; selecting: boolean; pendingTap: boolean;
  selection: { left: number; top: number; width: number; height: number } | null;
  box: { left: number; top: number; width: number; height: number };
  /** What the canvas covers of the picture's box: Fill crops the rest, and zoomed in it reaches past the box into the free area. */
  part: { x?: number; y?: number; w: number; h: number };
  /** The whole area as fractions of that box. */
  area: { w: number; h: number };
};
type TestWindow = Window & {
  swCameraZoom?: () => ZoomReadout;
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
  swCameraPicture?: () => { stats: { drawn: number } | null };
  swCameraTimeline?: () => { census: { lanes: { camera: string; purpose: string }[] } | null };
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const zoomOf = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraZoom!());
const probe = (page: Page, lane: 'live' | 'recorded' = 'live') => page.evaluate((which) => (window as TestWindow).swCameraProbe?.(which) ?? null, lane);

async function drawing(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
}

/** The moving object's box in a probe (the still object's is narrower). */
const walker = (p: BoxProbe | null) => p?.boxes.find((box) => Math.abs(box.picture[2] - WALKER[2]) < 0.01);

/**
 * The line a moving box is drawn at on this probe's canvas, in its pixels: the tier's, from the width the whole picture
 * is drawn at in CSS px (the level times the box when zoomed).
 */
const tierLine = (p: BoxProbe) => {
  const tier = boxTier(p.width / p.ratio / (p.view?.w ?? 1));
  return tier ? BOX.stroke[tier] * p.ratio : 0;
};
/** The line of a faint (still) box: the tier's line less 1 px, never under 1 px. */
const faintLine = (p: BoxProbe) => {
  const tier = boxTier(p.width / p.ratio / (p.view?.w ?? 1));
  return tier ? Math.max(1, BOX.stroke[tier] - 1) * p.ratio : 0;
};

/** A live probe with the moving object's box drawn whole, at full strength, with its line's ink where it was drawn. */
async function boxDrawn(page: Page, message: string): Promise<BoxProbe> {
  let last: BoxProbe | null = null;
  const drawn = (p: BoxProbe | null) => { const box = walker(p); return !!p?.reference && !!box && box.line === tierLine(p!) && box.ink.length >= 2 && box.ink.every(Boolean); };
  for (const until = Date.now() + 30_000; Date.now() < until && !drawn(last); await page.waitForTimeout(100)) last = await probe(page);
  expect(drawn(last), `${message}: last probe ${JSON.stringify(last)}`).toBe(true);
  return last!;
}

/**
 * Told against the picture alone (a probe without it tells nothing), at least one box drawn with its line's ink found on
 * two or more of its sides, and on none found missing.
 */
const inked = (p: BoxProbe | null) => !!p?.reference && p.boxes.some((box) => box.ink.length >= 2 && box.ink.every(Boolean));
function expectInked(p: BoxProbe | null, where: string) {
  expect(inked(p), `${where}: a box with its ink on two or more sides: ${JSON.stringify(p)}`).toBe(true);
}

/** Each box drawn where the view puts it: its place in the picture, through the view, in canvas pixels. */
function expectPlacedThroughView(p: BoxProbe, where: string) {
  const v = p.view ?? { x: 0, y: 0, w: 1, h: 1 };
  for (const box of p.boxes) {
    const [x, y, w, h] = box.picture;
    const expected = [(x - v.x) / v.w * p.width, (y - v.y) / v.h * p.height, w / v.w * p.width, h / v.h * p.height];
    box.canvas.forEach((value, i) => expect(Math.abs(value - expected[i]), `${where}: canvas[${i}] ${value} against ${expected[i]}`).toBeLessThan(1.5));
  }
}

/** The part of the picture the worker draws at a zoom: the canvas holds only what the picture area shows. */
const viewAt = (z: ZoomReadout, zoom: Zoom = z) => viewOf(zoom, z.part.x === undefined ? null : { x: z.part.x, y: z.part.y!, w: z.part.w, h: z.part.h });

/** Fractions of the picture's box for a point of the window. */
const inBox = (z: ZoomReadout, x: number, y: number) => ({ x: (x - z.box.left) / z.box.width, y: (y - z.box.top) / z.box.height });

/** A drag with the mouse from one point of the window to another, in whole pixels, in steps. */
async function drag(page: Page, from: { x: number; y: number }, to: { x: number; y: number }, release = true) {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 6; i++) await page.mouse.move(Math.round(from.x + ((to.x - from.x) * i) / 6), Math.round(from.y + ((to.y - from.y) * i) / 6));
  if (release) await page.mouse.up();
}

/** Waits until the zoom shown is `expected`. */
async function zoomIs(page: Page, expected: Zoom, message: string) {
  await expect.poll(async () => {
    const z = await zoomOf(page);
    return Math.abs(z.level - expected.level) < 1e-6 && Math.abs(z.x - expected.x) < 1e-6 && Math.abs(z.y - expected.y) < 1e-6;
  }, { timeout: 5_000, message }).toBe(true);
}

/** The zoom once it has stopped changing. */
async function settled(page: Page): Promise<ZoomReadout> {
  let last = await zoomOf(page);
  await expect.poll(async () => {
    await page.waitForTimeout(250);
    const now = await zoomOf(page);
    const same = now.level === last.level && now.x === last.x && now.y === last.y;
    last = now;
    return same;
  }, { intervals: [250], timeout: 5_000 }).toBe(true);
  return last;
}

/**
 * A point of the picture as it is now (by default `CLEAR`, away from every box), in whole pixels of the window (on a
 * phone it moves up with the panel).
 */
async function middle(page: Page, fx: number = CLEAR.x, fy: number = CLEAR.y) {
  const { box } = await zoomOf(page);
  return { x: Math.round(box.left + box.width * fx), y: Math.round(box.top + box.height * fy) };
}

/** A selection around the box's place in the picture, as whole pixels of the window. */
function aroundBox(z: ZoomReadout, p: BoxProbe) {
  const [x, y, w, h] = walker(p)!.picture;
  const cx = x + w / 2, cy = y + h / 2;
  const clamp = (v: number) => Math.min(0.98, Math.max(0.02, v));
  return {
    from: { x: Math.round(z.box.left + clamp(cx - w * 1.2) * z.box.width), y: Math.round(z.box.top + clamp(cy - h * 0.9) * z.box.height) },
    to: { x: Math.round(z.box.left + clamp(cx + w * 1.2) * z.box.width), y: Math.round(z.box.top + clamp(cy + h * 0.9) * z.box.height) },
  };
}

/**
 * Page errors and console errors, from before the first page load. WebKit logs a media socket the screen closes
 * before it has opened (leaving a camera, or a reload, while it connects) as an error; in WebKit, and for the fixture's
 * media socket only, that one is let through.
 */
function errorsOf(page: Page, browserName: string, origin: string) {
  const errors: string[] = [];
  const media = `${origin.replace(/^https:/, 'wss:')}/v0/media?`;
  const closedEarly = (text: string) => browserName === 'webkit' && text.includes(media)
    && text.endsWith('WebSocket is closed before the connection is established.');
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    if (message.type() === 'error' && !closedEarly(message.text())) errors.push(`console: ${message.text()}`);
  });
  return errors;
}

/**
 * How long after the last release on the picture the panel attribute changed, measured in the page: the release and
 * the change are both timed there, so the test's own round trips do not count.
 */
async function panelDelay(page: Page, act: () => Promise<void>) {
  await page.evaluate(() => {
    const w = window as unknown as { swPanelTiming?: { up: number; changed: number | null } };
    const timing = { up: 0, changed: null as number | null };
    w.swPanelTiming = timing;
    const screen = document.querySelector('[data-camera-screen]')!;
    const before = screen.getAttribute('data-panel');
    addEventListener('pointerup', () => { timing.up = performance.now(); }, { capture: true });
    new MutationObserver((_, observer) => {
      if (screen.getAttribute('data-panel') !== before && timing.changed === null) { timing.changed = performance.now(); observer.disconnect(); }
    }).observe(screen, { attributes: true, attributeFilter: ['data-panel'] });
  });
  await act();
  return page.evaluate(() => new Promise<number>((resolve, reject) => {
    const started = performance.now();
    const check = () => {
      const timing = (window as unknown as { swPanelTiming: { up: number; changed: number | null } }).swPanelTiming;
      if (timing.changed !== null) resolve(timing.changed - timing.up);
      else if (performance.now() - started > 5_000) reject(new Error('the panel did not change'));
      else setTimeout(check, 10);
    };
    check();
  }));
}

type Place = [number, number, number, number];
const WALKER: Place = [0.3, 0.35, 0.16, 0.3];
/**
 * Wide and short, above the walker: its faint 1 px line crosses much of the picture, so somewhere along each side the
 * picture is far enough from the line's green for the probe to tell (over a green patch a faint green line cannot be).
 */
const STILL: Place = [0.21, 0.18, 0.37, 0.14];
/** Footage this long after the analysis starts has the still object held (drawn faint) on every recorded picture. */
const STILL_HELD_US = 45 * SEC;
/**
 * A point of the picture clear of every scripted box (the walker sways across x 0.30 to 0.58 at y 0.35 to 0.65, the
 * still box lies above it): taps and clicks for the panel and the zoom go here, since a press on a box opens its event.
 * Near the middle, so the panel moving the picture between the two clicks of a double moves it little.
 */
const CLEAR = { x: 0.68, y: 0.5 } as const;

/**
 * Two objects for the whole run: one that moves to and fro, so it is never "not moving" (drawn faint), and one that
 * never moves. The server stores samples about a second apart and a moving box is drawn at most 600 ms past its last
 * one, so a recorded still picture can rightly have no box for the moving object; the still one is held at its last
 * box once it has kept still for 30 s, so from then on every recorded picture has its box (camera-playback.spec).
 */
function objects(t0: number): ScriptedBox[] {
  const legs: ScriptedBox[] = [];
  const b: Place = [WALKER[0] + 0.12, WALKER[1], WALKER[2], WALKER[3]];
  for (let i = 0; i < 40; i++) legs.push({ from_us: t0 + i * 20 * SEC, to_us: t0 + (i + 1) * 20 * SEC, from: i % 2 ? b : WALKER, to: i % 2 ? WALKER : b });
  return [...legs, { from_us: t0, to_us: t0 + 800 * SEC, from: STILL, to: STILL }];
}

test.describe('zooming into the camera picture', () => {
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let ids: string[];
  let t0 = 0;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // The server's idle close of a paused lane is shortened to 2 s (its test switch), for the drained recorded lane.
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true, serverEnv: { SW_TEST_LANE_IDLE_MS: '2000' } });
    cookie = await fixture.sessionCookie();
    ids = fixture.cameras.map(({ id }) => id);
    t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis(objects(t0));
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(browser: Browser, options: Parameters<Browser['newContext']>[0] = {}): Promise<{ context: BrowserContext; page: Page; errors: string[] }> {
    const browserName = browser.browserType().name();
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, ...options });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    return { context, page, errors: errorsOf(page, browserName, fixture.origin) };
  }

  test('a drag zooms so the selection fills the picture at the camera’s proportions, and the box over the object moves and scales with it', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const before = await boxDrawn(page, 'box drawn at 1×');
    // 1440 × 900 under Fill: a tenth of the width is cut off.
    expect(before.view).toEqual(viewAt(await zoomOf(page)));
    expect(before.view!.w).toBeCloseTo(0.9, 6);
    expectPlacedThroughView(before, 'at 1×');

    const z1 = await zoomOf(page);
    expect(z1).toMatchObject({ level: 1, x: 0, y: 0, zoomed: false });
    const { from, to } = aroundBox(z1, before);
    await drag(page, from, to, false);
    // The selection is drawn while the button is held, kept inside the picture, and nothing is zoomed yet.
    const held = await zoomOf(page);
    expect(held.selecting).toBe(true);
    expect(held.selection).toMatchObject({ left: Math.min(from.x, to.x) - z1.box.left, width: Math.abs(to.x - from.x) });
    expect(held.level).toBe(1);
    await expect(page.locator('[data-zoom-selection]')).toBeVisible();
    await page.mouse.up();
    await expect(page.locator('[data-zoom-selection]')).toHaveCount(0);

    const expected = zoomToSelection({ level: 1, x: 0, y: 0 }, { ...inBoxRect(z1, from, to) }, z1.max, z1.area);
    // The selection is widened on its shorter side to the camera's proportions: the level is one over its longer side.
    const sel = inBoxRect(z1, from, to);
    expect(expected.level).toBeCloseTo(Math.min(z1.max, 1 / Math.max((sel.x1 - sel.x0) / z1.area.w, (sel.y1 - sel.y0) / z1.area.h)), 9);
    await zoomIs(page, expected, 'zoomed to the selection');
    // A drag is not a tap: the panel stayed down.
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');

    // The media worker draws that part, into a canvas of the same size, with the box placed through it and drawn at
    // its usual line width, its ink where it was placed, and larger by the zoom.
    let after: BoxProbe | null = null;
    const drawnZoomed = (p: BoxProbe | null) => !!p?.view && Math.abs(p.view.x - viewAt(z1, expected)!.x) < 1e-9 && Math.abs(p.view.w - viewAt(z1, expected)!.w) < 1e-9 &&
      p.reference && !!walker(p) && walker(p)!.ink.length >= 2 && walker(p)!.ink.every(Boolean);
    for (const until = Date.now() + 10_000; Date.now() < until && !drawnZoomed(after); await page.waitForTimeout(100)) after = await probe(page);
    expect(drawnZoomed(after), `the worker draws the zoom with the box: last probe ${JSON.stringify(after)}`).toBe(true);
    const zoomedProbe = after!;
    expect([zoomedProbe.width, zoomedProbe.height]).toEqual([before.width, before.height]);
    expectPlacedThroughView(zoomedProbe, 'zoomed');
    // At the tier of the zoomed picture's drawn width (large from 1280 px): screen-size, not the zoom's times.
    expect(walker(zoomedProbe)!.line).toBe(tierLine(zoomedProbe));
    expect(walker(zoomedProbe)!.line).toBe(2.5);
    const scale = walker(zoomedProbe)!.canvas[2] / walker(before)!.canvas[2];
    expect(Math.abs(scale - expected.level), `drawn ${scale}× larger at ${expected.level}×`).toBeLessThan(0.05);

    // A second drag inside the zoomed picture zooms further, inside what is shown.
    const z2 = await zoomOf(page);
    const inner = { from: { x: Math.round(z2.box.left + z2.box.width * 0.4), y: Math.round(z2.box.top + z2.box.height * 0.4) },
      to: { x: Math.round(z2.box.left + z2.box.width * 0.6), y: Math.round(z2.box.top + z2.box.height * 0.55) } };
    await drag(page, inner.from, inner.to);
    await zoomIs(page, zoomToSelection(z2, inBoxRect(z2, inner.from, inner.to), z2.max, z2.area), 'zoomed further');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('⌘ or Ctrl with the wheel zooms around the pointer; the wheel moves a zoomed picture and leaves the whole picture alone', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const z0 = await zoomOf(page);
    const at = { x: Math.round(z0.box.left + z0.box.width * 0.3), y: Math.round(z0.box.top + z0.box.height * 0.65) };
    await page.mouse.move(at.x, at.y);

    // A plain wheel at 1× does nothing to the picture.
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(300);
    expect((await zoomOf(page)).level).toBe(1);

    // A small zoom just past 1× is said as one, and its chip never says 1.0×; leaving it is said too.
    await page.keyboard.down('Control');
    await page.mouse.wheel(0, -3);
    await page.keyboard.up('Control');
    const small = await settled(page);
    expect(small.level).toBeGreaterThan(1);
    expect(small.level).toBeLessThan(1.05);
    await expect(page.getByRole('button', { name: 'Reset zoom' })).toContainText(/1\.0[1-5]×/);
    await expect(page.locator('[data-zoom-announcement]')).toHaveText(/^Zoomed to 1\.0[1-5]×$/);
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-zoom-announcement]')).toHaveText('Zoom reset');
    await settled(page);

    const point = inBox(z0, at.x, at.y);
    const under = pictureAt(z0, point);
    for (const key of ['Control', 'Meta']) {
      await page.keyboard.down(key);
      await page.mouse.wheel(0, -150);
      await page.keyboard.up(key);
      await expect.poll(async () => (await zoomOf(page)).level, { message: `${key} + wheel zooms in` }).toBeGreaterThan(key === 'Control' ? 1.2 : 1.5);
      const z = await zoomOf(page);
      const now = pictureAt(z, inBox(z, at.x, at.y));
      expect(Math.abs(now.x - under.x), `${key}: the point under the pointer stays across`).toBeLessThan(1e-3);
      expect(Math.abs(now.y - under.y), `${key}: and down`).toBeLessThan(1e-3);
    }
    // The worker draws the same part.
    await expect.poll(async () => (await probe(page))?.view?.w ?? 1).toBeCloseTo(viewAt(await zoomOf(page))!.w, 6);
    await expect.poll(async () => inked(await probe(page)), { timeout: 15_000, message: 'the live lane draws a box in the zoom' }).toBe(true);

    // A plain wheel now moves it down; Shift moves it sideways.
    const z1 = await zoomOf(page);
    await page.mouse.wheel(0, 60);
    await expect.poll(async () => (await zoomOf(page)).y).toBeCloseTo(Math.min(1 - 1 / z1.level, z1.y + 60 / z1.box.height / z1.level), 6);
    const z2 = await zoomOf(page);
    await page.keyboard.down('Shift');
    await page.mouse.wheel(0, -80);
    await page.keyboard.up('Shift');
    await expect.poll(async () => (await zoomOf(page)).x).toBeLessThan(z2.x);
    expect((await zoomOf(page)).level).toBeCloseTo(z1.level, 9);

    // ⌘ + drag on a Mac (Ctrl + drag elsewhere) moves it by hand.
    const apple = await page.evaluate(() => /mac|iphone|ipad/i.test(navigator.platform));
    const hand = apple ? 'Meta' : 'Control';
    const z3 = await zoomOf(page);
    await page.keyboard.down(hand);
    await drag(page, at, { x: at.x + 60, y: at.y });
    await page.keyboard.up(hand);
    await expect.poll(async () => (await zoomOf(page)).x).toBeCloseTo(Math.max(0, z3.x - 60 / z3.box.width / z3.level), 6);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    if (apple) {
      // On a Mac Ctrl with the main button is a secondary click: no move, no selection, no tap.
      const z4 = await zoomOf(page);
      await page.keyboard.down('Control');
      await drag(page, at, { x: at.x + 60, y: at.y + 40 });
      await page.mouse.click(at.x, at.y);
      await page.keyboard.up('Control');
      await page.waitForTimeout(400);
      expect(await zoomOf(page)).toMatchObject({ level: z4.level, x: z4.x, y: z4.y, selecting: false });
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    }
    expect(errors).toEqual([]);
    await context.close();
  });

  test('⌘↑ and ⌘↓ (Ctrl off a Mac) zoom in and out around the centre, repeating while held; down to 1× is a reset', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const apple = await page.evaluate(() => /mac|iphone|ipad/i.test(navigator.platform));
    const hand = apple ? 'Meta' : 'Control';
    const announcement = page.locator('[data-zoom-announcement]');
    const centre = (z: ZoomReadout) => pictureAt(z, { x: 0.5, y: 0.5 });
    await page.locator('main[data-screen]').focus();
    const withHand = async (keys: () => Promise<void>) => {
      await page.keyboard.down(hand);
      await keys();
      await page.keyboard.up(hand);
    };

    // Twice in, one wheel notch each, around the centre; the live region says it.
    await withHand(async () => {
      await page.keyboard.press('ArrowUp');
      await page.keyboard.press('ArrowUp');
    });
    const z2 = await settled(page);
    expect(z2.level).toBeCloseTo(KEY_ZOOM_STEP ** 2, 6);
    expect(centre(z2).x).toBeCloseTo(0.5, 6);
    expect(centre(z2).y).toBeCloseTo(0.5, 6);
    await expect(announcement).toHaveText(/^Zoomed to /);
    // Twice out: back to 1×, a reset, said.
    await withHand(async () => {
      await page.keyboard.press('ArrowDown');
      await page.keyboard.press('ArrowDown');
    });
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    expect((await settled(page)).level).toBe(1);
    await expect(announcement).toHaveText('Zoom reset');

    // Held, the key repeats: three presses' worth from one held ↑.
    await withHand(async () => {
      for (let i = 0; i < 3; i++) await page.keyboard.down('ArrowUp');
      await page.keyboard.up('ArrowUp');
    });
    expect((await settled(page)).level).toBeCloseTo(KEY_ZOOM_STEP ** 3, 6);
    // ⌘↓ held stops at 1×.
    await withHand(async () => {
      for (let i = 0; i < 6; i++) await page.keyboard.down('ArrowDown');
      await page.keyboard.up('ArrowDown');
    });
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    // Plain ↑ is no zoom.
    await page.keyboard.press('ArrowUp');
    await page.waitForTimeout(300);
    expect((await zoomOf(page)).level).toBe(1);

    // In and straight out again, well inside the 400 ms a zoom takes to settle (reduced motion, so each is shown at
    // once): going in and coming out are both said, as they happen.
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await settled(page);
    await page.evaluate(() => {
      const region = document.querySelector('[data-zoom-announcement]')!;
      const said: string[] = [];
      (window as unknown as { swSaid: string[] }).swSaid = said;
      new MutationObserver(() => said.push(region.textContent ?? '')).observe(region, { childList: true, characterData: true, subtree: true });
    });
    await withHand(async () => {
      await page.keyboard.press('ArrowUp');
      await page.keyboard.press('ArrowDown');
    });
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await page.waitForTimeout(600);
    expect(await page.evaluate(() => (window as unknown as { swSaid: string[] }).swSaid)).toEqual(['Zoomed in', 'Zoom reset']);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a drag ends where it is when the picture loses its pointer or the window loses focus, and the next drag works', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    await page.evaluate(() => {
      document.querySelector('.stage')!.addEventListener('pointerdown', (event) => {
        (window as Window & { swLastPointer?: number }).swLastPointer = (event as PointerEvent).pointerId;
      });
    });
    const from = await middle(page, 0.3, 0.3), to = await middle(page, 0.55, 0.5);
    // The picture loses the pointer mid-drag (its capture released), and the button is let go outside the picture.
    await drag(page, from, to, false);
    expect((await zoomOf(page)).selecting).toBe(true);
    await page.evaluate(() => {
      const id = (window as Window & { swLastPointer?: number }).swLastPointer!;
      document.querySelector('.stage')!.releasePointerCapture(id);
    });
    // (WebKit tells the page with the pointer's next event.)
    await page.mouse.move(3, 3);
    await expect.poll(async () => (await zoomOf(page)).selecting, { message: 'capture lost ends the selection' }).toBe(false);
    await expect(page.locator('[data-zoom-selection]')).toHaveCount(0);
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect((await zoomOf(page)).level).toBe(1);
    // The next drag is taken and zooms.
    await drag(page, from, to);
    await expect.poll(async () => (await zoomOf(page)).zoomed).toBe(true);
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    // The window loses focus mid-drag: the selection goes, and letting go does nothing.
    await drag(page, from, to, false);
    expect((await zoomOf(page)).selecting).toBe(true);
    await page.evaluate(() => window.dispatchEvent(new Event('blur')));
    await expect.poll(async () => (await zoomOf(page)).selecting, { message: 'the window losing focus ends the selection' }).toBe(false);
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect((await zoomOf(page)).level).toBe(1);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('Esc goes one step per press: the selection being dragged, the zoom, the panel, then the grid; Reset, double-click and taps', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const z0 = await zoomOf(page);
    const mid = { x: Math.round(z0.box.left + z0.box.width * CLEAR.x), y: Math.round(z0.box.top + z0.box.height * CLEAR.y) };
    const announcement = page.locator('[data-zoom-announcement]');

    // At 1× a click on the picture does nothing (a finger's tap: "with fingers" below).
    await page.mouse.click(mid.x, mid.y);
    await page.waitForTimeout(600);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');

    // A click still waiting for a second one when Esc or T takes the panel down is dropped: it does not bring the panel
    // back when its wait ends. Each key is pressed until it lands inside the wait (a loaded machine may be slower).
    // (Only while taps wait for a second one: with double-tap zoom off a tap acts at once.)
    if (DOUBLE_TAP_ZOOM) {
      for (const key of ['Escape', 't']) {
        let caught = false;
        for (let attempt = 0; attempt < 5 && !caught; attempt++) {
          await page.keyboard.press('t');
          await expect(screen(page)).toHaveAttribute('data-panel', 'up');
          await page.evaluate((key) => {
            const w = window as unknown as { swKeyWhileTap?: boolean | null; swCameraZoom?: () => { pendingTap: boolean } };
            w.swKeyWhileTap = null;
            addEventListener('keydown', (event) => { if (event.key === key && w.swKeyWhileTap === null) w.swKeyWhileTap = !!w.swCameraZoom?.().pendingTap; }, { capture: true });
          }, key);
          await page.mouse.click(mid.x, mid.y);
          await page.keyboard.press(key);
          caught = await page.evaluate(() => (window as unknown as { swKeyWhileTap?: boolean | null }).swKeyWhileTap === true);
          await page.waitForTimeout(500);
          if (caught) await expect(screen(page), `${key} inside the click's wait`).toHaveAttribute('data-panel', 'down');
          else if (!page.url().startsWith(`${fixture.origin}/camera/`)) {
            // Too late: the click took the panel down first and Esc went on to the grid.
            await page.goto(`${fixture.origin}/camera/${ids[0]}`);
            await drawing(page);
          } else if (await screen(page).getAttribute('data-panel') === 'up') await page.keyboard.press('t');
          await expect(screen(page)).toHaveAttribute('data-panel', 'down');
        }
        expect(caught, `${key} pressed while a click waited`).toBe(true);
      }
    }

    // At 1× a double-click zooms to 2.5× centred where it is, and leaves the panel as it was.
    if (DOUBLE_TAP_ZOOM) {
      await expectDoubleZoomsIn(page, (x, y) => page.mouse.dblclick(x, y));
      await page.getByRole('button', { name: 'Reset zoom' }).click();
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
      await settled(page);
    } else await expectDoubleDoesNotZoom(page, (x, y) => page.mouse.dblclick(x, y));

    // Zoomed by a drag; the Reset chip shows the level; the live region says it.
    const zoomIn = async () => {
      const z = await zoomOf(page);
      // An area clear of the boxes, so a click on the zoomed picture is not a press on a box.
      await drag(page, { x: Math.round(z.box.left + z.box.width * 0.65), y: Math.round(z.box.top + z.box.height * 0.7) },
        { x: Math.round(z.box.left + z.box.width * 0.9), y: Math.round(z.box.top + z.box.height * 0.9) });
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
      await expect.poll(async () => (await zoomOf(page)).zoomed).toBe(true);
      return settled(page);
    };
    const zoomedTo = await zoomIn();
    const reset = page.getByRole('button', { name: 'Reset zoom' });
    await expect(reset).toBeVisible();
    await expect(reset).toContainText('Reset');
    await expect(reset).toContainText('×');
    await expect(announcement).toHaveText(/^Zoomed to \d+(\.\d)?×$/);
    expect(zoomedTo.level).toBeGreaterThan(1);
    // The chip takes a click with the panel down, under the overlay's row of controls (whose scrim reaches over it).
    expect(await screen(page).getAttribute('data-panel')).toBe('down');
    await reset.click({ timeout: 5_000 });
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await zoomIn();

    // Zoomed, a click does nothing either. T brings the timeline up.
    const zoomed = await zoomOf(page);
    const inside = { x: Math.round(zoomed.box.left + zoomed.box.width * 0.5), y: Math.round(zoomed.box.top + zoomed.box.height * 0.6) };
    await page.mouse.click(inside.x, inside.y);
    await page.waitForTimeout(600);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    if (DOUBLE_TAP_ZOOM) {
      // A double-click resets the zoom and leaves the panel as it was.
      await page.mouse.dblclick(inside.x, inside.y);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(announcement).toHaveText('Zoom reset');
    } else {
      // A double-click is two clicks: the zoom and the timeline stay.
      await page.mouse.dblclick(inside.x, inside.y);
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    }

    // The Reset chip resets.
    await zoomIn();
    await reset.click();
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await expect(reset).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');

    // Two presses at once: the first resets the zoom, the second closes the panel, not a second reset.
    await zoomIn();
    await page.keyboard.press('Escape');
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);

    // A press held still is not a selection: Esc resets the zoom, and the press let go is not a tap.
    await zoomIn();
    const still = await middle(page, 0.4, 0.4);
    await page.mouse.move(still.x, still.y);
    await page.mouse.down();
    expect((await zoomOf(page)).selecting).toBe(false);
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await page.mouse.up();
    await page.waitForTimeout(400);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');

    // Esc, one step per press, with the panel up and the picture zoomed.
    const level = (await zoomIn()).level;
    const z = await zoomOf(page);
    await drag(page, { x: Math.round(z.box.left + z.box.width * 0.2), y: Math.round(z.box.top + z.box.height * 0.2) },
      { x: Math.round(z.box.left + z.box.width * 0.5), y: Math.round(z.box.top + z.box.height * 0.5) }, false);
    expect((await zoomOf(page)).selecting).toBe(true);
    await page.keyboard.press('Escape');
    // 1: the selection goes; nothing else changes, and letting go does nothing.
    await expect(page.locator('[data-zoom-selection]')).toHaveCount(0);
    await page.mouse.up();
    await page.waitForTimeout(400);
    expect((await zoomOf(page)).level).toBeCloseTo(level, 9);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    // 2: the zoom resets; the panel stays.
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    await page.waitForTimeout(300);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    // 3: the panel goes down.
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    // 4: the grid.
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('Esc with a selection being dragged and a dock menu open: the selection goes first, the menu stays; the next Esc closes the menu', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    const save = page.locator('[data-save]');
    await expect(save).toBeEnabled({ timeout: 30_000 });
    const z = await zoomOf(page);
    // A selection dragged with the button still held, then E opens Save clip over it.
    await drag(page, { x: Math.round(z.box.left + z.box.width * 0.2), y: Math.round(z.box.top + z.box.height * 0.2) },
      { x: Math.round(z.box.left + z.box.width * 0.5), y: Math.round(z.box.top + z.box.height * 0.5) }, false);
    expect((await zoomOf(page)).selecting).toBe(true);
    await page.keyboard.press('e');
    const menu = page.locator('[data-dock-menu="save"]');
    await expect(menu).toBeVisible();
    // 1: the selection goes, and the menu stays open; letting go then zooms nothing.
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-zoom-selection]')).toHaveCount(0);
    expect((await zoomOf(page)).selecting).toBe(false);
    await expect(menu).toBeVisible();
    await page.mouse.up();
    await page.waitForTimeout(400);
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    // 2: the menu closes, its focus back on Save clip; the panel stays up.
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(save).toBeFocused();
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('the zoom is kept while the screen shows the camera, through recorded footage, where the recorded lane draws the same part; a change of view resets it', async ({ browser }) => {
    test.setTimeout(150_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const zoomIn = async () => {
      const z0 = await zoomOf(page);
      await drag(page, { x: Math.round(z0.box.left + z0.box.width * 0.2), y: Math.round(z0.box.top + z0.box.height * 0.25) },
        { x: Math.round(z0.box.left + z0.box.width * 0.6), y: Math.round(z0.box.top + z0.box.height * 0.5) });
      await expect.poll(async () => (await zoomOf(page)).zoomed).toBe(true);
      await page.waitForTimeout(300);
      return zoomOf(page);
    };
    const kept = await zoomIn();

    // Recorded: Space pauses a moment back on the recorded lane, which draws the same part. Paused where the still
    // object is held, so the recorded picture has a box.
    await expect.poll(async () => (await fixture.api<Info>('GET', '/info')).value.now_us - t0, { timeout: 60_000, intervals: [1_000] })
      .toBeGreaterThan(STILL_HELD_US);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
    let recorded: BoxProbe | null = null;
    for (const until = Date.now() + 15_000; Date.now() < until; await page.waitForTimeout(100)) {
      recorded = await probe(page, 'recorded');
      if (recorded?.view && recorded.view.x === viewAt(kept)!.x && recorded.view.y === viewAt(kept)!.y && inked(recorded)) break;
    }
    expect(recorded?.view, `the recorded lane draws the zoom: ${JSON.stringify(recorded)}`).toEqual(viewAt(kept));
    recorded = recorded!;
    expectInked(recorded, 'recorded');
    expectPlacedThroughView(recorded, 'recorded');
    expect((await zoomOf(page)).level).toBe(kept.level);

    // The held picture at a new size: drawn again from its frame, its boxes placed for the new canvas and drawn there.
    await page.setViewportSize({ width: 1200, height: 800 });
    let resized: BoxProbe | null = null;
    const still = (p: BoxProbe | null) => p?.boxes.find((box) => Math.abs(box.picture[2] - STILL[2]) < 0.01);
    for (const until = Date.now() + 10_000; Date.now() < until; await page.waitForTimeout(100)) {
      resized = await probe(page, 'recorded');
      if (resized && resized.width !== recorded.width && inked(resized) && still(resized)) break;
    }
    expect(resized?.width, 'the recorded canvas has the new size').not.toBe(recorded.width);
    expectInked(resized, 'recorded, resized');
    expectPlacedThroughView(resized!, 'recorded, resized');
    // The still object's box, held faint, keeps its line at the new size: the tier's line less 1 px.
    expect(still(resized), `the still box at the new size: ${JSON.stringify(resized)}`).toMatchObject({ line: faintLine(resized!) });
    expect(still(resized)!.alpha).toBeLessThan(1);
    await page.setViewportSize({ width: 1440, height: 900 });

    // The server closes the paused lane after 2 s here (its idle close, shortened): the lane has ended and drained,
    // and a change of zoom still draws the picture on screen again, through the new view, with its box.
    await expect.poll(async () => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.().census?.lanes ?? []))
      .filter((lane) => lane.camera === ids[0] && lane.purpose.startsWith('archive')), { timeout: 15_000, message: 'the idle close' }).toEqual([]);
    // Zoomed out a step around the still object's middle, so its box stays whole on the canvas.
    const zd = await zoomOf(page);
    const [sx, sy, sw, sh] = STILL;
    await page.mouse.move(Math.round(zd.box.left + (sx + sw / 2 - zd.x) * zd.level * zd.box.width),
      Math.round(zd.box.top + (sy + sh / 2 - zd.y) * zd.level * zd.box.height));
    await page.keyboard.down('Control');
    await page.mouse.wheel(0, 60);
    await page.keyboard.up('Control');
    const rezoomed = await settled(page);
    expect(rezoomed.level).toBeLessThan(zd.level);
    expect(rezoomed.zoomed).toBe(true);
    let drained: BoxProbe | null = null;
    for (const until = Date.now() + 10_000; Date.now() < until; await page.waitForTimeout(100)) {
      drained = await probe(page, 'recorded');
      if (drained?.view && Math.abs(drained.view.w - viewAt(rezoomed)!.w) < 1e-9 && inked(drained)) break;
    }
    expect(drained?.view?.w, 'the recorded lane has the new view').toBeCloseTo(viewAt(rezoomed)!.w, 9);
    expectInked(drained, 'recorded, drained, zoomed again');
    expectPlacedThroughView(drained!, 'recorded, drained, zoomed again');

    // A change of view resets it: to the grid by the back control and the same camera opened again is at 1×.
    await page.getByRole('link', { name: 'Back to the grid' }).click();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await page.locator(`[data-camera="${ids[0]}"]`).first().click();
    await expect(page).toHaveURL(new RegExp(`/camera/${ids[0]}`));
    await drawing(page);
    expect((await zoomOf(page)).level).toBe(1);
    // Zoomed again, then another camera by its number key and back by this one's: 1× again.
    await zoomIn();
    // The number key for a camera, from the grid's order: the key for the camera on screen does nothing.
    const byNumberKey = async (id: string) => {
      for (const key of ['1', '2']) {
        await page.locator('main[data-screen]').focus();
        await page.keyboard.press(key);
        try {
          await expect(page).toHaveURL(new RegExp(`/camera/${id}`), { timeout: 2_000 });
          return;
        } catch { /* the other key */ }
      }
      throw new Error(`no number key opens ${id}`);
    };
    await byNumberKey(ids[1]);
    await drawing(page);
    expect((await zoomOf(page)).level).toBe(1);
    await byNumberKey(ids[0]);
    await drawing(page);
    expect((await zoomOf(page)).level).toBe(1);
    // In memory only: zoomed, a reload starts at 1×.
    await zoomIn();
    await page.reload();
    await drawing(page);
    expect((await zoomOf(page)).level).toBe(1);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('touch: a pinch zooms around the fingers, one finger moves the zoomed picture, a tap still brings the panel, a double-tap zooms in at 1× and resets a zoom', async ({ browser, browserName }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser, { viewport: { width: 390, height: 844 }, hasTouch: true });
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    // Held upright it opens with the timeline up: down first, for the picture alone.
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await page.locator('[data-timeline-button]').tap();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await settled(page);
    const z0 = await zoomOf(page);
    // Clear of the boxes (a tap on a box opens its event), and far enough from the edges for a 3× pinch around it.
    const cx = Math.round(z0.box.left + z0.box.width * 0.8), cy = Math.round(z0.box.top + z0.box.height * 0.5);

    // A tap at 1× brings the panel up and takes it down, as before (held upright, the picture moves up with the panel).
    await page.touchscreen.tap(cx, cy);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    let at = await middle(page);
    await page.touchscreen.tap(at.x, at.y);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await settled(page);

    // At 1× a double-tap zooms to 2.5× centred where it is, and leaves the panel as it was.
    if (DOUBLE_TAP_ZOOM) {
      await expectDoubleZoomsIn(page, (x, y) => doubleTap(page, x, y));
      await page.getByRole('button', { name: 'Reset zoom' }).click();
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
      await settled(page);
    } else await expectDoubleDoesNotZoom(page, (x, y) => twoTaps(page, x, y));

    const fingers = await touchInput(page, browserName);
    const under = pictureAt(z0, inBox(z0, cx, cy));
    // Two fingers 40 px apart, around (cx, cy), spread to 120 px: 3×.
    await fingers.start([{ id: 1, x: cx - 20, y: cy }, { id: 2, x: cx + 20, y: cy }]);
    for (let i = 1; i <= 5; i++) await fingers.move([{ id: 1, x: cx - 20 - 8 * i, y: cy }, { id: 2, x: cx + 20 + 8 * i, y: cy }]);
    await fingers.end([{ id: 1, x: cx - 60, y: cy }, { id: 2, x: cx + 60, y: cy }]);
    await expect.poll(async () => (await zoomOf(page)).level).toBeCloseTo(3, 3);
    const z1 = await zoomOf(page);
    const now = pictureAt(z1, inBox(z1, cx, cy));
    expect(Math.abs(now.x - under.x)).toBeLessThan(2e-3);
    expect(Math.abs(now.y - under.y)).toBeLessThan(2e-3);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    // The picture has grown into the free area above and below it (30 December 2026).
    expect(z0.area.h).toBeGreaterThan(3);
    const canvas = (await page.locator('canvas[data-live-canvas]').boundingBox())!;
    expect(canvas.height).toBeCloseTo(z0.box.height * 3, -1);
    expect(canvas.width).toBeCloseTo(z0.box.width, 0);

    // One finger moves it.
    await fingers.start([{ id: 3, x: cx, y: cy }]);
    for (let i = 1; i <= 4; i++) await fingers.move([{ id: 3, x: cx + 10 * i, y: cy }]);
    await fingers.end([{ id: 3, x: cx + 40, y: cy }]);
    await expect.poll(async () => (await zoomOf(page)).x).toBeCloseTo(Math.max(0, z1.x - 40 / z1.box.width / z1.level), 4);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page.getByRole('button', { name: 'Reset zoom' })).toBeVisible();

    // Zoomed, a tap waits, then brings the panel up; two quick taps reset and leave the panel as it was.
    expectTapDelay(await panelDelay(page, () => page.touchscreen.tap(cx, cy)));
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await settled(page);
    at = await middle(page);
    if (DOUBLE_TAP_ZOOM) await doubleTap(page, at.x, at.y);
    else await twoTaps(page, at.x, at.y);
    // With double-tap zoom off the two taps are two taps: the zoom stays and the panel goes down and up again.
    await expect(screen(page)).toHaveAttribute('data-zoomed', DOUBLE_TAP_ZOOM ? 'false' : 'true');
    await page.waitForTimeout(500);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    expect(errors).toEqual([]);
    await context.close();
  });
});

/** A double-tap with a finger, the two taps in one page-side sequence, so they are inside 250 ms however busy the machine is. */
async function doubleTap(page: Page, x: number, y: number) {
  await page.evaluate(({ x, y }) => {
    const target = document.elementFromPoint(x, y)!;
    for (const [id, type] of [[201, 'pointerdown'], [201, 'pointerup'], [202, 'pointerdown'], [202, 'pointerup']] as const) {
      target.dispatchEvent(new PointerEvent(type, {
        pointerId: id, pointerType: 'touch', clientX: x, clientY: y, isPrimary: true, bubbles: true, cancelable: true,
        button: 0, buttons: type === 'pointerup' ? 0 : 1,
      }));
    }
  }, { x, y });
}

/**
 * Two quick finger taps as a person makes them, 120 ms apart; the second lands in the middle of the picture as it is
 * then, since a tap held upright moves the picture with the panel.
 */
async function twoTaps(page: Page, x: number, y: number) {
  await page.touchscreen.tap(x, y);
  await page.waitForTimeout(120);
  const at = await middle(page);
  await page.touchscreen.tap(at.x, at.y);
}

/** A tap's delay before the panel moves: with double-tap zoom on it waits 250 ms for a second one; off, it acts at once. */
function expectTapDelay(ms: number) {
  if (DOUBLE_TAP_ZOOM) expect(ms).toBeGreaterThanOrEqual(240);
  else expect(ms, 'a tap acts at once').toBeLessThan(150);
}

/** With double-tap zoom off, a double at 1× is two taps: no zoom, and the panel ends as it was. */
async function expectDoubleDoesNotZoom(page: Page, double: (x: number, y: number) => Promise<void>) {
  const z = await zoomOf(page);
  expect(z.level).toBe(1);
  const panel = await screen(page).getAttribute('data-panel');
  await double(Math.round(z.box.left + z.box.width * CLEAR.x), Math.round(z.box.top + z.box.height * CLEAR.y));
  await page.waitForTimeout(400);
  expect((await zoomOf(page)).level).toBe(1);
  expect(await screen(page).getAttribute('data-panel')).toBe(panel);
}

/** At 1×, a double (`double` at a point) zooms to 2.5× centred on that point, and the panel stays as it was. */
async function expectDoubleZoomsIn(page: Page, double: (x: number, y: number) => Promise<void>) {
  const z = await zoomOf(page);
  expect(z.level).toBe(1);
  const panel = await screen(page).getAttribute('data-panel');
  const x = Math.round(z.box.left + z.box.width * CLEAR.x), y = Math.round(z.box.top + z.box.height * CLEAR.y);
  const point = pictureAt(z, inBox(z, x, y));
  await double(x, y);
  await expect.poll(async () => (await zoomOf(page)).level).toBeCloseTo(2.5, 9);
  const zoomed = await settled(page);
  const centre = pictureAt(zoomed, { x: 0.5, y: 0.5 });
  expect(Math.abs(centre.x - point.x)).toBeLessThan(2e-3);
  expect(Math.abs(centre.y - point.y)).toBeLessThan(2e-3);
  await page.waitForTimeout(400);
  expect(await screen(page).getAttribute('data-panel')).toBe(panel);
}

/** Two corners of the window as a selection in fractions of the picture's box. */
function inBoxRect(z: ZoomReadout, from: { x: number; y: number }, to: { x: number; y: number }) {
  const a = inBox(z, from.x, from.y), b = inBox(z, to.x, to.y);
  return { x0: a.x, y0: a.y, x1: b.x, y1: b.y };
}

type Touch = { id: number; x: number; y: number };

/**
 * Touch input with several fingers: in Chrome real touches through the DevTools protocol; in WebKit pointer events
 * of type "touch" made in the page on the element under the first finger (Playwright has no multi-touch there).
 */
async function touchInput(page: Page, browserName: string) {
  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    const send = (type: string, touches: Touch[]) => cdp.send('Input.dispatchTouchEvent', {
      type, touchPoints: touches.map(({ id, x, y }) => ({ id, x, y, radiusX: 1, radiusY: 1, force: 1 })),
    } as never);
    let down: Touch[] = [];
    return {
      start: async (touches: Touch[]) => { down = touches; await send('touchStart', touches); },
      move: async (touches: Touch[]) => { down = touches; await send('touchMove', touches); },
      end: async (touches: Touch[]) => { await send('touchMove', touches); down = []; await send('touchEnd', down); },
    };
  }
  const dispatch = (type: string, touches: Touch[]) => page.evaluate(({ type, touches }) => {
    const target = document.querySelector('.stage')!;
    for (const { id, x, y } of touches) {
      target.dispatchEvent(new PointerEvent(type, {
        pointerId: 100 + id, pointerType: 'touch', clientX: x, clientY: y, isPrimary: false, bubbles: true, cancelable: true,
        button: type === 'pointermove' ? -1 : 0, buttons: type === 'pointerup' ? 0 : 1,
      }));
    }
  }, { type, touches });
  return {
    start: (touches: Touch[]) => dispatch('pointerdown', touches),
    move: (touches: Touch[]) => dispatch('pointermove', touches),
    end: async (touches: Touch[]) => { await dispatch('pointermove', touches); await dispatch('pointerup', touches); },
  };
}
