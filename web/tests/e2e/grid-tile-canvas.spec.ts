import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A grid tile's canvas holds only the part of the picture in view, so whatever changes that part or the canvas's size has
// to reach the worker as one, and a picture that can't be decoded again has to come from what was kept of it. Only sizes
// and differences between grey levels leave the page, never a picture.
type GridWindow = Window & {
  swDiagnostics?: boolean;
  swGridPictures?: () => { cameras: Record<string, { stats: LiveStats | null }> };
  swGridProbe?: (cameraId: string) => Promise<BoxProbe | null>;
  __seen?: Record<string, number[]>;
  __added?: { canvases: number };
};
const SECOND = 1_000_000;

/**
 * The first tile's canvas read into 32 × 18 grey levels: the share of them near black (all of them, and in the middle
 * third each way), their spread, and how far they are on average from the reading kept as `against`. `keep` keeps this one.
 */
function look(page: Page, { keep, against }: { keep?: string; against?: string } = {}) {
  return page.evaluate(async ({ keep, against }) => {
    // A new reading of a recorded picture comes on a canvas of its own: always the one the tile shows now.
    let canvas = document.querySelector<HTMLCanvasElement>('a.tile canvas.shown')!;
    const read = () => {
      canvas = document.querySelector<HTMLCanvasElement>('a.tile canvas.shown')!;
      const small = document.createElement('canvas');
      small.width = 32;
      small.height = 18;
      const context = small.getContext('2d', { willReadFrequently: true })!;
      context.drawImage(canvas, 0, 0, 32, 18);
      const { data } = context.getImageData(0, 0, 32, 18);
      return Array.from({ length: 32 * 18 }, (_, i) => (data[4 * i] + data[4 * i + 1] + data[4 * i + 2]) / 3);
    };
    // WebKit's first read of a canvas handed to a worker can come back blank; the second is the picture.
    read();
    await new Promise((done) => setTimeout(done, 100));
    const grey = read();
    const seen = (window as GridWindow).__seen ??= {};
    if (keep) seen[keep] = grey;
    const dark = (values: number[]) => values.filter((value) => value < 6).length / values.length;
    const tile = canvas.closest('a.tile')!.getBoundingClientRect(), box = canvas.getBoundingClientRect();
    return {
      dark: dark(grey), middle: dark(grey.filter((_, i) => i % 32 >= 11 && i % 32 < 21 && i >= 32 * 6 && i < 32 * 12)),
      spread: Math.max(...grey) - Math.min(...grey),
      off: against ? grey.reduce((sum, value, i) => sum + Math.abs(value - seen[against][i]), 0) / grey.length : null,
      inside: box.width <= tile.width + 1 && box.height <= tile.height + 1,
    };
  }, { keep, against });
}

