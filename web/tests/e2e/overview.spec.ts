import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import type { Info } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// The all-cameras timeline over the grid: a sheet that shrinks the grid, rows in the grid's order,
// coverage in one request per group of 16 cameras, the hover link to tiles, a click selecting the grid time,
// and with analysis the density strips. Against a loopback fixture server; every context goes through useLoopbackApp
// before its first page and every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is
// contacted. No picture or screenshot is taken: assertions read the DOM, the sheet's test hook and pixels of the
// sheet's own canvas, which draws no picture.

const S = 1_000_000;
/** `--sw-person` (orange). */
const PERSON = [255, 116, 0];

type Drawn = { kind: string; row: number | null; x: number; w: number; fill: string; cls: string | null };
type Overview = {
  requests: number; inFlight: number; failed: string[];
  painted: boolean; range: { startUs: number; endUs: number }; spanUs: number; following: boolean; nowUs: number; widthPx: number; rowPx: number; axisPx: number;
  rows: { id: string; loadedFrom: number | null }[];
  density: boolean; activityResolutionUs: number; activityLoaded: string[];
  drawn: Drawn[];
};
type TestWindow = Window & {
  __cspViolations?: string[];
  swDiagnostics?: boolean;
  swOverview?: () => Overview;
  swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> };
  swCameraPicture?: () => { pictured: boolean };
};

const overview = (page: Page) => page.evaluate(() => (window as TestWindow).swOverview?.() ?? null);

/**
 * Turns the diagnostics switch on before the page loads, and collects content-policy violations, page errors and
 * console errors (WebKit's report of a media socket closed while connecting, on leaving a screen, is not one).
 */
