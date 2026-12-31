import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import type { IncidentPage, Info } from '../../src/lib/sw/api';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import { pictureAt, type Zoom } from '../../src/ui/picture-zoom';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A single camera that fills its space, like the grid (CAMFILL), against the fixture server. Every context goes through
// useLoopbackApp before its first page. No picture of a camera is saved, opened or attached: sizes, attributes and the
// media worker's box probe only.

const S = 1_000_000;
type Place = [number, number, number, number];
type Rect = { x: number; y: number; w: number; h: number };
type TestWindow = Window & {
  swCameraZoom?: () => Zoom & { box: { left: number; top: number; width: number; height: number } | null };
  swCameraPicture?: () => { stats: { canvasBytes: number; drawn: number } | null };
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
};

/** The picture area, the canvas on show in it, and the whole picture's box, which reaches outside the area where Fill cuts it off. */
const geometry = (page: Page) => page.evaluate(() => {
  const rect = (element: Element): { x: number; y: number; w: number; h: number } => {
    const { x, y, width: w, height: h } = element.getBoundingClientRect();
    return { x, y, w, h };
  };
  const stage = document.querySelector('[data-camera-screen] .stage')!;
  const canvas = stage.querySelector('canvas.shown');
  const box = (window as TestWindow).swCameraZoom?.().box;
  return { stage: rect(stage), canvas: canvas && rect(canvas), picture: box ? { x: box.left, y: box.top, w: box.width, h: box.height } : null };
});
const near = (a: number, b: number) => Math.abs(a - b) <= 1.5;
type Geometry = Awaited<ReturnType<typeof geometry>>;
const same = (a: Rect, b: Rect) => near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h);
/**
 * Whether a 16:9 picture is as Fill puts it here: covering the area with no limit to what that cuts off, centred, on a
 * canvas that is the area's size and no larger.
 */
const filled = ({ stage, canvas, picture }: Geometry) => {
  if (!canvas || !picture) return false;
  const h = Math.max(stage.w * 9 / 16, stage.h), w = h * 16 / 9;
  return same(picture, { x: stage.x + (stage.w - w) / 2, y: stage.y + (stage.h - h) / 2, w, h }) && same(canvas, stage);
};
const whole = ({ stage, canvas, picture }: Geometry) =>
  !!canvas && !!picture && same(canvas, picture) && near(canvas.h, Math.min(stage.w * 9 / 16, stage.h));
/** The canvas's own size in device pixels, as the media worker has it. */
const canvasPixels = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraPicture!().stats!.canvasBytes / 4);
const probe = (page: Page, lane: 'live' | 'recorded' = 'live') => page.evaluate((which) => (window as TestWindow).swCameraProbe?.(which) ?? null, lane);
const zoomOf = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraZoom!());