test.describe('what a grid tile’s canvas holds', () => {
  let fixture: RecorderFixture;
  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(2, 'h264');
  });
  test.afterAll(async () => { await fixture?.close(); });

  async function open(context: BrowserContext, page: Page, address = '/') {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await context.addInitScript(() => { (window as GridWindow).swDiagnostics = true; });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + address);
    await expect(page.locator('a.tile canvas.shown')).toHaveCount(2, { timeout: 30_000 });
  }
  const drawn = (page: Page) => page.evaluate(() => Object.values((window as GridWindow).swGridPictures!().cameras).map((camera) => camera.stats?.drawn ?? 0));

  test('no live picture is drawn with the part of one size and the canvas of another while the window is resized', async ({ context, page }) => {
    test.setTimeout(90_000);
    await open(context, page);
    const before = await drawn(page);
    // Between a wide and a tall window the two tiles go from beside each other to one above the other, and back.
    for (let step = 0; step < 24; step++) {
      await page.setViewportSize(step % 2 ? { width: 1440, height: 900 } : { width: 640 + 20 * step, height: 1000 });
      await page.waitForTimeout(90);
      if (step % 6 === 5) await page.keyboard.press('w');
    }
    const after = await drawn(page);
    for (const [index, count] of after.entries()) expect(count - before[index], 'pictures drawn during the resizes').toBeGreaterThan(10);
    const off = await page.evaluate((ids) => Promise.all(ids.map(async (id) => (await (window as GridWindow).swGridProbe!(id))?.offProportion)), fixture.cameras.map(({ id }) => id));
    for (const value of off) expect(value).toBeLessThan(0.02);
  });

  test('a paused recorded tile resized while its picture is on the way has the right picture once settled', async ({ context, page }) => {
    test.setTimeout(150_000);
    // Something recorded to pause at.
    const started = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    await expect.poll(async () => (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us - started, { timeout: 60_000, intervals: [1_000] }).toBeGreaterThan(14 * SECOND);
    const at = started + 5 * SECOND;
    const recorded = page.locator('a.tile canvas[data-recorded-picture]');
    await open(context, page, `/?t=${at}`);
    await expect(recorded).toHaveCount(2, { timeout: 30_000 });
    const readAgain = async (size: { width: number; height: number }) => {
      // The same moment opened afresh at the same size: what the tile has to show.
      const fresh = await context.newPage();
      await fresh.setViewportSize(size);
      await fresh.goto(page.url());
      await expect(fresh.locator('a.tile canvas[data-recorded-picture]')).toHaveCount(2, { timeout: 30_000 });
      await look(fresh, { keep: 'fresh' });
      const grey = await fresh.evaluate(() => (window as GridWindow).__seen!.fresh);
      await fresh.close();
      await page.evaluate((grey) => { ((window as GridWindow).__seen ??= {}).fresh = grey; }, grey);
    };
    for (const wait of [0, 40, 90, 160]) {
      const size = { width: 700, height: 1000 };
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/?t=${at + wait * 1_000}`);
      await page.waitForFunction(() => document.querySelectorAll('a.tile canvas').length >= 2);
      await page.waitForTimeout(wait);
      await page.setViewportSize({ width: 1000, height: 700 });
      await page.waitForTimeout(wait / 2);
      await page.setViewportSize(size);
      await expect(recorded).toHaveCount(2, { timeout: 30_000 });
      await readAgain(size);
      await expect.poll(async () => { const { off, inside } = await look(page, { against: 'fresh' }); return inside ? off : Infinity; },
        { message: `resized ${wait} ms after the page asked for its picture`, timeout: 10_000 }).toBeLessThan(3);
    }
  });

  test('a recorded picture being read again is read once through further resizes, and leaves no canvas behind when it can’t be had', async ({ context, page }) => {
    test.setTimeout(120_000);
    const started = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    await expect.poll(async () => (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us - started, { timeout: 60_000, intervals: [1_000] }).toBeGreaterThan(10 * SECOND);
    await open(context, page, `/?t=${started + 5 * SECOND}`);
    const canvases = page.locator('a.tile').first().locator('canvas');
    await expect(page.locator('a.tile canvas[data-recorded-picture]')).toHaveCount(2, { timeout: 30_000 });
    await expect(canvases).toHaveCount(1);
    await look(page, { keep: 'read' });
    // Nobody answers the new read, so it stays on its way until it is given up.
    await fixture.withServerFrozen(async () => {
      // Each lower window shows more of the picture's width than the one before.
      await page.setViewportSize({ width: 1440, height: 660 });
      await expect(canvases).toHaveCount(2);
      const waiting = await page.locator('a.tile').first().locator('canvas:not([data-recorded-picture])').elementHandle();
      await page.setViewportSize({ width: 1440, height: 560 });
      await page.waitForTimeout(600);
      expect(await waiting!.evaluate((canvas) => canvas.isConnected), 'the same read, told of the new size').toBe(true);
      await expect(canvases).toHaveCount(1, { timeout: 30_000 });
      await expect(canvases).toHaveAttribute('data-recorded-picture', /./);
      await page.setViewportSize({ width: 1440, height: 900 });
      expect((await look(page, { against: 'read' })).off, 'the picture it had is still there').toBeLessThan(3);
    });
  });

  test('a paused recorded picture is not read again for a smaller tile, from another stream or the same', async ({ context, page }) => {
    test.setTimeout(120_000);
    const started = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    await expect.poll(async () => (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us - started, { timeout: 60_000, intervals: [1_000] }).toBeGreaterThan(10 * SECOND);
    await open(context, page, `/?t=${started + 5 * SECOND}`);
    const recorded = page.locator('a.tile canvas[data-recorded-picture]');
    await expect(recorded).toHaveCount(2, { timeout: 30_000 });
    // One tile above the other, as in the small window below, which shows no more of either picture.
    const large = { width: 900, height: 1000 };
    await page.setViewportSize(large);
    await page.waitForTimeout(2_500);
    await expect(page.locator('a.tile canvas')).toHaveCount(2);
    await look(page, { keep: 'large' });
    await page.evaluate(() => {
      const added = (window as GridWindow).__added = { canvases: 0 };
      new MutationObserver((changes) => {
        for (const { addedNodes } of changes) for (const node of addedNodes) if (node instanceof HTMLCanvasElement && node.closest('a.tile')) added.canvases++;
      }).observe(document.body, { childList: true, subtree: true });
    });
    // The whole picture is under 640 × 360 now, for which a tile reads sub.
    await page.setViewportSize({ width: 640, height: 690 });
    await page.waitForTimeout(1_500);
    expect(await page.evaluate(() => (window as GridWindow).__added)).toEqual({ canvases: 0 });
    await expect(recorded).toHaveCount(2);
    await page.setViewportSize(large);
    await page.waitForTimeout(1_000);
    expect(await page.evaluate(() => (window as GridWindow).__added)).toEqual({ canvases: 0 });
    expect((await look(page, { against: 'large' })).off).toBeLessThan(3);
  });

  test('with the server gone, a tile keeps its last picture through a resize, W, the timeline and a new pixel ratio', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    await expect.poll(() => drawn(page).then((counts) => Math.min(...counts))).toBeGreaterThan(5);
    await fixture.stopServer();
    await expect(page.locator('a.tile[data-stale]')).toHaveCount(2, { timeout: 30_000 });
    const first = await look(page, { keep: 'last' });
    expect(first.spread).toBeGreaterThan(40);
    const kept = async (what: string) => {
      const now = await look(page);
      expect(now.inside, what).toBe(true);
      expect(now.middle, `${what}: the middle of the picture is still there`).toBeLessThan(first.middle + 0.1);
      expect(now.spread, what).toBeGreaterThan(40);
    };
    await page.setViewportSize({ width: 1100, height: 1000 });
    await kept('a smaller window');
    await page.setViewportSize({ width: 1440, height: 900 });
    await kept('the window as it was');
    await page.keyboard.press('w');
    await kept('W, the whole picture');
    await page.keyboard.press('w');
    await kept('W again');
    expect((await look(page, { against: 'last' })).off, 'after W and back').toBeLessThan(3);
    await page.keyboard.press('t');
    await expect(page.locator('[data-overview]')).toBeVisible();
    await kept('the timeline open');
    await page.keyboard.press('t');
    await expect(page.locator('[data-overview]')).toHaveCount(0);
    if (browserName === 'chromium') {
      const cdp = await context.newCDPSession(page);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
      await expect.poll(() => page.evaluate(() => devicePixelRatio)).toBe(2);
      await kept('a sharper screen');
    }
    // Everything it held is still held, as it was.
    await expect.poll(async () => (await look(page, { against: 'last' })).off).toBeLessThan(3);
  });
});