async function watch(page: Page, browserName: string, origin: string) {
  await page.addInitScript(() => {
    (window as TestWindow).swDiagnostics = true;
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const errors: string[] = [];
  const media = `${origin.replace(/^https:/, 'wss:')}/v0/media?`;
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() !== 'error') return;
    if (browserName === 'webkit' && text.includes(media) && text.endsWith('WebSocket is closed before the connection is established.')) return;
    errors.push(`console: ${text}`);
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

/** The grid area's box and every tile's, and the sheet's. */
function boxes(page: Page) {
  return page.evaluate(() => {
    const rect = (element: Element | null) => {
      if (!element) return null;
      const r = element.getBoundingClientRect();
      return { x: r.x, y: r.y, w: r.width, h: r.height, bottom: r.bottom };
    };
    return {
      area: rect(document.querySelector('[data-grid-area]'))!,
      sheet: rect(document.querySelector('[data-overview]')),
      tiles: [...document.querySelectorAll('a.tile')].map((tile) => ({ id: tile.getAttribute('data-camera')!, ...rect(tile)! })),
    };
  });
}

/** The point on the sheet's canvas, in page coordinates, for a row and a time. */
async function pointFor(page: Page, row: number, timeUs: number) {
  const o = (await overview(page))!;
  const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
  const x = ((timeUs - o.range.startUs) / (o.range.endUs - o.range.startUs)) * o.widthPx;
  return { x: canvas.x + x, y: canvas.y + o.axisPx + row * o.rowPx + o.rowPx / 2, o };
}

/**
 * Hovers each row at its left edge, middle and right edge, and checks the card's box lies inside the sheet's visible
 * box and below its header each time (the sheet measured once it has slid up into place).
 */
async function cardStaysInSheet(page: Page, rows: number) {
  const sheet = page.locator('[data-overview]');
  await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
  const box = (await sheet.boundingBox())!;
  const head = (await sheet.locator('.head').boundingBox())!;
  for (let row = 0; row < rows; row++) {
    for (const fraction of [0.01, 0.5, 0.99]) {
      const o = (await overview(page))!;
      const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
      await page.mouse.move(canvas.x + fraction * o.widthPx, canvas.y + o.axisPx + row * o.rowPx + o.rowPx / 2);
      const card = page.locator('[data-overview-card]');
      await expect(card).toBeVisible();
      await expect.poll(async () => {
        const c = (await card.boundingBox())!;
        return c.x >= box.x - 0.5 && c.y >= head.y + head.height - 0.5 && c.x + c.width <= box.x + box.width + 0.5 && c.y + c.height <= box.y + box.height + 0.5;
      }, { message: `card inside the sheet and under its header for row ${row} at ${fraction}` }).toBe(true);
    }
  }
}

test.describe('the all-cameras timeline over twenty cameras', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let recorded: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // One simulated camera recording, and nineteen that never answer (cheap: no picture, no recording).
    fixture = await RecorderFixture.start(1, 'h264');
    admin = await fixture.sessionCookie();
    recorded = fixture.cameras[0].id;
    const silent = await fixture.silentEndpoint();
    for (let i = 2; i <= 20; i++) await fixture.addCamera(`Camera ${i}`, silent, 'off');
    // Footage to click on.
    await new Promise((resolve) => setTimeout(resolve, 20_000));
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, browserName: string, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
    const policy = await watch(page, browserName, fixture.origin);
    const coverage: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname === '/v0/coverage') coverage.push(url.searchParams.get('cameras') ?? '');
    });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(20);
    await expect.poll(() => page.evaluate(() => Object.values((window as TestWindow).swGridPictures?.().cameras ?? {})
      .some((camera) => camera.pictured)), { timeout: 30_000 }).toBe(true);
    return { policy, coverage };
  }

  test('T opens a sheet that shrinks the grid, its rows in the grid’s order, with coverage for 20 cameras in two requests; Esc closes it', async ({ context, page, browserName }) => {
    const { policy, coverage } = await open(context, page, browserName);
    const before = await boxes(page);
    expect(before.sheet).toBeNull();
    // The button is in the top bar, among the grid's tools at the other end from Settings, with its shortcut; nothing of the grid's
    // is over the pictures.
    const button = page.locator('header.topbar [data-overview-toggle]');
    await expect(button).toBeVisible();
    await expect(button).toHaveAccessibleName('Show all-cameras timeline');
    await expect(button).toHaveAttribute('aria-keyshortcuts', 'T');
    await expect(button).toHaveAttribute('title', 'Show all-cameras timeline (T)');
    await expect(page.locator('[data-overview-toggle]')).toHaveCount(1);
    await expect(page.locator('[data-grid-area] button')).toHaveCount(0);
    const settings = (await page.locator('header.topbar a[aria-label="Settings"]').boundingBox())!;
    const toggle = (await button.boundingBox())!;
    expect(settings.x + settings.width).toBeLessThanOrEqual(toggle.x);

    await page.keyboard.press('t');
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await expect(page.getByRole('button', { name: 'Hide all-cameras timeline', exact: true })).toBeVisible();
    await expect.poll(async () => (await overview(page))?.rows.every((row) => row.loadedFrom !== null) ?? false, { timeout: 15_000 }).toBe(true);
    // Two requests, of 16 and 4 cameras, between them every camera once.
    expect(coverage.map((cameras) => cameras.split(',').length)).toEqual([16, 4]);
    expect(new Set(coverage.join(',').split(',')).size).toBe(20);
    expect((await overview(page))!.requests).toBe(2);

    // The grid area ends where the sheet starts; every tile is placed again inside it, nothing under the sheet. In Fill
    //  Fit all can run a little past the bottom of the shorter area, every camera at least three quarters on
    // screen: the area scrolls and clips the rest, so nothing is drawn under the sheet either.
    const after = await boxes(page);
    expect(after.area.h).toBeLessThan(before.area.h - 200);
    expect(after.area.bottom).toBeLessThanOrEqual(after.sheet!.y + 0.5);
    const scrolls = (await page.locator('[data-grid]').getAttribute('data-mode')) === 'scroll';
    if (scrolls) expect(await page.locator('[data-grid-area]').evaluate((area) => getComputedStyle(area).overflowY)).toBe('auto');
    for (const tile of after.tiles) {
      if (scrolls) expect((after.area.bottom - tile.y) / tile.h, tile.id).toBeGreaterThanOrEqual(0.75 - 0.01);
      else expect(tile.bottom, tile.id).toBeLessThanOrEqual(after.area.bottom + 0.5);
    }
    expect(Math.max(...after.tiles.map((t) => t.w))).toBeLessThan(Math.max(...before.tiles.map((t) => t.w)));
    // The rows follow the order the grid draws.
    const tileOrder = after.tiles.map((t) => t.id);
    const rowOrder = await page.locator('[data-overview-row]').evaluateAll((rows) => rows.map((row) => row.getAttribute('data-overview-row')));
    expect(rowOrder).toEqual(tileOrder);
    await expect(page.locator('[data-overview-range]')).toHaveText(/ – now$/);
    // The recorded camera's row draws its footage.
    const row = tileOrder.indexOf(recorded);
    await expect.poll(async () => (await overview(page))!.drawn.some((fill) => fill.kind === 'recorded' && fill.row === row)).toBe(true);
    await policy('sheet open');

    // Time moving on asks nothing more.
    await page.waitForTimeout(1_500);
    expect(coverage).toHaveLength(2);

    await page.keyboard.press('Escape');
    await expect(sheet).toHaveCount(0);
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect.poll(async () => (await boxes(page)).area.h).toBeCloseTo(before.area.h, 0);
    // The top bar's button opens it and closes it, as T does.
    await button.click();
    await expect(sheet).toBeVisible();
    await expect(button).toHaveAttribute('aria-label', 'Hide all-cameras timeline');
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await button.click();
    await expect(sheet).toHaveCount(0);
    await expect(button).toHaveAttribute('aria-label', 'Show all-cameras timeline');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await button.click();
    await expect(sheet).toBeVisible();
    await page.keyboard.press('t');
    await expect(sheet).toHaveCount(0);
    await policy('sheet closed');
  });

  test('hovering a row lights its tile and shows a card; a click selects the shared time and a row name opens its camera there', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    // Measured once it has slid up into place: the rows are measured here and clicked later, so they must not move
    // in between (mid-slide a row is 18 px, the distance still to go at the start).
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    // The shortest span (1 h, the slider's right end), so a pixel is a few seconds.
    await page.locator('[data-overview-zoom]').focus();
    await page.keyboard.press('End');
    await expect(page.locator('[data-overview-span]')).toHaveText('1 h');
    const tiles = (await boxes(page)).tiles.map((t) => t.id);
    const row = tiles.indexOf(recorded);
    // The widest footage on its row in a frame painted at 1 h. The hook reports the frame drawn, a frame after the
    // view changes, and a row can show a sliver before its coverage arrives: neither is the footage to click on.
    let fill: Drawn | undefined;
    await expect.poll(async () => {
      const o = (await overview(page))!;
      if (!o.painted || o.spanUs !== 3600 * S) return 0;
      fill = o.drawn.filter((each) => each.kind === 'recorded' && each.row === row).sort((a, b) => b.w - a.w)[0];
      return fill?.w ?? 0;
    }, { timeout: 15_000 }).toBeGreaterThan(4);
    const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
    const o = (await overview(page))!;
    const x = canvas.x + fill!.x + fill!.w / 2;
    const y = canvas.y + o.axisPx + row * o.rowPx + o.rowPx / 2;

    await page.mouse.move(x, y);
    await expect(page.locator(`a.tile[data-camera="${recorded}"]`)).toHaveAttribute('data-overview-lit', '');
    await expect(page.locator('a.tile[data-overview-lit]')).toHaveCount(1);
    await expect(page.locator('[data-overview-card]')).toContainText('Camera 1');
    // Another row lights its own tile instead.
    await page.mouse.move(x, y + o.rowPx * (row === 0 ? 1 : -1));
    await expect(page.locator(`a.tile[data-camera="${recorded}"]`)).not.toHaveAttribute('data-overview-lit', '');
    await expect(page.locator('a.tile[data-overview-lit]')).toHaveCount(1);
    await page.mouse.move(x, y);

    const at = (await overview(page))!;
    const expected = at.range.startUs + ((x - canvas.x) / at.widthPx) * (at.range.endUs - at.range.startUs);
    await page.mouse.down();
    await page.mouse.up();
    await expect(page).toHaveURL(/\/\?ov=1&t=\d+$/);
    const t = Number(new URL(page.url()).searchParams.get('t'));
    // Within two pixels of time of the point clicked (now moves on while the pointer travels).
    expect(Math.abs(t - expected)).toBeLessThan(2 * (at.spanUs / at.widthPx) + S);
    await page.locator(`[data-overview-row="${recorded}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${recorded}?t=${t}&panel=1`);
    // The address rule: paused there, `t` kept while the picture stays where it was put.
    await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().pictured ?? false), { timeout: 30_000 }).toBe(true);
    await page.waitForTimeout(1_000);
    expect(new URL(page.url()).searchParams.get('t')).toBe(String(t));
    await policy('camera opened from the sheet');

    // Back on the grid the sheet is still up: the address left behind is the grid's with the sheet open. The span is
    // kept for the visit.
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1&t=${t}`);
    await expect(page.locator('[data-overview]')).toBeVisible();
    await expect(page.locator('[data-overview-span]')).toHaveText('1 h');
  });

  test('the address carries the sheet: a reload opens it again, and closing it takes ov=1 out, neither adding a history entry', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    const sheet = page.locator('[data-overview]');
    const entries = await page.evaluate(() => history.length);
    await page.keyboard.press('t');
    await expect(sheet).toBeVisible();
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    expect(await page.evaluate(() => history.length)).toBe(entries);

    await page.reload();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(20);
    await expect(sheet).toBeVisible();
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await expect(page.getByRole('button', { name: 'Hide all-cameras timeline', exact: true })).toBeVisible();
    await policy('sheet open after a reload');

    await page.getByRole('button', { name: 'Close the all-cameras timeline' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(page).toHaveURL(`${fixture.origin}/`);
    expect(await page.evaluate(() => history.length)).toBe(entries);
    await page.reload();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(20);
    await expect(sheet).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Show all-cameras timeline', exact: true })).toBeVisible();
    await policy('sheet closed after a reload');
  });

  test('a single touch selects a shared time and tapping now returns to live', async ({ browser, browserName }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true });
    const page = await context.newPage();
    try {
      const { policy } = await open(context, page, browserName, { width: 1024, height: 768 });
      await page.locator('header [data-overview-toggle]').tap();
      const sheet = page.locator('[data-overview]');
      await expect(sheet).toBeVisible();
      await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      await expect.poll(async () => (await overview(page))?.painted).toBe(true);
      const row = (await overview(page))!.rows.findIndex((each) => each.id === recorded);
      const point = await pointFor(page, row, (await overview(page))!.nowUs - 3600 * S);
      await page.touchscreen.tap(point.x, point.y);
      await expect(page).toHaveURL(/\/\?ov=1&t=\d+$/);
      await expect(page.locator('[data-grid-state="recorded"]')).toBeVisible();
      const now = await pointFor(page, row, (await overview(page))!.nowUs);
      await page.touchscreen.tap(now.x, now.y);
      await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
      await expect(page.locator('[data-grid-state="live"]')).toBeVisible();
      await policy('after touch scrubbing');
    } finally {
      await context.close();
    }
  });

  test('dragging the axis pans the view and a click at now stays live', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    // Pressed once it has slid up into place: before that the axis moves away from the pointer.
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    const tiles = (await boxes(page)).tiles.map((t) => t.id);
    const row = tiles.indexOf(recorded);
    // A drag to the right moves into the past: no longer following now, and Now comes back to it.
    const mid = await pointFor(page, row, (await overview(page))!.nowUs - 3600 * S);
    const axisY = mid.y - (mid.o.rowPx + mid.o.axisPx) / 2;
    await page.mouse.move(mid.x, axisY);
    await page.mouse.down();
    await page.mouse.move(mid.x + 60, axisY, { steps: 6 });
    await page.mouse.up();
    // Still the grid with the sheet open: nothing opened.
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await expect.poll(async () => (await overview(page))!.following).toBe(false);
    await expect(page.locator('[data-overview-range]')).not.toHaveText(/ – now$/);
    await page.locator('[data-overview-now]').click();
    await expect.poll(async () => (await overview(page))!.following).toBe(true);
    // The hook reports the range drawn, which follows a frame later: wait until the drawing ends past now again.
    await expect.poll(async () => { const o = (await overview(page))!; return o.range.endUs > o.nowUs; }).toBe(true);

    const now = await pointFor(page, row, (await overview(page))!.nowUs);
    await page.mouse.click(now.x - 1, now.y);
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await expect(page.locator('[data-grid-state="live"]')).toBeVisible();
    await policy('the grid stayed live');
  });

  test('now keeps moving while nobody touches the sheet, and a click after an idle spell selects the time drawn under the pointer', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    await page.locator('[data-overview-zoom]').focus();
    await page.keyboard.press('End');
    await expect(page.locator('[data-overview-span]')).toHaveText('1 h');
    await page.locator('[data-overview-zoom]').blur();
    // The hook reports the frame painted, a frame after the view: wait for one at 1 h, else the first reading can be
    // the 24 h frame's end, 2 % of a day (28.8 min) past now, which no 1 h frame passes for half an hour.
    await expect.poll(async () => { const o = (await overview(page))!; return o.painted && o.spanUs; }).toBe(3600 * S);
    // At 1 h on this width the axis moves on about every second and a half: two ticks in a row, with nothing touched.
    const first = (await overview(page))!.range.endUs;
    let second = first;
    await expect.poll(async () => { second = (await overview(page))!.range.endUs; return second; }, { timeout: 10_000 }).toBeGreaterThan(first);
    await expect.poll(async () => (await overview(page))!.range.endUs, { timeout: 10_000 }).toBeGreaterThan(second);

    // After an idle spell, the time a click opens is the one drawn under the pointer, not a later clock's.
    await page.waitForTimeout(4_000);
    const tiles = (await boxes(page)).tiles.map((t) => t.id);
    const row = tiles.indexOf(recorded);
    const drawnAt = (await overview(page))!;
    const target = drawnAt.nowUs - 30 * S;
    const point = await pointFor(page, row, target);
    const shown = point.o.range.startUs + ((point.x - (await page.locator('[data-overview-canvas]').boundingBox())!.x) / point.o.widthPx) * (point.o.range.endUs - point.o.range.startUs);
    await page.mouse.click(point.x, point.y);
    await expect(page).toHaveURL(/\/\?ov=1&t=\d+$/);
    const t = Number(new URL(page.url()).searchParams.get('t'));
    // Within one pixel of time: the drawing may move on by half a pixel between reading it and the click.
    expect(Math.abs(t - shown)).toBeLessThan(point.o.spanUs / point.o.widthPx);
    await policy('clicked after an idle spell');
  });

  test('a click made after a zoom but before its frame selects the time drawn under the pointer, judged on the span drawn', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    await page.locator('[data-overview-zoom]').focus();
    await page.keyboard.press('End');
    await expect(page.locator('[data-overview-span]')).toHaveText('1 h');
    // A frame at 1 h has been painted (before the first frame the hook reports the view itself).
    await expect.poll(async () => { const o = (await overview(page))!; return o.painted && o.range.endUs - o.range.startUs; }).toBe(3600 * S);
    const row = (await boxes(page)).tiles.map((t) => t.id).indexOf(recorded);
    // In one task, so no frame comes between: the slider goes to 24 h, then a click lands 10 s before the Now line
    // drawn at 1 h. At 24 h two pixels are about two minutes, so judged on the span still waiting for its frame the
    // click would open live; judged on the 1 h drawn, it is ten seconds back and opens that time.
    const clicked = await page.evaluate((row) => {
      const o = (window as TestWindow).swOverview!();
      if (!o.painted || o.range.endUs - o.range.startUs !== 3_600_000_000) throw new Error('no 1 h frame painted');
      const canvas = document.querySelector('[data-overview-canvas]')!;
      const box = canvas.getBoundingClientRect();
      const timeUs = o.nowUs - 10_000_000;
      const x = box.left + ((timeUs - o.range.startUs) / (o.range.endUs - o.range.startUs)) * o.widthPx;
      const y = box.top + o.axisPx + row * o.rowPx + o.rowPx / 2;
      const slider = document.querySelector<HTMLInputElement>('[data-overview-zoom]')!;
      slider.value = slider.min;
      slider.dispatchEvent(new Event('input', { bubbles: true }));
      const init = { bubbles: true, cancelable: true, composed: true, pointerId: 41, pointerType: 'mouse', isPrimary: true, clientX: x, clientY: y, button: 0, buttons: 1 };
      canvas.dispatchEvent(new PointerEvent('pointerdown', init));
      canvas.dispatchEvent(new PointerEvent('pointerup', { ...init, buttons: 0 }));
      return { timeUs, pxUs: (o.range.endUs - o.range.startUs) / o.widthPx, widthPx: o.widthPx };
    }, row);
    expect(clicked.widthPx).toBeGreaterThan(1_250);
    await expect(page).toHaveURL(/\/\?ov=1&t=\d+$/);
    const t = Number(new URL(page.url()).searchParams.get('t'));
    expect(Math.abs(t - clicked.timeUs)).toBeLessThan(clicked.pxUs + S);
    await policy('clicked between a zoom and its frame');
  });

  test('a row that turns into a divider under a resting pointer has no card', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    const sheet = page.locator('[data-overview]');
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    const last = page.locator('[data-overview-row]').nth(19);
    await last.scrollIntoViewIfNeeded();
    const name = (await last.boundingBox())!;
    await page.mouse.move(700, name.y + name.height / 2);
    await expect(page.locator('[data-overview-card]')).toBeVisible();
    // One camera of the grid's twenty turned off: nineteen rows, then "Disabled" where the pointer is.
    const off = (await page.locator('[data-overview-row]').nth(3).getAttribute('data-overview-row'))!;
    await fixture.setCameraState(off, 'disabled');
    try {
      await expect(page.locator('[data-overview-divider]')).toHaveCount(1);
      await expect(page.locator('[data-overview-card]')).toHaveCount(0);
      await policy('a divider under the pointer');
    } finally {
      await fixture.setCameraState(off, 'active');
    }
  });

  test('the time track keys seek the grid and return to live', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    const track = page.getByRole('slider', { name: 'Timeline' });
    await track.focus();
    await track.press('ArrowLeft');
    await expect(page).toHaveURL(/\/\?ov=1&t=\d+$/);
    const original = Number(new URL(page.url()).searchParams.get('t'));
    await track.press('Home');
    expect(Number(new URL(page.url()).searchParams.get('t'))).toBeLessThan(original);
    await track.press('End');
    await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
    await expect(track).toHaveAttribute('aria-valuetext', 'Live');
    await policy('after seeking by key');
  });

  test('footage is a grey band with a brighter edge, never the vehicles’ blue, and the header’s controls stay on one line at any width', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    await page.locator('[data-overview-span]').click();
    await page.getByRole('menuitemradio', { name: '1 h' }).click();
    const row = (await boxes(page)).tiles.map((t) => t.id).indexOf(recorded);
    let fill: Drawn | undefined;
    await expect.poll(async () => {
      const o = (await overview(page))!;
      if (o.spanUs !== 3600 * S) return 0;
      fill = o.drawn.filter((each) => each.kind === 'recorded' && each.row === row).sort((a, b) => b.w - a.w)[0];
      return fill?.w ?? 0;
    }, { timeout: 15_000 }).toBeGreaterThan(4);
    const o = (await overview(page))!;
    const [band, edge] = await page.locator('[data-overview-canvas]').evaluate((canvas: HTMLCanvasElement, at) => {
      const dpr = canvas.width / canvas.getBoundingClientRect().width;
      const pixel = (y: number) => [...canvas.getContext('2d')!.getImageData(Math.round(at.x * dpr), Math.round(y * dpr), 1, 1).data];
      return [pixel(at.bottom - 16), pixel(at.bottom - 3)];
    }, { x: fill!.x + fill!.w / 2, bottom: o.axisPx + (row + 1) * o.rowPx });
    for (const [r, , b] of [band, edge]) expect(Math.abs(b - r)).toBeLessThan(12);
    expect(edge[0]).toBeGreaterThan(band[0] + 40);

    // Away from live, with everything the header can hold: nothing overlaps or runs off, down to a small phone.
    await page.goto(`${fixture.origin}/?ov=1&t=${o.nowUs - 20 * S}`);
    const head = page.locator('[data-overview] .head');
    for (const width of [1440, 1280, 1200, 1100, 1050, 1000, 850, 770, 740, 660, 600, 390, 360, 320]) {
      await page.setViewportSize({ width, height: 800 });
      await expect(head).toBeVisible();
      // Read once the header has been fitted to the new window.
      await page.evaluate(async (width) => {
        while (innerWidth !== width) await new Promise(requestAnimationFrame);
        await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
      }, width);
      const items = await head.evaluate((element) => [...element.querySelectorAll<HTMLElement>('button, input, h2, [data-overview-range], [data-overview-legend]')]
        .map((item) => ({ name: item.getAttribute('aria-label') ?? item.textContent!.trim(), box: item.getBoundingClientRect() }))
        .filter(({ box }) => box.width > 0).map(({ name, box }) => ({ name, left: box.left, right: box.right, middle: box.top + box.height / 2 })));
      expect(items.some((item) => item.name.startsWith('Timeline zoom')), `${width}`).toBe(true);
      for (const [i, item] of items.entries()) {
        expect(item.left, `${width}: ${item.name}`).toBeGreaterThanOrEqual(i ? items[i - 1].right - 0.5 : 0);
        expect(item.right, `${width}: ${item.name}`).toBeLessThanOrEqual(width + 0.5);
        expect(Math.abs(item.middle - items[0].middle), `${width}: ${item.name}`).toBeLessThan(4);
      }
    }
    await policy('at every width');
  });

  test('the day button opens the calendar, and a day picked in it brings that day back', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName);
    await page.keyboard.press('t');
    const day = page.locator('[data-overview-day]');
    await expect(day).toHaveText('Today');
    await day.click();
    const calendar = page.getByRole('dialog', { name: 'Go to a day' });
    await expect(calendar).toBeVisible();
    // Everything before the fixture's own footage is greyed: only today can be picked.
    await expect(calendar.locator('[data-cal-state="available"]')).toHaveCount(1);
    // The grid's keys wait while it is open: T does not close the sheet.
    await page.keyboard.press('t');
    await expect(calendar).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(calendar).toHaveCount(0);
    await expect(day).toBeFocused();
    // Panned a day back, the button names that day; today picked there brings today back.
    const o = await pointFor(page, 0, (await overview(page))!.nowUs - 3600 * S);
    const axisY = o.y - (o.o.rowPx + o.o.axisPx) / 2;
    await page.mouse.move(200, axisY);
    await page.mouse.down();
    await page.mouse.move(1400, axisY, { steps: 6 });
    await page.mouse.up();
    await expect(day).not.toHaveText('Today');
    await day.click();
    await calendar.locator('[data-cal-state="available"]').click();
    await expect(calendar).toHaveCount(0);
    await expect(day).toHaveText('Today');
    await policy('after the calendar');
  });

  test('on a phone the sheet takes the lower part of the screen, with short names and the legend behind an info button', async ({ context, page, browserName }) => {
    const { policy } = await open(context, page, browserName, { width: 390, height: 844 });
    // The tabs are in the bottom bar; the top bar keeps the brand and the grid's button.
    await expect(page.locator('header.topbar a[aria-label="Settings"]')).toBeHidden();
    await expect(page.locator('header.topbar [data-overview-toggle]')).toBeVisible();
    await page.getByRole('button', { name: 'Show all-cameras timeline', exact: true }).click();
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    // Measured once it has slid up into place.
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    const b = await boxes(page);
    expect(b.area.bottom).toBeLessThanOrEqual(b.sheet!.y + 0.5);
    expect(b.sheet!.h).toBeLessThanOrEqual(844 * 0.5 + 1);
    const name = (await page.locator('[data-overview-row]').first().evaluate((element) => element.closest('li')!.getBoundingClientRect().width));
    expect(name).toBe(76);
    await expect(page.locator('[data-overview-zoom]')).toBeHidden();
    // The zoom is still one tap away, in the span label's menu; Esc closes the menu and leaves the sheet up.
    const span = page.locator('[data-overview-span]');
    await span.click();
    await expect(sheet.getByRole('menuitemradio')).toHaveText([/^1 h/, /^6 h/, /^12 h/, /^24 h/]);
    await page.keyboard.press('Escape');
    await expect(sheet.getByRole('menu')).toHaveCount(0);
    await expect(sheet).toBeVisible();
    await expect(span).toBeFocused();
    await span.click();
    await sheet.getByRole('menuitemradio', { name: '6 h' }).click();
    await expect(span).toHaveText('6 h');
    await expect(sheet.locator('.legend:visible')).toHaveCount(0);
    const legendButton = sheet.getByRole('button', { name: 'Timeline legend' });
    await legendButton.click();
    await expect(sheet.locator('.legend:visible')).toHaveCount(1);
    expect((await boxes(page)).sheet!.h).toBeCloseTo(b.sheet!.h, 0);
    // Esc closes the legend and not the sheet; so does opening another of the header's panels.
    await page.keyboard.press('Escape');
    await expect(sheet.locator('.legend:visible')).toHaveCount(0);
    await expect(sheet).toBeVisible();
    await legendButton.click();
    await span.click();
    await expect(sheet.getByRole('menu')).toBeVisible();
    await expect(sheet.locator('.legend:visible')).toHaveCount(0);
    await page.keyboard.press('Escape');
    // The tab bar stays below the sheet.
    const tabbar = (await page.locator('nav.tabbar').boundingBox())!;
    expect(b.sheet!.bottom).toBeLessThanOrEqual(tabbar.y + 0.5);

    // A camera with a long name: wherever the row is hovered, the card stays inside the sheet's 390 px, its name cut
    // short with the full name in its title.
    const long = 'Front driveway camera by the north gate, looking over the street and the garden next door';
    await fixture.rename(0, long);
    const longRow = page.locator(`[data-overview-row="${recorded}"]`);
    await expect(longRow).toContainText('Front driveway');
    await longRow.scrollIntoViewIfNeeded();
    const row = (await overview(page))!.rows.findIndex((each) => each.id === recorded);
    const box = (await sheet.boundingBox())!;
    // Not at the far right: WebKit's overlay scroll bar for the rows takes the pointer over the canvas's last 16 px.
    for (const fraction of [0.01, 0.5, 0.9]) {
      const o = (await overview(page))!;
      const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
      await page.mouse.move(canvas.x + fraction * o.widthPx, canvas.y + o.axisPx + row * o.rowPx + o.rowPx / 2);
      const card = page.locator('[data-overview-card]');
      await expect(card).toBeVisible();
      await expect.poll(async () => {
        const c = (await card.boundingBox())!;
        return { left: c.x >= box.x - 0.5, right: c.x + c.width <= box.x + box.width + 0.5, top: c.y >= box.y - 0.5 };
      }, { message: `card inside the sheet at ${fraction}` }).toEqual({ left: true, right: true, top: true });
      await expect(card.locator('[data-overview-card-name]')).toHaveAttribute('title', long);
    }
    await policy('sheet on a phone');
  });
});

test.describe('density strips in the all-cameras timeline', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  test('a person seen on the camera draws an orange bin in its row at that time, and the card counts it', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const id = fixture.cameras[0].id;
    const start = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const walk: ScriptedBox = { from_us: start, to_us: start + 15 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] };
    await fixture.scriptAnalysis([walk]);

    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, browserName, fixture.origin);
    const activity: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname === '/v0/activity') activity.push(url.search);
    });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(1);
    await expect.poll(() => page.evaluate(() => Object.values((window as TestWindow).swGridPictures?.().cameras ?? {})
      .some((camera) => camera.pictured)), { timeout: 30_000 }).toBe(true);
    await page.keyboard.press('t');
    await page.locator('[data-overview-zoom]').focus();
    await page.keyboard.press('End');
    await expect(page.locator('.legend:visible > span')).toHaveText(['Recorded', 'Person', 'Vehicle', 'Animal', 'Motion']);

    // The incident is counted by the server and drawn as a person bin in the row (refreshed while it goes on).
    await expect.poll(async () => (await overview(page))!.drawn.filter((fill) => fill.kind === 'density' && fill.cls === 'person' && fill.row === 0).length,
      { timeout: 60_000 }).toBeGreaterThan(0);
    const o = (await overview(page))!;
    expect(o.density).toBe(true);
    expect(o.activityResolutionUs).toBe(60 * S);
    // Asked for the row's cameras, objects only, a local day at a time.
    expect(activity.length).toBeGreaterThan(0);
    for (const search of activity) {
      const params = new URLSearchParams(search);
      expect(params.get('cameras')).toBe(id);
      expect(params.get('kinds')).toBe('object');
    }
    const bin = o.drawn.find((fill) => fill.kind === 'density' && fill.cls === 'person' && fill.row === 0)!;
    // Its x is the incident's time.
    const binStartUs = o.range.startUs + (bin.x / o.widthPx) * (o.range.endUs - o.range.startUs);
    expect(Math.abs(binStartUs - start)).toBeLessThan(2 * 60 * S);
    // The canvas has the person colour there, in the strip just above the footage's edge.
    const pixel = await page.locator('[data-overview-canvas]').evaluate((canvas: HTMLCanvasElement, at) => {
      const dpr = canvas.width / canvas.getBoundingClientRect().width;
      const data = canvas.getContext('2d')!.getImageData(Math.round((at.x + at.w / 2) * dpr), Math.round((at.y - 6) * dpr), 1, 1).data;
      return [data[0], data[1], data[2], data[3]];
    }, { x: bin.x, w: bin.w, y: o.axisPx + o.rowPx });
    // Drawn over the dark well at its count's strength: the orange hue, clearly.
    expect(pixel[0]).toBeGreaterThan(pixel[2] + 60);
    expect(pixel[0]).toBeGreaterThan(PERSON[0] * 0.5);

    // The card over the bin counts the person.
    const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
    await page.mouse.move(canvas.x + bin.x + bin.w / 2, canvas.y + o.axisPx + o.rowPx / 2);
    await expect(page.locator('[data-overview-card]')).toContainText(/1 person|\d+ people/);
    // With one camera the sheet is short: the card still lies inside it, wherever the row is pointed at.
    await cardStaysInSheet(page, 1);

    // On the smallest phone the legend, with every class, is whole inside the window.
    await page.setViewportSize({ width: 320, height: 640 });
    await page.getByRole('button', { name: 'Timeline legend' }).click();
    const panel = page.getByRole('dialog', { name: 'Timeline legend' });
    await expect(panel.locator('.legend > span')).toHaveCount(5);
    for (const item of await panel.locator('.legend > span').all()) {
      const box = (await item.boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(8);
      expect(box.x + box.width).toBeLessThanOrEqual(312);
    }
    const box = (await panel.boundingBox())!;
    expect([box.x >= 7.5, box.x + box.width <= 312.5]).toEqual([true, true]);
    await page.keyboard.press('Escape');
    await policy('density drawn');
    await fixture.scriptAnalysis([]);
  });
});

test.describe('the all-cameras timeline for a viewer whose grants change', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let viewer: Cookie;
  const viewerId = randomUUID();
  let a: string;
  let b: string;

  const grants = (playbackA: boolean) => [
    { camera_id: a, live: true, playback: playbackA },
    { camera_id: b, live: true, playback: true },
  ];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // Camera A records; camera B never answers (no picture, nothing recorded), which is enough for its rows to load.
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    a = fixture.cameras[0].id;
    b = (await fixture.addCamera('Camera B', await fixture.silentEndpoint(), 'off')).id;
    await fixture.user(viewerId, { role: 'viewer', name: 'Overview viewer', grants: grants(true) });
    viewer = await fixture.sessionCookie(viewerId);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('playback revoked on one camera with the sheet open: its row turns live-only, the other keeps loading, and no request names it', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([viewer]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, browserName, fixture.origin);
    let revoked = false;
    const after: { path: string; cameras: string }[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (revoked && (url.pathname === '/v0/coverage' || url.pathname === '/v0/activity')) after.push({ path: url.pathname, cameras: url.searchParams.get('cameras') ?? '' });
    });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await page.keyboard.press('t');
    await expect(page.locator('[data-overview]')).toBeVisible();
    const loaded = async (id: string) => (await overview(page))!.rows.find((row) => row.id === id)?.loadedFrom ?? null;
    await expect.poll(() => loaded(a), { timeout: 20_000 }).not.toBeNull();
    await expect.poll(() => loaded(b), { timeout: 20_000 }).not.toBeNull();
    await expect.poll(async () => (await overview(page))!.activityLoaded.length, { timeout: 20_000 }).toBeGreaterThan(0);
    // With two cameras the card lies inside the sheet over either row.
    await cardStaysInSheet(page, 2);
    await page.mouse.move(0, 0);

    revoked = true;
    const current = await fixture.api('GET', '/users/' + viewerId);
    await fixture.user(viewerId, { role: 'viewer', name: 'Overview viewer', grants: grants(false) }, current.etag);

    // A is still shown live, but its row has no coverage: it opens live only.
    await expect.poll(() => loaded(a), { timeout: 20_000 }).toBeNull();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    // B's coverage and activity are asked for again, without A, and load.
    await expect.poll(() => after.some((each) => each.path === '/v0/coverage' && each.cameras === b), { timeout: 20_000 }).toBe(true);
    await expect.poll(() => after.some((each) => each.path === '/v0/activity' && each.cameras === b), { timeout: 20_000 }).toBe(true);
    await expect.poll(() => loaded(b), { timeout: 20_000 }).not.toBeNull();
    await expect.poll(async () => (await overview(page))!.activityLoaded.length, { timeout: 20_000 }).toBeGreaterThan(0);
    await page.waitForTimeout(1_000);
    expect(after.filter((each) => each.cameras.split(',').includes(a))).toEqual([]);
    const row = (await overview(page))!.rows.findIndex((each) => each.id === a);
    expect((await overview(page))!.drawn.filter((fill) => fill.row === row && fill.kind === 'recorded')).toEqual([]);
    await policy('playback revoked');
  });
});

test.describe('the all-cameras timeline over three days of footage', () => {
  test.describe.configure({ mode: 'serial' });
  const HOUR = 3600 * S;
  let fixture: RecorderFixture;
  let admin: Cookie;
  let now: number;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264');
    admin = await fixture.sessionCookie();
    now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.seedFootage(now - 70 * HOUR, now - 60 * S);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(context: BrowserContext, page: Page, browserName: string, atUs: number | null, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
    const policy = await watch(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/?ov=1${atUs === null ? '' : `&t=${atUs}`}`);
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    await expect.poll(async () => (await overview(page))?.drawn.some((fill) => fill.kind === 'recorded') ?? false, { timeout: 15_000 }).toBe(true);
    return policy;
  }
  const playhead = async (page: Page) => (await page.evaluate(() => (window as unknown as { swOverview: () => { playheadUs: number } }).swOverview())).playheadUs;
  const zone = async () => (await fixture.api<Info>('GET', '/info')).value.timezone;
  const dayKey = (us: number, timeZone: string) => new Intl.DateTimeFormat('en-CA', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit' }).format(us / 1000);

  test('a day picked with the hours in view on another day keeps the time of day the grid is at', async ({ context, page, browserName }) => {
    const timeZone = await zone();
    const at = Math.floor((now - 26 * HOUR) / S) * S;
    const policy = await open(context, page, browserName, at);
    const day = page.locator('[data-overview-day]');
    // Back at now, the grid still at its time: the button names today, though at 24 hours most of the view may not be.
    await page.locator('[data-overview-now]').click();
    await expect(day).toHaveText('Today');
    await day.click();
    const calendar = page.getByRole('dialog', { name: 'Go to a day' });
    await expect(calendar.locator('[aria-current="date"]')).toHaveAttribute('data-cal-day', dayKey(at, timeZone));
    await calendar.locator(`[data-cal-day="${dayKey(at + 24 * HOUR, timeZone)}"]`).click();
    await expect.poll(() => playhead(page)).toBe(at + 24 * HOUR);
    await page.locator('[data-overview-now]').click({ timeout: 1_000 }).catch(() => undefined);
    await day.click();
    await calendar.locator(`[data-cal-day="${dayKey(at - 24 * HOUR, timeZone)}"]`).click();
    await expect.poll(() => playhead(page)).toBe(at - 24 * HOUR);
    await policy('two days picked');
  });

  test('the card says the time under a pointer that rests while the hours move, and gives a later time as it is', async ({ context, page, browserName }) => {
    const policy = await open(context, page, browserName, null);
    const o = (await overview(page))!;
    const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
    const y = canvas.y + o.axisPx + o.rowPx / 2;
    const card = page.locator('[data-overview-card]');
    const timeZone = await zone();
    const clock = (us: number) => new Intl.DateTimeFormat('en-GB', { timeZone, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(us / 1000);
    const under = async (x: number) => {
      const { range, widthPx } = (await overview(page))!;
      const us = range.startUs + (x / widthPx) * (range.endUs - range.startUs);
      return [clock(us - 60 * S), clock(us), clock(us + 60 * S)];
    };
    // Just before the right edge, which is 2 % of the span after now.
    await page.mouse.move(canvas.x + o.widthPx - 4, y);
    await expect(card).toContainText('Later than now');
    expect(await under(o.widthPx - 4)).toContain((await card.textContent())!.match(/\d\d:\d\d/)![0]);
    // The hours move under it with the wheel.
    const x = Math.round(o.widthPx * 0.3);
    await page.mouse.move(canvas.x + x, y);
    const first = (await card.textContent())!.match(/\d\d:\d\d/)![0];
    await page.mouse.wheel(-400, 0);
    await expect.poll(async () => (await card.textContent())!.match(/\d\d:\d\d/)![0]).not.toBe(first);
    await expect.poll(async () => (await under(x)).includes((await card.textContent())!.match(/\d\d:\d\d/)![0])).toBe(true);
    await policy('the card');
  });

  test('the calendar in a short window: the chosen day in sight, the focus kept in it, and gone with its button', async ({ context, page, browserName }) => {
    const policy = await open(context, page, browserName, Math.floor((now - 26 * HOUR) / S) * S, { width: 844, height: 390 });
    const day = page.locator('[data-overview-day]');
    const calendar = page.getByRole('dialog', { name: 'Go to a day' });
    /** The focused control's place in the panel, and how far the page and the sheet have scrolled. */
    const focused = () => page.evaluate(() => {
      const panel = document.querySelector<HTMLElement>('[role="dialog"][data-layer]');
      const item = document.activeElement as HTMLElement;
      const a = panel?.getBoundingClientRect();
      const b = item.getBoundingClientRect();
      return { inside: panel?.contains(item) ?? false, inSight: !!a && b.top >= a.top - 0.5 && b.bottom <= a.bottom + 0.5, top: a?.top ?? -1, key: item.getAttribute('data-cal-day'), scrolled: document.scrollingElement!.scrollTop };
    });
    await day.click();
    await expect(calendar.locator('[aria-current="date"]')).toBeFocused();
    const opened = await focused();
    expect(opened).toMatchObject({ inside: true, inSight: true, scrolled: 0 });
    expect(opened.top).toBeGreaterThanOrEqual(0);
    // The arrows are left alone in a calendar, as in the camera's; Tab goes round the days, each in sight.
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Shift+ArrowRight');
    expect((await focused()).key).toBe(opened.key);
    const days = await calendar.locator('button:not(:disabled)').count();
    for (let i = 0; i < days; i++) {
      await page.keyboard.press('Tab');
      expect(await focused(), `Tab ${i + 1}`).toMatchObject({ inside: true, inSight: true, scrolled: 0 });
    }
    expect((await focused()).key).toBe(opened.key);
    // A script moving the focus out does not get it out.
    await page.locator('[data-overview-span]').evaluate((element: HTMLElement) => element.focus());
    expect((await focused()).inside).toBe(true);
    // The header narrows until the day button goes: the calendar goes too, and the focus stays in the header.
    await page.setViewportSize({ width: 200, height: 640 });
    await expect(day).toBeHidden();
    await expect(calendar).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest('[data-overview] .head'))).toBe(true);
    await policy('the calendar');
  });

  test('a past day picked where it leaves no room for the day button takes that away, and the focus stays in the header', async ({ context, page, browserName }) => {
    const policy = await open(context, page, browserName, null, { width: 240, height: 640 });
    const day = page.locator('[data-overview-day]');
    await day.click();
    await page.getByRole('dialog', { name: 'Go to a day' }).locator(`[data-cal-day="${dayKey(now - 24 * HOUR, await zone())}"]`).click();
    await expect(day).toBeHidden();
    await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest('[data-overview] .head'))).toBe(true);
    await policy('a day picked');
  });

  test('the header’s controls fit a touch screen at every width from 320 to 600 and on to a desktop’s, with its longest words, at a past time and live with the hours moved', async ({ browser }) => {
    test.setTimeout(200_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 1070, height: 800 }, ...(browser.browserType().name() === 'chromium' ? { isMobile: true } : {}) });
    const page = await context.newPage();
    try {
      const policy = await open(context, page, browser.browserType().name(), Math.floor((now - 26 * HOUR) / S) * S, { width: 1070, height: 800 });
      expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(true);
      const head = page.locator('[data-overview] .head');
      const widths = [...Array.from({ length: 141 }, (_, i) => 320 + 2 * i), ...Array.from({ length: 65 }, (_, i) => 613 + 13 * i)];
      const bad: string[] = [];
      const heights = new Set<number>();
      for (const where of ['past', 'live, moved']) {
        if (where !== 'past') {
          await page.getByRole('button', { name: 'Go live', exact: true }).click();
          await expect(page.locator('[data-overview] .recorded')).toHaveCount(0);
          // The hours moved off now, as a drag of the axis does.
          const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
          await page.mouse.move(canvas.x + 100, canvas.y + 8);
          await page.mouse.down();
          await page.mouse.move(canvas.x + 400, canvas.y + 8, { steps: 5 });
          await page.mouse.up();
          await expect(page.locator('[data-overview-now]')).toBeVisible();
        }
        for (const [day, range] of [['<span data-drop="weekday">Wed </span>30 Dec', 'Tue 29 Dec 20:58 – Wed 30 Dec 20:58'], ['Yesterday', 'Tue 29 Dec 10:58\u00a0PM – Wed 30 Dec 10:58\u00a0PM']]) {
          await head.evaluate((head, [day, range]) => {
            head.querySelector('[data-overview-day] > span')!.innerHTML = day;
            head.querySelector('[data-overview-span] > span')!.innerHTML = '12 h 30<span data-drop="minutes"> min</span>';
            head.querySelector('[data-overview-range]')!.textContent = range;
          }, [day, range]);
          for (const width of widths) {
            await page.setViewportSize({ width, height: 800 });
            const found = await head.evaluate(async (head, width) => {
              while (innerWidth !== width) await new Promise(requestAnimationFrame);
              await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
              const all = [...head.querySelectorAll('button, .title, .legend, .range')].map((item) => ({ name: item.getAttribute('aria-label') ?? item.textContent!.trim(), box: item.getBoundingClientRect(), cut: item.scrollWidth > item.clientWidth + 1 }))
                .filter(({ box }) => box.width > 0).sort((a, b) => a.box.left - b.box.left);
              const end = head.getBoundingClientRect().right;
              return [
                ...all.filter(({ box, cut }) => box.right > end + 1 || cut).map(({ name }) => `${name} runs off`),
                ...all.filter(({ box }, i) => i > 0 && all[i - 1].box.right > box.left + 0.5).map(({ name }) => `something over ${name}`),
                ...(all.some(({ name }) => name.startsWith('Timeline zoom')) ? [] : ['no zoom']),
              ];
            }, width);
            if (found.length) bad.push(`${where}, ${width}: ${found.join(', ')}`);
            if (width <= 600) heights.add(await head.evaluate((head) => head.getBoundingClientRect().height));
          }
        }
      }
      expect(bad).toEqual([]);
      // What is given up never changes the height, which would move the grid while the header is being fitted.
      expect([...heights]).toHaveLength(1);
      await policy('at every width');
    } finally {
      await context.close();
    }
  });

  test('one of the header’s panels is open at a time, also when a screen reader or a script presses its button, and its own button closes it', async ({ context, page, browserName }) => {
    const policy = await open(context, page, browserName, null, { width: 480, height: 700 });
    const panels = page.locator('[data-overview] .head [data-layer]');
    const buttons = { day: page.locator('[data-overview-day]'), legend: page.getByRole('button', { name: 'Timeline legend' }), span: page.locator('[data-overview-span]') };
    // No pointer goes down: only a click.
    const press = (which: keyof typeof buttons) => buttons[which].evaluate((button: HTMLElement) => button.click());
    for (const which of ['day', 'span', 'legend', 'day', 'legend', 'span'] as const) {
      await press(which);
      await expect(panels).toHaveCount(1);
      await expect(buttons[which]).toHaveAttribute('aria-expanded', 'true');
      await expect.poll(() => panels.evaluate((panel) => panel.contains(document.activeElement))).toBe(true);
    }
    await press('span');
    await expect(panels).toHaveCount(0);
    await expect(buttons.span).toBeFocused();
    for (const which of ['day', 'legend', 'span'] as const) {
      await buttons[which].click();
      await expect(panels).toHaveCount(1);
      await buttons[which].click();
      await expect(panels).toHaveCount(0);
      await expect(buttons[which]).toBeFocused();
    }
    await policy('one panel at a time');
  });

  test('the legend’s panel gone with its button leaves the focus in the header', async ({ context, page, browserName }) => {
    const policy = await open(context, page, browserName, null, { width: 480, height: 700 });
    const legend = page.getByRole('button', { name: 'Timeline legend' });
    await legend.click();
    await expect(page.getByRole('dialog', { name: 'Timeline legend' })).toBeVisible();
    await page.setViewportSize({ width: 1440, height: 700 });
    await expect(legend).toBeHidden();
    await expect(page.getByRole('dialog', { name: 'Timeline legend' })).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest('[data-overview] .head'))).toBe(true);
    await policy('the legend gone');
  });
});