test.describe('a single camera fills its space', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let id: string;
  let cookie: Awaited<ReturnType<RecorderFixture['sessionCookie']>>;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    id = fixture.cameras[0].id;
    cookie = await fixture.sessionCookie();
    // Three swaying objects. One at the picture's very top: in a wide window Fill cuts off the strip it is in. One at
    // its left edge, cut off in a tall window, and one lower down which the edge of a tall window goes through.
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const sway = (a: Place, b: Place) => Array.from({ length: 60 }, (_, leg) => ({
      from_us: t0 + leg * 10 * S, to_us: t0 + (leg + 1) * 10 * S - 1, from: leg % 2 ? b : a, to: leg % 2 ? a : b,
    }));
    await fixture.scriptAnalysis([
      ...sway([0.3, 0, 0.1, 0.1], [0.6, 0, 0.1, 0.1]),
      ...sway([0.02, 0.4, 0.08, 0.14], [0.1, 0.4, 0.08, 0.14]),
      ...sway([0.16, 0.65, 0.18, 0.14], [0.28, 0.65, 0.18, 0.14]),
    ]);
  });
  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size: { width: number; height: number }, path = `/camera/${id}`) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
    await page.goto(fixture.origin + path);
    await expect(page.locator('.stage canvas.shown')).toBeVisible({ timeout: 30_000 });
  }

  test('a wide window and a tall one are covered completely, and a phone upright has the whole picture', async ({ context, page }) => {
    // Wide: it was black at both sides of the picture.
    await open(context, page, { width: 2000, height: 900 });
    await expect.poll(async () => filled(await geometry(page)), { message: 'filled in a wide window' }).toBe(true);
    // The canvas holds what the window shows, not the whole picture.
    await expect.poll(() => canvasPixels(page)).toBe(2000 * 900);
    await page.setViewportSize({ width: 1430, height: 1988 });
    await expect.poll(async () => filled(await geometry(page)), { message: 'filled in a tall window' }).toBe(true);
    await expect.poll(() => canvasPixels(page)).toBe(1430 * 1988);
    await page.setViewportSize({ width: 390, height: 844 });
    await expect.poll(async () => whole(await geometry(page)), { message: 'whole on a phone upright' }).toBe(true);
    await page.keyboard.press('w');
    await page.setViewportSize({ width: 844, height: 390 });
    await expect.poll(async () => filled(await geometry(page)), { message: 'W does nothing upright; the choice holds on its side' }).toBe(true);
  });

  test('the choice is one for this device: W and the menu, live, recorded and in the Events player, and a reload keeps it', async ({ context, page }) => {
    test.setTimeout(180_000);
    await open(context, page, { width: 2000, height: 900 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    await page.evaluate(() => { (window as unknown as { kept: Element }).kept = document.querySelector('.stage canvas.shown')!; });
    await page.keyboard.press('w');
    await expect.poll(async () => whole(await geometry(page))).toBe(true);
    expect(await page.evaluate(() => (window as unknown as { kept: Element }).kept === document.querySelector('.stage canvas.shown')), 'the same picture').toBe(true);
    await page.reload();
    await expect(page.locator('.stage canvas.shown')).toBeVisible({ timeout: 30_000 });
    expect(whole(await geometry(page))).toBe(true);
    await page.locator('[data-boxes-button]').click();
    const menu = page.locator('[data-boxes-menu]');
    await expect(menu.getByRole('radio', { name: 'Whole' })).toBeChecked();
    await menu.getByRole('radio', { name: 'Fill' }).check();
    await page.keyboard.press('Escape');
    await expect.poll(async () => filled(await geometry(page))).toBe(true);

    let event: string | undefined;
    // Old enough that its footage does not catch up with now, which would turn the player live.
    await expect.poll(async () => {
      const first = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&order=asc&limit=1`)).value.items[0];
      event = first?.id;
      return first ? (await fixture.api<Info>('GET', '/info')).value.now_us - first.start_us : 0;
    }, { timeout: 60_000 }).toBeGreaterThan(20 * S);
    await page.goto(`${fixture.origin}/events?ev=${event}`);
    const player = page.locator('[data-events-player] [data-camera-screen]');
    await expect(player).toHaveAttribute('data-picture-kind', 'recorded', { timeout: 30_000 });
    await expect.poll(async () => filled(await geometry(page)), { message: 'filled in the Events player' }).toBe(true);
    await page.keyboard.press('w');
    await expect.poll(async () => whole(await geometry(page)), { message: 'whole in the Events player' }).toBe(true);
    expect(await page.evaluate(() => localStorage.getItem('sw.device.cameraFit'))).toBe('"whole"');
  });

  test('a box Fill cuts off is marked at the edge and its zoom can reach it; zooming out stops at Fill', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 2000, height: 860 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    // 860 of 1125: the strip above 0.118 is cut off, and with it the whole box.
    await expect.poll(async () => (await probe(page))?.boxes.map((box) => box.notch?.edge ?? null), { timeout: 30_000 }).toContain('top');
    // The camera's name and time are drawn on the canvas, which is all in view.
    const { stage } = await geometry(page);
    const worker = page.workers().find((each) => each.url().includes('/media-worker-'))!;
    await worker.evaluate(() => {
      const drawn: number[] = [];
      (self as unknown as { textAt: number[] }).textAt = drawn;
      const fillText = OffscreenCanvasRenderingContext2D.prototype.fillText;
      OffscreenCanvasRenderingContext2D.prototype.fillText = function (text, x, y, ...rest) {
        if (this.canvas.width > 1000) drawn.push(this.getTransform().transformPoint({ x, y }).y);
        return fillText.call(this, text, x, y, ...rest);
      };
    });
    const textAt = () => worker.evaluate(() => (self as unknown as { textAt: number[] }).textAt);
    await expect.poll(async () => (await textAt()).length).toBeGreaterThan(4);
    expect(Math.min(...await textAt())).toBeGreaterThan(0);
    expect(Math.max(...await textAt())).toBeLessThan(stage.h);
    const point = { x: stage.x + stage.w / 2, y: stage.y + stage.h / 2 };
    await page.mouse.move(point.x, point.y);
    await page.keyboard.down('Control');
    for (let i = 0; i < 4; i++) await page.mouse.wheel(0, -100);
    await page.keyboard.up('Control');
    await expect.poll(async () => (await zoomOf(page)).level).toBeGreaterThan(2);
    for (let i = 0; i < 4; i++) await page.mouse.wheel(0, -1000);
    // The picture's top edge is at the window's.
    const top = async () => {
      const [g, zoom] = [await geometry(page), await zoomOf(page)];
      return pictureAt(zoom, { x: 0.5, y: (g.stage.y - g.picture!.y) / g.picture!.h }).y;
    };
    await expect.poll(async () => Math.abs(await top())).toBeLessThan(1e-3);
    await page.keyboard.down('Control');
    for (let i = 0; i < 8; i++) await page.mouse.wheel(0, 100);
    await page.keyboard.up('Control');
    await expect.poll(async () => zoomOf(page)).toMatchObject({ level: 1, x: 0, y: 0 });
    expect(filled(await geometry(page))).toBe(true);
  });

  test('a tall window: the sides cut off are in reach by 2×, and boxes are drawn, marked and pressed where they are', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 1430, height: 1988 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    const { stage, picture } = await geometry(page);
    // What the window shows of the picture's width: about 0.3 to 0.7 of it.
    const from = (stage.x - picture!.x) / picture!.w;
    expect(from).toBeCloseTo(0.298, 2);
    /** The object at `y` as the worker last drew it, once it has. */
    const box = async (y: number) => (await probe(page))?.boxes.find((each) => Math.abs(each.picture[1] - y) < 0.02) ?? null;
    /** A press on the middle of what the window shows of the object at `y`, once its box is drawn and not only marked. */
    const press = async (y: number) => {
      let drawn: Awaited<ReturnType<typeof box>> = null;
      await expect.poll(async () => { drawn = await box(y); return drawn?.notch; }, { timeout: 30_000 }).toBeNull();
      const [zoom, { stage: area, picture: whole }, at] = [await zoomOf(page), await geometry(page), drawn!.picture as Place];
      // The probe reads the canvas pixel by pixel, which can hold the media worker for a second or two: a press is
      // answered once it draws again.
      await page.waitForTimeout(500);
      const across = (x: number) => whole!.x + (x - zoom.x) * zoom.level * whole!.w;
      const left = Math.max(area.x, across(at[0])), right = Math.min(area.x + area.w, across(at[0] + at[2]));
      expect(right - left, 'some of it is in the window').toBeGreaterThan(20);
      await page.mouse.click((left + right) / 2, whole!.y + (at[1] + at[3] / 2 - zoom.y) * zoom.level * whole!.h);
    };
    const selected = page.locator('[data-camera-screen][data-selected-event]:not([data-selected-event=""])');

    // The one at the left edge is out of the window: a mark on its left edge. The one the edge goes through is drawn,
    // its label inside the window.
    await expect.poll(async () => (await box(0.4))?.notch?.edge ?? null, { timeout: 30_000 }).toBe('left');
    await expect.poll(async () => { const found = await box(0.65); return !!found && !found.notch && (found.label?.canvas[0] ?? -1) >= 0; }, { timeout: 15_000 }).toBe(true);

    // Zoomed to 2× the picture's left and right edges both come to the window's.
    await page.mouse.move(stage.x + stage.w / 2, stage.y + stage.h / 2);
    await page.keyboard.down('Control');
    for (let i = 0; i < 40 && (await zoomOf(page)).level < 2; i++) {
      const before = (await zoomOf(page)).level;
      await page.mouse.wheel(0, -5);
      await expect.poll(async () => (await zoomOf(page)).level).toBeGreaterThan(before);
    }
    await page.keyboard.up('Control');
    expect((await zoomOf(page)).level).toBeGreaterThanOrEqual(2);
    expect((await zoomOf(page)).level).toBeLessThan(2.2);
    const edge = async (side: 'left' | 'right') => {
      const [g, zoom] = [await geometry(page), await zoomOf(page)];
      const at = side === 'left' ? g.stage.x : g.stage.x + g.stage.w;
      return pictureAt(zoom, { x: (at - g.picture!.x) / g.picture!.w, y: 0.5 }).x;
    };
    for (let i = 0; i < 4; i++) await page.mouse.wheel(2000, 0);
    await expect.poll(async () => Math.abs(await edge('right') - 1)).toBeLessThan(1e-3);
    for (let i = 0; i < 8; i++) await page.mouse.wheel(-2000, 0);
    await expect.poll(async () => Math.abs(await edge('left'))).toBeLessThan(1e-3);

    // There the box that was cut off is drawn, and a press on it opens its event.
    await press(0.4);
    await expect(selected).toHaveCount(1);

    // At 1× again, a press on the part in view of the box the edge goes through opens its event.
    await page.goto(`${fixture.origin}/camera/${id}`);
    await expect(page.locator('.stage canvas.shown')).toBeVisible({ timeout: 30_000 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    await expect(selected).toHaveCount(0);
    await press(0.65);
    await expect(selected).toHaveCount(1);
  });

  test('no live picture is drawn with the part of one size and the canvas of another through resizes, W and the zoom', async ({ context, page }) => {
    test.setTimeout(90_000);
    await open(context, page, { width: 1440, height: 900 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    const drawn = () => page.evaluate(() => (window as TestWindow).swCameraPicture!().stats!.drawn);
    const hand = await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.platform)) ? 'Meta' : 'Control';
    const before = await drawn();
    let zoomed = 0;
    // Wide and tall in turn, through the 180 ms moves of W and of the zoom as well as after them.
    for (let step = 0; step < 30; step++) {
      await page.setViewportSize(step % 2 ? { width: 1440, height: 900 } : { width: 700 + 20 * step, height: 1000 });
      if (step % 5 === 1) await page.keyboard.press('w');
      if (step % 3 === 0) await page.keyboard.press(step % 12 < 6 ? `${hand}+ArrowUp` : `${hand}+ArrowDown`);
      await page.waitForTimeout(step % 4 ? 60 : 240);
      zoomed = Math.max(zoomed, (await zoomOf(page)).level);
    }
    expect(zoomed).toBeGreaterThan(1.2);
    await expect.poll(async () => await drawn() - before, { message: 'pictures drawn meanwhile' }).toBeGreaterThan(20);
    expect((await probe(page))!.offProportion).toBeLessThan(0.02);
  });

  test('on a large 2× screen the canvas is the window’s own pixels, zoomed too', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, deviceScaleFactor: 2 });
    const page = await context.newPage();
    await open(context, page, { width: 2560, height: 1340 });
    await expect.poll(async () => filled(await geometry(page))).toBe(true);
    await expect.poll(() => canvasPixels(page), { timeout: 15_000 }).toBe(5120 * 2680);
    await page.mouse.move(1280, 670);
    await page.keyboard.down('Control');
    for (let i = 0; i < 4; i++) await page.mouse.wheel(0, -100);
    await page.keyboard.up('Control');
    await expect.poll(async () => (await zoomOf(page)).level).toBeGreaterThan(2);
    // The figures are read once a second.
    await page.waitForTimeout(1_500);
    expect(await canvasPixels(page)).toBe(5120 * 2680);
    await context.close();
  });
});
