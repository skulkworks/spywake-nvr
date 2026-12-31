import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { chromium, expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { ASPECT, layout } from '../../src/ui/grid';
import { chromeLaunchOptions } from '../../playwright.config';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

// Arrange, the grid's editing mode ("Arrange"), against a recorder with simulated cameras. Every
// context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted.
//
// Input: mouse moves, presses, drags, right-clicks and key presses are real browser input in both browsers, and so is
// a touchscreen tap. A finger held, dragged or scrolled is real touch input in Chrome (the DevTools protocol's
// Input.dispatchTouchEvent); Playwright has no raw touch input for WebKit, so those run in Chrome only.
//
// Pictures: no test reads a pixel of a camera picture. Most tests stop the live pictures before the page loads (the
// media socket is answered in the test and never reaches the recorder), which also keeps the load down; the test of
// pictures running through Arrange reads only the pipeline's own counters. The screenshots are
// taken with the media socket stopped and every tile's canvas hidden, a generated test picture (a 16:9 grid of numbered
// squares) drawn in its place.

type TestWindow = Window & {
  swGridPictures?: () => { cameras: Record<string, { view: number; started: boolean; paused: boolean; pictured: boolean }> };
};

type Drawn = { id: string; span: string; x: number; y: number; w: number; h: number };

/** Every tile as drawn, in the order drawn, relative to the arrangement. */
function drawn(page: Page): Promise<Drawn[]> {
  return page.evaluate(() => {
    const grid = document.querySelector('[data-grid]')!.getBoundingClientRect();
    return [...document.querySelectorAll<HTMLElement>('a.tile')].map((tile) => {
      const r = tile.getBoundingClientRect();
      return { id: tile.dataset.camera!, span: tile.dataset.span!, x: r.x - grid.x, y: r.y - grid.y, w: r.width, h: r.height };
    });
  });
}

/** Where the whole picture of a framed tile sits: its canvas holds the part of it inside the tile. */
function picturePlace(page: Page, id: string): Promise<{ left: number; top: number; width: number; height: number }> {
  return page.evaluate((id) => {
    const [left, top, width, height] = document.querySelector<HTMLElement>(`a.tile[data-camera="${CSS.escape(id)}"] .frame`)!.dataset.picture!.split(' ').map(Number);
    return { left, top, width, height };
  }, id);
}

async function centre(page: Page, selector: string) {
  const box = (await page.locator(selector).boundingBox())!;
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

/** A mouse drag in small steps, so every tile on the way is passed over. */
async function mouseDrag(page: Page, from: { x: number; y: number }, to: { x: number; y: number }, release = true) {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(from.x + ((to.x - from.x) * i) / 12, from.y + ((to.y - from.y) * i) / 12);
  if (release) await page.mouse.up();
}

/** One finger, as real touch input in Chrome. */
async function finger(page: Page) {
  const cdp = await page.context().newCDPSession(page);
  const send = (type: string, points: { x: number; y: number }[]) => cdp.send('Input.dispatchTouchEvent', {
    type, touchPoints: points.map(({ x, y }) => ({ id: 1, x, y, radiusX: 1, radiusY: 1, force: 1 })),
  } as never);
  return {
    down: (at: { x: number; y: number }) => send('touchStart', [at]),
    move: async (from: { x: number; y: number }, to: { x: number; y: number }, steps = 12) => {
      for (let i = 1; i <= steps; i++) await send('touchMove', [{ x: from.x + ((to.x - from.x) * i) / steps, y: from.y + ((to.y - from.y) * i) / steps }]);
    },
    up: () => send('touchEnd', []),
  };
}

const tile = (id: string) => `a.tile[data-camera="${id}"]`;
const grip = (id: string) => `[data-grip="${id}"]`;
const sizeButton = (id: string) => `[data-size="${id}"]`;

/** Where the screenshots go. */
const SHOTS = join(root, 'web/test-results/shots/ui-p3c');

/**
 * For the screenshots: every tile's picture replaced by a test picture drawn here, never camera video. Each tile's
 * canvas (never drawn: the media socket is answered in the test) is hidden, and a canvas of the whole picture's box is put in
 * its place showing a 16:9 picture of numbered squares, 16 across and 9 down, so what a crop leaves out can be read off.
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
      const [left, top, width, height] = frame.dataset.picture!.split(' ').map(Number);
      Object.assign(picture.style, { left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px` });
      picture.style.position = 'absolute';
      picture.style.opacity = '1';
      const scale = devicePixelRatio || 1;
      picture.width = Math.round(width * scale);
      picture.height = Math.round(height * scale);
      const context = picture.getContext('2d')!;
      context.scale(picture.width / 16, picture.height / 9);
      for (let row = 0; row < 9; row++) {
        for (let column = 0; column < 16; column++) {
          const even = (row + column) % 2 === 0;
          context.fillStyle = row === 0 || row === 8 ? (even ? '#8a5a35' : '#6b4429') : even ? '#4a5a6e' : '#3a4757';
          context.fillRect(column, row, 1, 1);
        }
      }
      context.setTransform(1, 0, 0, 1, 0, 0);
      const cell = picture.width / 16;
      context.fillStyle = 'rgba(255, 255, 255, 0.85)';
      context.font = `600 ${Math.max(8, cell * 0.34)}px system-ui, sans-serif`;
      context.textAlign = 'center';
      context.textBaseline = 'middle';
      for (let row = 0; row < 9; row++) {
        for (let column = 0; column < 16; column++) {
          context.fillText(String(row * 16 + column + 1), (column + 0.5) * cell, (row + 0.5) * (picture.height / 9));
        }
      }
    }
  });
}

test.describe('Arrange', () => {
  let fixture: RecorderFixture;
  let viewer: Cookie;
  let partial: Cookie;
  let installation: string;
  const viewerId = randomUUID();
  const partialId = randomUUID();
  let ids: string[] = [];
  const key = (user: string = viewerId) => `sw.grid.${installation}.${user}`;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(6);
    installation = (await fixture.api<Info>('GET', '/info')).value.id;
    ids = fixture.cameras.map((camera) => camera.id);
    const grants = (count: number) => ids.slice(0, count).map((camera_id) => ({ camera_id, live: true, playback: true }));
    await fixture.user(viewerId, { role: 'viewer', name: 'Arrange viewer', grants: grants(6) });
    // Someone who sees five of the six: the sixth is in their saved layout but has no tile, as a hidden camera.
    await fixture.user(partialId, { role: 'viewer', name: 'Arrange partial', grants: grants(5) });
    viewer = await fixture.sessionCookie(viewerId);
    partial = await fixture.sessionCookie(partialId);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /**
   * A signed-in context on the grid. `seed` goes into storage once, before the first load; `pictures` false (the
   * default) answers the media socket in the test, so no stream is requested from the recorder.
   */
  async function open(context: BrowserContext, page: Page, options: { seed?: string; pictures?: boolean; cookie?: Cookie; user?: string; size?: [number, number]; tiles?: number } = {}) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([options.cookie ?? viewer]);
    if (options.seed !== undefined) {
      await context.addInitScript(([key, value]) => {
        if (sessionStorage.getItem('seeded')) return;
        localStorage.setItem(key, value);
        sessionStorage.setItem('seeded', '1');
      }, [key(options.user), options.seed] as const);
    }
    if (!options.pictures) await page.routeWebSocket(/\/v0\/media/, () => {});
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const [width, height] = options.size ?? [1440, 900];
    await page.setViewportSize({ width, height });
    // Tiles move to their new places at once, so a box read is where the tile is going.
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(options.tiles ?? (options.cookie === partial ? 5 : 6));
    return { errors };
  }

  const stored = (page: Page, user = viewerId) => page.evaluate((key) => localStorage.getItem(key), key(user));
  const bar = (page: Page) => page.locator('[data-arrange-bar]');
  const arranging = (page: Page) => page.locator('[data-grid][data-arranging]');
  const order = async (page: Page) => (await drawn(page)).map((t) => t.id);

  /** The tiles once they have stopped moving: the same boxes read twice, 150 ms apart, after the grid area's last resize. */
  async function settled(page: Page): Promise<Drawn[]> {
    let last = '';
    return expect.poll(async () => {
      const now = JSON.stringify(await drawn(page));
      const same = now === last;
      last = now;
      return same;
    }, { intervals: [150] }).toBe(true).then(async () => drawn(page));
  }

  /** Someone new who sees the first `count` cameras, and a way to change what they see. */
  async function person(count: number) {
    const id = randomUUID();
    const grants = (n: number) => ids.slice(0, n).map((camera_id) => ({ camera_id, live: true, playback: true }));
    await fixture.user(id, { role: 'viewer', name: 'Arrange person', grants: grants(count) });
    const cookie = await fixture.sessionCookie(id);
    const share = async (n: number) => {
      const current = await fixture.api('GET', '/users/' + id);
      await fixture.user(id, { role: 'viewer', name: 'Arrange person', grants: grants(n) }, current.etag);
    };
    return { id, cookie, share };
  }

  test('the Arrange button and A enter it; the bar says what is arranged; A with a modifier does nothing', async ({ context, page }) => {
    const { errors } = await open(context, page);
    const button = page.locator('[data-arrange-toggle]');
    await expect(button).toBeVisible();
    await expect(button).toHaveAttribute('aria-pressed', 'false');
    // Beside the timeline's button, after it, as in the Mac app.
    const [arrangeBox, timelineBox] = [await button.boundingBox(), await page.locator('[data-overview-toggle]').boundingBox()];
    expect(arrangeBox!.x).toBeGreaterThan(timelineBox!.x);

    await button.click();
    await expect(bar(page)).toBeVisible();
    await expect(bar(page)).toContainText('Arrange · This device only');
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-grip]')).toHaveCount(6);
    await expect(page.locator('[data-size]')).toHaveCount(6);
    await expect(page.locator(sizeButton(ids[0]))).toHaveText('1×1');
    await expect(bar(page).locator('[data-columns="0"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-arrange-result]')).toHaveText(/^Every camera fits · rows of /);
    // While arranging the grid's area is under the bar.
    const barBox = (await bar(page).boundingBox())!;
    const areaBox = (await page.locator('[data-grid-area]').boundingBox())!;
    expect(areaBox.y).toBeGreaterThanOrEqual(barBox.y + barBox.height - 0.5);
    await page.locator('[data-arrange-cancel]').click();
    await expect(bar(page)).toHaveCount(0);
    await expect(page.locator('[data-grip]')).toHaveCount(0);

    for (const chord of ['Shift+A', 'Control+a', 'Alt+a', 'Meta+a']) {
      await page.keyboard.press(chord);
      await expect(bar(page), chord).toHaveCount(0);
    }
    await page.keyboard.press('a');
    await expect(bar(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(bar(page)).toHaveCount(0);
    // Nothing was changed, so nothing was stored.
    expect(await stored(page)).toBeNull();
    expect(errors).toEqual([]);
  });

  test('Arrange cameras in a tile’s menu opens Arrange with its size picker, which says why a size cannot be had', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.locator(tile(ids[2])).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Arrange cameras' }).click();
    await expect(bar(page)).toBeVisible();
    const picker = page.locator('[data-span-picker]');
    await expect(picker).toBeVisible();
    await expect(picker).toContainText('Camera 3');
    await expect(picker).toContainText('picking a size switches to');
    // 1×3 and 3×1 are never offered, and say why.
    for (const [cs, rs] of [[3, 1], [1, 3]]) {
      const cell = picker.locator(`[data-cs="${cs}"][data-rs="${rs}"]`);
      await expect(cell).toHaveAttribute('aria-disabled', 'true');
      await expect(cell).toHaveAttribute('data-reason', 'Would show under half the picture');
      await cell.hover();
      await expect(picker.locator('[data-span-what]')).toContainText('Would show under half the picture');
      // A real click, though the browser test would refuse a cell marked disabled.
      await cell.click({ force: true });
      await expect(picker).toBeVisible();
    }
    await picker.locator('[data-cs="2"][data-rs="2"]').hover();
    await expect(picker.locator('[data-span-what]')).toHaveText(/^2 × 2\s*square$/);
    await picker.locator('[data-cs="1"][data-rs="2"]').hover();
    await expect(picker.locator('[data-span-what]')).toHaveText(/^1 × 2\s*tall$/);

    // Picking a size in Fit all switches to columns and says so.
    await picker.locator('[data-cs="2"][data-rs="2"]').click();
    await expect(picker).toHaveCount(0);
    await expect(page.locator('[data-arrange-notice]')).toHaveText(/^Switched to \d columns so the tile can be larger$/);
    await expect(page.locator(tile(ids[2]))).toHaveAttribute('data-span', '2×2');
    await expect(page.locator(sizeButton(ids[2]))).toHaveText('2×2');
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'layout');

    // In two columns 3 × 2 needs three; a click on it changes nothing.
    await bar(page).locator('[data-columns="2"]').click();
    // In Fill two columns scroll. The tile is brought into view first: a scroll closes the picker, and the browser
    // reports a scroll at its next frame, which would otherwise come after the right-click.
    await page.locator(tile(ids[4])).scrollIntoViewIfNeeded();
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
    await page.locator(tile(ids[4])).click({ button: 'right' });
    await expect(picker).toContainText('Camera 5');
    const wide = picker.locator('[data-cs="3"][data-rs="2"]');
    await expect(wide).toHaveAttribute('data-reason', 'Needs 3 columns');
    await wide.click({ force: true });
    await expect(picker.locator('[data-span-what]')).toContainText('Needs 3 columns');
    await expect(page.locator(tile(ids[4]))).toHaveAttribute('data-span', '1×1');
    // Esc closes the picker; Done keeps the changes.
    await page.keyboard.press('Escape');
    await expect(picker).toHaveCount(0);
    await expect(bar(page)).toBeVisible();
    await page.locator('[data-arrange-done]').click();
    await expect(bar(page)).toHaveCount(0);
    const saved = JSON.parse((await stored(page))!);
    expect(saved).toMatchObject({ v: 2, pictures: 'fill', cols: 2, spans: { [ids[2]]: [2, 2] } });
    expect(errors).toEqual([]);
  });

  test('columns lay the tiles out as the model does; counts the window cannot show are disabled, and left out on a phone', async ({ context, page }) => {
    const { errors } = await open(context, page, { size: [700, 800] });
    await page.keyboard.press('a');
    // A 700 px grid area shows 4 columns at 160 px.
    for (const cols of [1, 2, 3, 4]) await expect(bar(page).locator(`[data-columns="${cols}"]`)).toBeEnabled();
    for (const cols of [5, 6]) {
      const button = bar(page).locator(`[data-columns="${cols}"]`);
      await expect(button).toBeDisabled();
      await expect(button).toHaveAttribute('title', 'This window fits 4 columns');
    }
    await bar(page).locator('[data-columns="3"]').click();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '3');
    await expect(page.locator('[data-arrange-result]')).toHaveText('2 rows · fits the window');
    const measureArea = () => page.locator('[data-grid-area]').evaluate((element) => {
      const style = getComputedStyle(element);
      return { W: element.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight), H: element.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom) };
    });
    const area = await measureArea();
    const model = layout(Array(6).fill({ cs: 1, rs: 1 }), 3, area.W, area.H, { pictures: 'fill' });
    const tiles = await drawn(page);
    tiles.forEach((t, i) => {
      expect(Math.abs(t.x - model.tiles[i].x) < 0.6 && Math.abs(t.y - model.tiles[i].y) < 0.6 && Math.abs(t.w - model.tiles[i].w) < 0.6, `tile ${i}`).toBe(true);
    });
    await bar(page).locator('[data-columns="1"]').click();
    // In Fill one column of six would crop over half of each picture's height to fit: it scrolls, and says why.
    const one = layout(Array(6).fill({ cs: 1, rs: 1 }), 1, area.W, area.H, { pictures: 'fill' });
    expect(one.scrolls).toBe('flat');
    await expect(page.locator('[data-arrange-result]')).toHaveText('6 rows · scrolls, so each picture keeps at least half of its height');
    // Scrolling is what Fill asks for: plain text, not the warning colour.
    await expect(page.locator('[data-arrange-result]')).not.toHaveClass(/\bwarn\b/);
    // With Whole picture it fits.
    await bar(page).locator('[data-pictures="whole"]').click();
    const whole = layout(Array(6).fill({ cs: 1, rs: 1 }), 1, area.W, area.H, { pictures: 'whole' });
    await expect(page.locator('[data-arrange-result]')).toHaveText(whole.mode === 'fit' ? '6 rows · fits the window' : '6 rows · scrolls, tiles would be too small');
    // Shorter, one column scrolls because the tiles would be too small, and says so in either setting.
    await page.setViewportSize({ width: 700, height: 560 });
    await expect.poll(async () => layout(Array(6).fill({ cs: 1, rs: 1 }), 1, (await measureArea()).W, (await measureArea()).H).mode).toBe('scroll');
    await expect(page.locator('[data-arrange-result]')).toHaveText('6 rows · scrolls, tiles would be too small');
    await bar(page).locator('[data-pictures="fill"]').click();
    await expect(page.locator('[data-arrange-result]')).toHaveText('6 rows · scrolls, tiles would be too small');

    // A phone in portrait: the bar takes two lines, and the counts it cannot show are not there at all.
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(bar(page).locator('[data-columns]')).toHaveCount(3);
    await expect(bar(page).locator('[data-columns]')).toHaveText(['Fit all', '1', '2']);
    const [reset, columns] = [await page.locator('[data-arrange-done]').boundingBox(), await bar(page).locator('[data-columns="0"]').boundingBox()];
    expect(columns!.y).toBeGreaterThan(reset!.y + reset!.height - 1);
    expect(errors).toEqual([]);
  });

  test('Pictures: Fill and Whole preview at once; Cancel puts it back, Reset keeps it, Done keeps it with no layout', async ({ context, page }) => {
    const { errors } = await open(context, page);
    const grid = page.locator('[data-grid]');
    const areaWidth = () => page.locator('[data-grid-area]').evaluate((element) => element.clientWidth);
    const gridWidth = async () => (await grid.boundingBox())!.width;
    // Fill is the default: six cameras in Fit all at 1440 × 900 are 2 · 2 · 2 over the whole area; with Whole picture
    // they are 2 · 2 · 2 with bands at the sides. Both fit.
    await expect(grid).toHaveAttribute('data-mode', 'fit');
    await expect(grid).toHaveAttribute('data-cols', '2');
    expect(Math.abs(await gridWidth() - await areaWidth())).toBeLessThanOrEqual(1);
    await page.keyboard.press('a');
    const fill = bar(page).locator('[data-pictures="fill"]');
    const whole = bar(page).locator('[data-pictures="whole"]');
    await expect(fill).toHaveAttribute('aria-pressed', 'true');
    await expect(whole).toHaveAttribute('aria-pressed', 'false');
    // After Columns in the bar.
    expect((await whole.boundingBox())!.x).toBeGreaterThan((await bar(page).locator('[data-columns="6"]').boundingBox())!.x);

    // Whole previews at once.
    await whole.click();
    await expect(whole).toHaveAttribute('aria-pressed', 'true');
    await expect(grid).toHaveAttribute('data-mode', 'fit');
    expect(await gridWidth()).toBeLessThan(await areaWidth() - 100);
    // Cancel puts it back and stores nothing.
    await page.locator('[data-arrange-cancel]').click();
    await expect(bar(page)).toHaveCount(0);
    expect(Math.abs(await gridWidth() - await areaWidth())).toBeLessThanOrEqual(1);
    expect(await stored(page)).toBeNull();

    // Done keeps it: the setting alone, Fit all stays Fit all.
    await page.keyboard.press('a');
    await whole.click();
    await page.locator('[data-arrange-done]').click();
    await expect(page.locator('[data-arrange-notice]')).toHaveText('Pictures shown whole on this device');
    expect(JSON.parse((await stored(page))!)).toEqual({ v: 2, pictures: 'whole' });
    await expect(grid).toHaveAttribute('data-kind', 'fit-all');
    await expect(grid).toHaveAttribute('data-mode', 'fit');
    // A reload reads it back.
    await page.reload();
    await expect(page.locator('a.tile')).toHaveCount(6);
    await expect(grid).toHaveAttribute('data-mode', 'fit');
    expect(await gridWidth()).toBeLessThan(await areaWidth() - 100);

    // Reset in Arrange keeps the setting: Fit all in the catalog order, still Whole; Done then has nothing to store.
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator('[data-arrange-reset]').click();
    await expect(whole).toHaveAttribute('aria-pressed', 'true');
    await expect(bar(page).locator('[data-columns="0"]')).toHaveAttribute('aria-pressed', 'true');
    await page.locator('[data-arrange-done]').click();
    expect(JSON.parse((await stored(page))!)).toEqual({ v: 2, pictures: 'whole' });

    // A layout keeps the setting with it.
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator('[data-arrange-done]').click();
    expect(JSON.parse((await stored(page))!)).toMatchObject({ v: 2, pictures: 'whole', cols: 3 });
    // Back to Fill and Fit all: nothing is stored.
    await page.keyboard.press('a');
    await fill.click();
    await page.locator('[data-arrange-reset]').click();
    await expect(fill).toHaveAttribute('aria-pressed', 'true');
    await page.locator('[data-arrange-done]').click();
    await expect(bar(page)).toHaveCount(0);
    expect(await stored(page)).toBeNull();
    expect(Math.abs(await gridWidth() - await areaWidth())).toBeLessThanOrEqual(1);
    expect(errors).toEqual([]);
  });

  test('in Fill a 1×1 whose picture is cropped is framed: dragging its picture moves the part shown, and Done keeps it', async ({ context, page }) => {
    // Three columns with a 2×2 and a 1×2 at 1440 × 900: in Fill the cells are 479 px wide and a quarter of the area high, so every 1×1 is cropped top and bottom.
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: { [ids[0]]: [2, 2], [ids[1]]: [1, 2] }, frames: {} });
    const { errors } = await open(context, page, { seed });
    const one = ids[3];
    await expect(page.locator(tile(one))).toHaveAttribute('data-span', '1×1');
    await page.keyboard.press('a');
    await settled(page);
    const box = (await page.locator(tile(one)).boundingBox())!;
    expect(box.width / box.height).toBeGreaterThan(16 / 9 + 0.1);
    const start = await picturePlace(page, one);
    expect(start.width / start.height).toBeCloseTo(ASPECT, 2);
    // Covering the tile, centred: as wide as the tile, taller than it, the middle shown.
    expect(start.width).toBeCloseTo(box.width, 0);
    expect(start.top).toBeCloseTo((box.height - start.height) / 2, 0);
    expect(start.top).toBeLessThan(-10);

    await expect(page.locator(tile(one))).toHaveClass(/\bframed\b/);
    await expect(page.locator(tile(one))).toHaveAccessibleName(/, framed$/);
    // A mouse drag on its picture frames it (it does not move the tile): 20 px down shows more of the top.
    const at = await centre(page, tile(one));
    await mouseDrag(page, at, { x: at.x + 40, y: at.y + 20 });
    const moved = await picturePlace(page, one);
    expect(moved.top).toBeCloseTo(start.top + 20, 0);
    expect(moved.left).toBeCloseTo(start.left, 1);
    expect(await order(page)).toEqual(ids);
    // Dragged far down, the frame stops at the top of the picture.
    await mouseDrag(page, at, { x: at.x, y: at.y + 200 });
    expect((await picturePlace(page, one)).top).toBeCloseTo(0, 1);
    await page.locator('[data-arrange-done]').click();
    const saved = JSON.parse((await stored(page))!);
    expect(saved.frames[one]).toEqual([0.5, 0]);
    // Drawn from the stored frame after Done.
    expect((await picturePlace(page, one)).top).toBeCloseTo(0, 1);

    // With Whole picture the same tile shows all its picture and is not framed; its frame is kept for Fill.
    await page.keyboard.press('a');
    await bar(page).locator('[data-pictures="whole"]').click();
    await expect(page.locator(tile(one))).not.toHaveClass(/\bframed\b/);
    const whole = await picturePlace(page, one);
    const wholeBox = (await page.locator(tile(one)).boundingBox())!;
    expect(whole.width).toBeCloseTo(wholeBox.width, 0);
    expect(whole.height).toBeCloseTo(wholeBox.height, 0);
    await page.locator('[data-arrange-done]').click();
    expect(JSON.parse((await stored(page))!).frames[one]).toEqual([0.5, 0]);
    expect(errors).toEqual([]);
  });

  /**
   * A page whose scrollbars take the room a style of the test's says (`setRoom`), whatever the system's own setting.
   * The server's Content-Security-Policy refuses a style the test adds, so the context bypasses it. Playwright starts
   * Chrome with --hide-scrollbars, so in Chrome the page is in a Chrome of its own without it (the project's other
   * arguments kept, its net log in a file of its own).
   */
  async function scrollbarPage(browser: Browser, browserName: string, room: number) {
    const own = browserName === 'chromium'
      ? await chromium.launch({
        channel: 'chrome', ignoreDefaultArgs: ['--hide-scrollbars'],
        args: chromeLaunchOptions.args.map((arg) => arg.startsWith('--log-net-log=') ? arg.replace(/(\.json)?$/, '-scrollbars.json') : arg),
      })
      : null;
    const context = await (own ?? browser).newContext({ ignoreHTTPSErrors: true, bypassCSP: true });
    const roomStyle = (px: number) => px === 0
      ? '* { scrollbar-width: none !important; }'
      : `::-webkit-scrollbar { width: ${px}px; height: ${px}px; background: #222; } ::-webkit-scrollbar-thumb { background: #888; }`;
    await context.addInitScript((text) => {
      const style = () => {
        const sheet = document.createElement('style');
        sheet.id = 'test-scrollbar';
        sheet.textContent = text;
        document.head.append(sheet);
      };
      if (document.head) style();
      else document.addEventListener('DOMContentLoaded', style);
    }, roomStyle(room));
    const page = await context.newPage();
    const setRoom = (px: number) => page.evaluate((text) => { document.getElementById('test-scrollbar')!.textContent = text; }, roomStyle(px));
    /** The width a scrollbar takes in the page now, measured as the grid screen does. */
    const measured = () => page.evaluate(() => {
      const probe = document.createElement('div');
      probe.style.cssText = 'position: fixed; left: -200px; top: 0; width: 100px; height: 100px; overflow: scroll';
      document.body.append(probe);
      const width = probe.offsetWidth - probe.clientWidth;
      probe.remove();
      return width;
    });
    /** Sets the window so the grid area, less its padding, is `width × height`, scrollbar or not. */
    const sizeArea = async (width: number, height: number) => {
      const box = () => page.locator('[data-grid-area]').evaluate((element: HTMLElement) => {
        const pad = parseFloat(getComputedStyle(element).paddingLeft);
        return { width: element.offsetWidth - 2 * pad, height: element.offsetHeight - 2 * pad };
      });
      const first = await box();
      const window = page.viewportSize()!;
      await page.setViewportSize({ width: window.width + width - first.width, height: window.height + height - first.height });
      expect(await box()).toEqual({ width, height });
    };
    /** The tile width and whether the grid scrolls, frame by frame. */
    const frames = (count: number) => page.evaluate((count) => new Promise<string[]>((done) => {
      const seen: string[] = [];
      const step = () => {
        const element = document.querySelector<HTMLElement>('[data-grid-area]')!;
        const width = document.querySelector('a.tile')!.getBoundingClientRect().width;
        seen.push(`${width.toFixed(2)} ${element.scrollHeight > element.clientHeight ? 'scrolls' : 'fits'}`);
        if (seen.length < count) requestAnimationFrame(step);
        else done(seen);
      };
      requestAnimationFrame(step);
    }), count);
    /** Settles within a few frames, then keeps one width and one state for forty. */
    const settlesOn = async (expected: string) => {
      await expect.poll(async () => [...new Set(await frames(10))], { timeout: 5_000 }).toEqual([expected]);
      expect([...new Set(await frames(40))]).toEqual([expected]);
    };
    return { context, page, setRoom, measured, sizeArea, settlesOn, close: async () => { await context.close(); await own?.close(); } };
  }

  // A saved two-column layout of six 1×1 tiles in Fill, in a 1,436 × 606 area. At the whole width
  // a cell would show under half of a picture's height, so it scrolls; in the width less a 15 px scrollbar it fits.
  const sixInTwo = JSON.stringify({ v: 2, cols: 2, order: ids, spans: {}, frames: {}, pictures: 'fill' });
  const wholeWidth = `${((1436 - 2) / 2).toFixed(2)} scrolls`;
  const lessScrollbar = `${((1436 - 15 - 2) / 2).toFixed(2)} fits`;

  test('with scrollbars that take room, the layout at the threshold never flips', async ({ browser, browserName }) => {
    const shown = await scrollbarPage(browser, browserName, 15);
    try {
      const { errors } = await open(shown.context, shown.page, { seed: sixInTwo });
      await shown.sizeArea(1436, 606);
      expect(await shown.measured()).toBe(15);
      // Placed in the width less the scrollbar's room, where the layout fits; Chrome keeps that room (the gutter) though
      // nothing scrolls, WebKit keeps no gutter for a styled scrollbar, and the measured width alone holds the layout.
      await shown.settlesOn(lessScrollbar);
      const gutter = await shown.page.locator('[data-grid-area]').evaluate((element: HTMLElement) => element.offsetWidth - element.clientWidth);
      expect(gutter).toBe(browserName === 'chromium' ? 15 : 0);
      // Taller, it fits the whole width without scrolling: no room is kept, and the tiles reach both edges.
      await shown.sizeArea(1436, 906);
      await shown.settlesOn(`${((1436 - 2) / 2).toFixed(2)} fits`);
      expect(await shown.page.locator('[data-grid-area]').evaluate((element: HTMLElement) => element.offsetWidth - element.clientWidth)).toBe(0);
      expect(errors).toEqual([]);
    } finally {
      await shown.close();
    }
  });

  test('the scrollbar\'s room changing while the page is open, both ways, never makes the layout flip', async ({ browser, browserName }) => {
    // The room goes from none (as overlay scrollbars) to 15 px and back in one page load, as a mouse plugged in or the
    // system's scrollbar setting changed would.
    test.skip(browserName !== 'chromium', 'WebKit does not restyle a scrollbar already shown when its style changes (it keeps taking no room), so the room cannot change in one page load there');
    const shown = await scrollbarPage(browser, browserName, 0);
    try {
      const { errors } = await open(shown.context, shown.page, { seed: sixInTwo });
      await shown.sizeArea(1436, 606);
      expect(await shown.measured()).toBe(0);
      await shown.settlesOn(wholeWidth);
      await shown.setRoom(15);
      expect(await shown.measured()).toBe(15);
      await shown.settlesOn(lessScrollbar);
      await shown.setRoom(0);
      expect(await shown.measured()).toBe(0);
      await shown.settlesOn(wholeWidth);
      expect(errors).toEqual([]);
    } finally {
      await shown.close();
    }
  });

  test('a mouse drag moves the others aside live; Esc during it puts everything back; a release keeps it', async ({ context, page }) => {
    // Whole pictures: in Fill these tiles crop theirs, so a drag on one frames it, and only its grip moves it.
    const { errors } = await open(context, page, { seed: '{"v":2,"pictures":"whole"}' });
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await settled(page);
    const before = await order(page);
    expect(before).toEqual(ids);
    const boxesBefore = await drawn(page);

    // Anywhere on an unframed tile, with a mouse: camera 1 over camera 3's place.
    await mouseDrag(page, await centre(page, tile(ids[0])), await centre(page, tile(ids[2])), false);
    await expect(page.locator(`${tile(ids[0])}.dragging`)).toHaveCount(1);
    await expect.poll(() => order(page)).toEqual([ids[1], ids[2], ids[0], ...ids.slice(3)]);
    // The others moved aside while it is still held: camera 2 is where camera 1 was.
    const live = await drawn(page);
    const second = live.find((t) => t.id === ids[1])!;
    expect(Math.abs(second.x - boxesBefore[0].x)).toBeLessThan(1);
    await page.keyboard.press('Escape');
    await expect(page.locator('a.tile.dragging')).toHaveCount(0);
    await expect.poll(() => order(page)).toEqual(before);
    await page.mouse.up();
    await expect(bar(page)).toBeVisible();

    // By the grip, and released: kept.
    await mouseDrag(page, await centre(page, grip(ids[5])), await centre(page, tile(ids[0])));
    await expect.poll(() => order(page)).toEqual([ids[5], ...ids.slice(0, 5)]);
    // A tile is never opened by the drag's click.
    expect(new URL(page.url()).pathname).toBe('/');
    await page.locator('[data-arrange-done]').click();
    expect(JSON.parse((await stored(page))!).order).toEqual([ids[5], ...ids.slice(0, 5)]);
    expect(errors).toEqual([]);
  });

  test('dragging a framed picture with the mouse moves the part shown, and Esc puts it back', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: { [ids[0]]: [1, 2] }, frames: {} });
    const { errors } = await open(context, page, { seed });
    await page.keyboard.press('a');
    // The bar takes some of the height, and in Fill the tiles go by it.
    await settled(page);
    const start = await picturePlace(page, ids[0]);
    const box = (await page.locator(tile(ids[0])).boundingBox())!;
    // The 1×2's picture is wider than the tile: centred, it starts left of the tile's edge.
    expect(start.left).toBeLessThan(-1);
    expect(Math.abs(start.left - (box.width - start.width) / 2)).toBeLessThan(1);

    const from = await centre(page, tile(ids[0]));
    await mouseDrag(page, from, { x: from.x + 40, y: from.y }, false);
    await expect.poll(async () => (await picturePlace(page, ids[0])).left).toBeCloseTo(start.left + 40, 0);
    // Framing does not move it.
    expect(await order(page)).toEqual(ids);
    await page.keyboard.press('Escape');
    await expect.poll(async () => (await picturePlace(page, ids[0])).left).toBeCloseTo(start.left, 1);
    await page.mouse.up();

    await mouseDrag(page, from, { x: from.x - 60, y: from.y + 30 });
    const moved = await picturePlace(page, ids[0]);
    expect(moved.left).toBeCloseTo(start.left - 60, 0);
    expect(moved.top).toBeCloseTo(start.top, 1);
    await page.keyboard.press('Enter');
    await expect(bar(page)).toHaveCount(0);
    const frame = JSON.parse((await stored(page))!).frames[ids[0]];
    const spare = start.width - box.width;
    expect(frame[0]).toBeCloseTo(0.5 + 60 / spare, 2);
    expect(frame[1]).toBe(0.5);
    expect(errors).toEqual([]);
  });

  test('keys: arrows move focus, ] and Alt+arrows move the camera, S opens its size, Enter is Done', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    await page.keyboard.press('ArrowRight');
    await expect(page.locator(tile(ids[0]))).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(page.locator(tile(ids[1]))).toBeFocused();
    // Moving a camera in Fit all switches to columns and says so.
    await page.keyboard.press(']');
    await expect(page.locator('[data-arrange-notice]')).toHaveText(/^Switched to \d columns so the order can be kept$/);
    await expect.poll(() => order(page)).toEqual([ids[0], ids[2], ids[1], ...ids.slice(3)]);
    await expect(page.locator(tile(ids[1]))).toBeFocused();
    await page.keyboard.press('Alt+ArrowLeft');
    await page.keyboard.press('Alt+ArrowLeft');
    await expect.poll(() => order(page)).toEqual([ids[1], ids[0], ...ids.slice(2)]);
    await page.keyboard.press('[');
    await expect.poll(() => order(page)).toEqual([ids[1], ids[0], ...ids.slice(2)]);
    await page.keyboard.press('ArrowDown');
    const focused = await page.evaluate(() => (document.activeElement as HTMLElement).dataset.camera);
    expect(focused).not.toBe(ids[1]);

    await page.keyboard.press('s');
    const picker = page.locator('[data-span-picker]');
    await expect(picker).toContainText(fixture.cameras.find((camera) => camera.id === focused)!.name);
    // The arrows move between its cells, and Enter or Space sets one.
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await expect(picker).toHaveCount(0);
    await expect(page.locator(tile(focused!))).toHaveAttribute('data-span', '2×2');
    await expect(page.locator(sizeButton(focused!))).toBeFocused();
    // Enter on a button presses it; on a tile it is Done.
    await page.locator(tile(ids[3])).focus();
    // Number keys open nothing while arranging.
    await page.keyboard.press('1');
    expect(new URL(page.url()).pathname).toBe('/');
    await page.keyboard.press('Enter');
    await expect(bar(page)).toHaveCount(0);
    const saved = JSON.parse((await stored(page))!);
    expect(saved.order.slice(0, 2)).toEqual([ids[1], ids[0]]);
    expect(saved.spans[focused!]).toEqual([2, 2]);
    expect(new URL(page.url()).pathname).toBe('/');
    expect(errors).toEqual([]);
  });

  test('Reset is Fit all in the catalog order, and Done then removes the layout', async ({ context, page }) => {
    const reversed = [...ids].reverse();
    const seed = JSON.stringify({ v: 1, cols: 3, order: reversed, spans: { [reversed[0]]: [2, 2] }, frames: {} });
    const { errors } = await open(context, page, { seed });
    expect(await order(page)).not.toEqual(ids);
    await page.locator('[data-arrange-toggle]').click();
    await page.locator('[data-arrange-reset]').click();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
    await expect.poll(() => order(page)).toEqual(ids);
    await expect(bar(page).locator('[data-columns="0"]')).toHaveAttribute('aria-pressed', 'true');
    // Nothing stored until Done.
    expect(await stored(page)).toBe(seed);
    await page.locator('[data-arrange-done]').click();
    expect(await stored(page)).toBeNull();
    await expect(page.locator('[data-arrange-notice]')).toHaveText('Back to Fit all');
    await page.reload();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
    expect(await order(page)).toEqual(ids);
    expect(errors).toEqual([]);
  });

  test('Cancel puts back exactly what was there, and stores nothing', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: { [ids[1]]: [1, 2] }, frames: { [ids[1]]: [0.3, 0.5] } });
    const { errors } = await open(context, page, { seed });
    const before = await drawn(page);
    const canvas = await picturePlace(page, ids[1]);
    await page.locator('[data-arrange-toggle]').click();
    await bar(page).locator('[data-columns="4"]').click();
    await page.locator(tile(ids[0])).click({ button: 'right' });
    await page.locator('[data-span-picker] [data-cs="2"][data-rs="1"]').click();
    await mouseDrag(page, await centre(page, grip(ids[4])), await centre(page, tile(ids[0])));
    const framedAt = await centre(page, tile(ids[1]));
    await mouseDrag(page, framedAt, { x: framedAt.x + 50, y: framedAt.y });
    expect(await drawn(page)).not.toEqual(before);
    await page.locator('[data-arrange-cancel]').click();
    await expect(bar(page)).toHaveCount(0);
    await expect.poll(() => drawn(page)).toEqual(before);
    expect(await picturePlace(page, ids[1])).toEqual(canvas);
    expect(await stored(page)).toBe(seed);
    expect(errors).toEqual([]);
  });

  test('Done saves only what changed, keeping what another tab saved meanwhile', async ({ context, page }) => {
    const { errors } = await open(context, page);
    // A second tab of the same browser on the grid.
    const other = await context.newPage();
    await other.routeWebSocket(/\/v0\/media/, () => {});
    await other.setViewportSize({ width: 1440, height: 900 });
    await other.emulateMedia({ reducedMotion: 'reduce' });
    await other.goto(fixture.origin + '/');
    await expect(other.locator('a.tile')).toHaveCount(6);
    const record = async () => JSON.parse((await stored(page)) ?? '{}') as { cols?: number; pictures?: string };

    // This tab arranges on Fit all; the other saves two columns; this one changes only Pictures.
    await page.keyboard.press('a');
    await other.keyboard.press('a');
    await bar(other).locator('[data-columns="2"]').click();
    await other.locator('[data-arrange-done]').click();
    await expect.poll(async () => (await record()).cols).toBe(2);
    await bar(page).locator('[data-pictures="whole"]').click();
    await page.locator('[data-arrange-done]').click();
    expect(await record()).toMatchObject({ cols: 2, pictures: 'whole' });
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '2');

    // Its mirror: this tab arranges; the other changes only Pictures; this one changes only the layout.
    await page.keyboard.press('a');
    await other.keyboard.press('a');
    await bar(other).locator('[data-pictures="fill"]').click();
    await other.locator('[data-arrange-done]').click();
    await expect.poll(async () => (await record()).pictures).toBe('fill');
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator('[data-arrange-done]').click();
    expect(await record()).toMatchObject({ cols: 3, pictures: 'fill' });
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '3');
    await other.close();
    expect(errors).toEqual([]);
  });

  test('after a refused save, a Pictures-only Done keeps the layout another tab stored since', async ({ context, page }) => {
    // The spec's own user, in a fresh browser context: the fixture limits how many sessions a spec may start.
    const { errors } = await open(context, page);
    const other = await context.newPage();
    await other.routeWebSocket(/\/v0\/media/, () => {});
    await other.setViewportSize({ width: 1440, height: 900 });
    await other.emulateMedia({ reducedMotion: 'reduce' });
    await other.goto(fixture.origin + '/');
    await expect(other.locator('a.tile')).toHaveCount(6);
    const record = async () => JSON.parse((await stored(page)) ?? '{}') as { cols?: number; pictures?: string };
    // This tab's three columns are refused once.
    await page.evaluate(() => {
      const kept = Storage.prototype.setItem;
      Object.defineProperty(Storage.prototype, 'setItem', {
        configurable: true,
        value(this: Storage, key: string, value: string) {
          Object.defineProperty(Storage.prototype, 'setItem', { configurable: true, value: kept });
          throw new DOMException('Full', 'QuotaExceededError');
        },
      });
    });
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator('[data-arrange-done]').click();
    await expect(page.locator('[data-arrange-notice]')).toContainText('would not keep the layout');
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '3');
    expect(await stored(page)).toBeNull();
    // The other tab saves five columns.
    await other.keyboard.press('a');
    await bar(other).locator('[data-columns="5"]').click();
    await other.locator('[data-arrange-done]').click();
    await expect.poll(async () => (await record()).cols).toBe(5);
    // This tab changes only Pictures: the five columns stay, with Whole, and this tab shows them.
    await page.keyboard.press('a');
    await bar(page).locator('[data-pictures="whole"]').click();
    await page.locator('[data-arrange-done]').click();
    expect(await record()).toMatchObject({ cols: 5, pictures: 'whole' });
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '5');
    await other.close();
    expect(errors).toEqual([]);
  });

  test('Done keeps the layout across a reload', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await mouseDrag(page, await centre(page, grip(ids[0])), await centre(page, tile(ids[5])));
    await expect.poll(() => order(page)).toEqual([...ids.slice(1), ids[0]]);
    await page.locator(sizeButton(ids[3])).click();
    await page.locator('[data-span-picker] [data-cs="2"][data-rs="2"]').click();
    await page.locator(sizeButton(ids[4])).click();
    await page.locator('[data-span-picker] [data-cs="1"][data-rs="2"]').click();
    await page.locator('[data-arrange-done]').click();
    await expect(page.locator('[data-arrange-notice]')).toHaveText('Layout kept for this device');
    // Without the bar the grid area is taller: the layout is read once it is drawn for that area after Done.
    const arranged = await settled(page);
    const saved = JSON.parse((await stored(page))!);
    expect(saved).toEqual({ v: 2, pictures: 'fill', cols: 3, order: [...ids.slice(1), ids[0]], spans: { [ids[3]]: [2, 2], [ids[4]]: [1, 2] }, frames: {} });
    await page.reload();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'layout');
    await expect.poll(() => drawn(page)).toEqual(arranged);
    expect(errors).toEqual([]);
  });

  test('Enter on a link goes where the link goes and stores nothing; Done is Enter on the grid only', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator('header.topbar a[aria-label="Settings"]').focus();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/settings$/);
    expect(await stored(page)).toBeNull();
    // Enter on a bar button presses that button.
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(6);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="2"]').focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '2');
    await expect(bar(page)).toBeVisible();
    await page.locator('[data-arrange-cancel]').focus();
    await page.keyboard.press('Enter');
    await expect(bar(page)).toHaveCount(0);
    expect(await stored(page)).toBeNull();
    expect(errors).toEqual([]);
  });

  test('Esc puts a drag back, then closes the picker, then cancels; a held Esc does one thing', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: {}, frames: {} });
    const { errors } = await open(context, page, { seed });
    const before = await drawn(page);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="2"]').click();
    // In Fill the 1×1s of two columns are cropped, so framed: a tile is moved by its grip.
    await mouseDrag(page, await centre(page, grip(ids[0])), await centre(page, tile(ids[3])), false);
    await expect.poll(() => order(page)).not.toEqual(ids);
    await page.keyboard.down('Escape');
    await expect.poll(() => order(page)).toEqual(ids);
    // The same key held: repeats do nothing more.
    await page.keyboard.down('Escape');
    await page.keyboard.down('Escape');
    await page.keyboard.up('Escape');
    await page.mouse.up();
    await expect(bar(page)).toBeVisible();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '2');
    await page.locator(sizeButton(ids[1])).click();
    await expect(page.locator('[data-span-picker]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-span-picker]')).toHaveCount(0);
    await expect(bar(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(bar(page)).toHaveCount(0);
    expect(await stored(page)).toBe(seed);
    expect(await settled(page)).toEqual(before);
    expect(errors).toEqual([]);
  });

  test('while arranging the top bar button is lit and is Done', async ({ context, page }) => {
    const { errors } = await open(context, page);
    const button = page.locator('[data-arrange-toggle]');
    await expect(button).toHaveAccessibleName('Arrange');
    await button.click();
    await expect(button).toHaveAccessibleName('Done arranging');
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    await bar(page).locator('[data-columns="3"]').click();
    await button.click();
    await expect(bar(page)).toHaveCount(0);
    await expect(button).toHaveAccessibleName('Arrange');
    expect(JSON.parse((await stored(page))!).cols).toBe(3);
    expect(errors).toEqual([]);
  });

  test('Cancel puts the grid back where it was scrolled', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 1, order: ids, spans: {}, frames: {} });
    const { errors } = await open(context, page, { seed, size: [390, 500] });
    const area = page.locator('[data-grid-area]');
    const scrolled = await area.evaluate((element) => { element.scrollTop = 400; return element.scrollTop; });
    expect(scrolled).toBeGreaterThan(100);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="2"]').click();
    await page.locator('[data-arrange-cancel]').click();
    await expect(bar(page)).toHaveCount(0);
    await expect.poll(() => area.evaluate((element) => element.scrollTop)).toBe(Math.min(scrolled, await area.evaluate((element) => element.scrollHeight - element.clientHeight)));
    expect(await stored(page)).toBe(seed);
    expect(errors).toEqual([]);
  });

  test('a grip pressed and let go in Fit all, or a layout only behind the catalog, stores nothing', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    const at = await centre(page, grip(ids[2]));
    await page.mouse.move(at.x, at.y);
    await page.mouse.down();
    await page.mouse.move(at.x + 2, at.y + 1);
    await page.mouse.up();
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
    await expect(page.locator('[data-arrange-notice]')).toHaveCount(0);
    await page.locator('[data-arrange-done]').click();
    expect(await stored(page)).toBeNull();
    expect(errors).toEqual([]);
  });

  test('a layout saved before a camera was added is not written by Done alone', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids.slice(0, 5), spans: { [ids[0]]: [2, 2] }, frames: {} });
    const { errors } = await open(context, page, { seed });
    await page.keyboard.press('a');
    await page.locator('[data-arrange-done]').click();
    await expect(bar(page)).toHaveCount(0);
    expect(await stored(page)).toBe(seed);
    expect(errors).toEqual([]);
  });

  test('a camera leaving the grid closes its picker, focus goes to the bar, and the keys work on; it comes back not chosen', async ({ context, page }) => {
    // One person for both cases: the fixture limits how many sessions a spec may start.
    const someone = await person(6);
    const { errors } = await open(context, page, { cookie: someone.cookie, user: someone.id });
    await page.keyboard.press('a');
    await page.locator(tile(ids[5])).click();
    await expect(page.locator(tile(ids[5]))).toHaveAttribute('data-chosen', '');
    await page.locator(sizeButton(ids[5])).click();
    await expect(page.locator('[data-span-picker]')).toBeVisible();
    await someone.share(5);
    await expect(page.locator('a.tile')).toHaveCount(5);
    await expect(page.locator('[data-span-picker]')).toHaveCount(0);
    await expect(bar(page).locator('button').first()).toBeFocused();
    // The chosen tile went with its camera, and comes back not chosen.
    await someone.share(6);
    await expect(page.locator('a.tile')).toHaveCount(6);
    await expect(page.locator('[data-chosen]')).toHaveCount(0);
    await expect(bar(page).locator('button').first()).toBeFocused();
    await bar(page).locator('[data-columns="3"]').click();
    await page.locator(tile(ids[1])).focus();
    await page.keyboard.press('Enter');
    await expect(bar(page)).toHaveCount(0);
    expect(JSON.parse((await stored(page, someone.id))!).cols).toBe(3);
    expect(errors).toEqual([]);
  });

  test('losing the pointer in the middle of a drag puts it back', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="3"]').click();
    await settled(page);
    await mouseDrag(page, await centre(page, grip(ids[0])), await centre(page, tile(ids[2])), false);
    await expect.poll(() => order(page)).not.toEqual(ids);
    await page.locator('[data-grid-area]').evaluate((element) => {
      for (const id of [1, 2, 3]) if (element.hasPointerCapture(id)) element.releasePointerCapture(id);
    });
    // WebKit delivers the loss with the pointer's next event, as the pointer events spec allows; Chrome at once.
    await page.mouse.move((await centre(page, tile(ids[2]))).x + 2, (await centre(page, tile(ids[2]))).y);
    await expect.poll(() => order(page)).toEqual(ids);
    await expect(page.locator('a.tile.dragging')).toHaveCount(0);
    await page.mouse.up();
    expect(errors).toEqual([]);
  });

  test('a drop that would not move any tile is not offered and stores nothing', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: { [ids[0]]: [2, 2], [ids[1]]: [1, 2] }, frames: {} });
    const { errors } = await open(context, page, { seed });
    await page.keyboard.press('a');
    // Read where the grip is once the tiles have moved under the opened bar.
    await settled(page);
    // The first 1×1 onto the 2×2: spans are placed first, so it would go back where it is. In Fill the 1×1 is framed, so
    // it is moved by its grip.
    const from = await centre(page, grip(ids[2]));
    const big = (await page.locator(tile(ids[0])).boundingBox())!;
    await mouseDrag(page, from, { x: big.x + big.width / 2, y: big.y + big.height / 2 }, false);
    await expect(page.locator(`${tile(ids[2])}.dragging`)).toHaveCount(1);
    await expect(page.locator('a.tile.target')).toHaveCount(0);
    expect(await order(page)).toEqual(ids);
    await page.mouse.up();
    await page.locator('[data-arrange-done]').click();
    expect(await stored(page)).toBe(seed);
    expect(errors).toEqual([]);
  });

  test('a layout the browser refused to store stays for the page load, through a session refresh', async ({ context, page }) => {
    const someone = await person(6);
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: {}, frames: {} });
    const { errors } = await open(context, page, { seed, cookie: someone.cookie, user: someone.id });
    await page.evaluate(() => {
      Object.defineProperty(Storage.prototype, 'setItem', { configurable: true, value: () => { throw new DOMException('Full', 'QuotaExceededError'); } });
    });
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="4"]').click();
    await page.locator('[data-arrange-done]').click();
    await expect(page.locator('[data-arrange-notice]')).toContainText('would not keep the layout');
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '4');
    // A grant taken away refreshes the session; the layout stays the one in memory.
    await someone.share(5);
    await expect(page.locator('a.tile')).toHaveCount(5);
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-cols', '4');
    expect(await stored(page, someone.id)).toBe(seed);
    expect(errors).toEqual([]);
  });

  test('on a phone the result line shows when it is a warning', async ({ context, page }) => {
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: {}, frames: {} });
    const { errors } = await open(context, page, { seed, size: [390, 844] });
    await page.keyboard.press('a');
    const result = page.locator('[data-arrange-result]');
    await expect(result).toBeVisible();
    await expect(result).toHaveText('This window fits 2 of 3 columns, so larger tiles are reduced · 3 rows · fits the window');
    await bar(page).locator('[data-columns="2"]').click();
    await expect(result).toHaveText('3 rows · fits the window');
    await expect(result).toBeHidden();
    await expect(bar(page).getByText('This device only')).toBeHidden();
    expect(errors).toEqual([]);
  });

  test('while arranging a tile never opens: a click, Space, Enter and the number keys', async ({ context, page }) => {
    const { errors } = await open(context, page);
    await page.keyboard.press('a');
    await page.locator(tile(ids[0])).click();
    await page.locator(tile(ids[1])).click({ position: { x: 20, y: 60 } });
    await page.locator(tile(ids[2])).focus();
    await page.keyboard.press(' ');
    for (const digit of ['1', '2', '0']) await page.keyboard.press(digit);
    expect(new URL(page.url()).pathname).toBe('/');
    await expect(bar(page)).toBeVisible();
    // The tiles are no links while arranging, and are links again after.
    await expect(page.locator('a.tile[href]')).toHaveCount(0);
    await page.locator('[data-arrange-cancel]').click();
    await expect(page.locator('a.tile[href]')).toHaveCount(6);
    await page.locator(tile(ids[0])).click();
    await expect(page).toHaveURL(new RegExp(`/camera/${ids[0]}$`));
    expect(errors).toEqual([]);
  });

  test('a camera with no tile keeps its saved place, size and frame through Arrange and Done', async ({ context, page }) => {
    // The sixth camera is not shared with this person: it is in their layout but has no tile, as a hidden camera.
    const seed = JSON.stringify({ v: 1, cols: 3, order: [ids[0], ids[1], ids[5], ids[2], ids[3], ids[4]], spans: { [ids[5]]: [1, 2] }, frames: { [ids[5]]: [0.2, 0.5] } });
    const { errors } = await open(context, page, { seed, cookie: partial, user: partialId });
    expect(await order(page)).toEqual(ids.slice(0, 5));
    await page.keyboard.press('a');
    await mouseDrag(page, await centre(page, grip(ids[4])), await centre(page, tile(ids[0])));
    await expect.poll(() => order(page)).toEqual([ids[4], ...ids.slice(0, 4)]);
    await page.locator('[data-arrange-done]').click();
    const saved = JSON.parse((await stored(page, partialId))!);
    expect(saved.order).toEqual([ids[4], ids[0], ids[5], ids[1], ids[2], ids[3]]);
    expect(saved.spans[ids[5]]).toEqual([1, 2]);
    expect(saved.frames[ids[5]]).toEqual([0.2, 0.5]);
    expect(errors).toEqual([]);
  });

  test('the live pictures keep running while arranging, on the same canvases', async ({ context, page }) => {
    test.setTimeout(120_000);
    // Tall enough that two columns in Fill do not scroll: a tile scrolled out of view pauses its picture.
    const { errors } = await open(context, page, { pictures: true, size: [1440, 1440] });
    const readout = () => page.evaluate(() => (window as TestWindow).swGridPictures?.().cameras ?? {});
    await expect.poll(async () => Object.values(await readout()).filter((camera) => camera.pictured).length, { timeout: 45_000 }).toBe(6);
    const views = Object.fromEntries(Object.entries(await readout()).map(([id, camera]) => [id, camera.view]));
    await page.evaluate(() => { (window as Window & { __canvases?: Element[] }).__canvases = [...document.querySelectorAll('a.tile canvas')]; });
    await page.keyboard.press('a');
    await bar(page).locator('[data-columns="2"]').click();
    await page.locator(sizeButton(ids[0])).click();
    await page.locator('[data-span-picker] [data-cs="2"][data-rs="1"]').click();
    await mouseDrag(page, await centre(page, grip(ids[3])), await centre(page, tile(ids[1])));
    const framedAt = await centre(page, tile(ids[0]));
    await mouseDrag(page, framedAt, { x: framedAt.x, y: framedAt.y + 30 });
    const after = await readout();
    for (const id of ids) {
      expect(after[id], id).toMatchObject({ view: views[id], started: true, paused: false, pictured: true });
    }
    expect(await page.evaluate(() => {
      const kept = (window as Window & { __canvases?: Element[] }).__canvases!;
      const now = [...document.querySelectorAll('a.tile canvas')];
      return now.length === kept.length && kept.every((canvas) => canvas.isConnected && now.includes(canvas));
    })).toBe(true);
    await page.locator('[data-arrange-cancel]').click();
    expect(errors).toEqual([]);
  });

  test.describe('with a finger', () => {
    test.use({ hasTouch: true });

    test('a tap opens the camera and never enters Arrange', async ({ context, page }) => {
      const { errors } = await open(context, page, { size: [390, 844] });
      const at = await centre(page, tile(ids[1]));
      await page.touchscreen.tap(at.x, at.y);
      // On a phone held upright a camera opens with its timeline up.
      await expect(page).toHaveURL(new RegExp(`/camera/${ids[1]}\\?panel=1$`));
      expect(await stored(page)).toBeNull();
      expect(errors).toEqual([]);
    });

    test('a 600 ms press enters Arrange and opens nothing; a shorter press or a scroll never does', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const { errors } = await open(context, page, { size: [390, 844] });
      const touch = await finger(page);
      const at = await centre(page, tile(ids[0]));
      // A scroll: the finger moves before 600 ms.
      await touch.down(at);
      await touch.move(at, { x: at.x, y: at.y - 120 }, 6);
      await page.waitForTimeout(800);
      await touch.up();
      await expect(bar(page)).toHaveCount(0);
      // Held: Arrange, with that tile focused, and the lift opens nothing.
      const held = await centre(page, tile(ids[0]));
      await touch.down(held);
      await page.waitForTimeout(750);
      await expect(bar(page)).toBeVisible();
      await touch.up();
      await page.waitForTimeout(300);
      // The lift clicks nothing, the Arrange bar that opened under the finger included (in Fill the phone's tiles are
      // shorter, so the finger rests where the bar's columns are).
      await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
      await expect(bar(page).locator('[data-columns="0"]')).toHaveAttribute('aria-pressed', 'true');
      expect(new URL(page.url()).pathname).toBe('/');
      await expect(page.locator(tile(ids[0]))).toBeFocused();
      // With a finger the grip and size buttons are 44 px.
      const coarse = await page.evaluate(() => matchMedia('(pointer: coarse)').matches);
      const gripBox = (await page.locator(grip(ids[0])).boundingBox())!;
      expect(Math.round(gripBox.height)).toBe(coarse ? 44 : 32);
      expect(errors).toEqual([]);
    });

    test('the long press swallows only its own lift; the keys, a mouse and a later tap go through', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const { errors } = await open(context, page, { size: [390, 844] });
      const touch = await finger(page);
      const hold = async () => {
        const at = await centre(page, tile(ids[0]));
        await touch.down(at);
        await page.waitForTimeout(750);
        await expect(bar(page)).toBeVisible();
        return at;
      };
      // Enter on Whole while the finger is still down sets Whole; the lift then clicks nothing.
      await hold();
      await bar(page).locator('[data-pictures="whole"]').focus();
      await page.keyboard.press('Enter');
      await expect(bar(page).locator('[data-pictures="whole"]')).toHaveAttribute('aria-pressed', 'true');
      await touch.up();
      await page.waitForTimeout(300);
      await expect(bar(page)).toBeVisible();
      await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
      expect(new URL(page.url()).pathname).toBe('/');
      await page.keyboard.press('Escape');
      await expect(bar(page)).toHaveCount(0);

      // A mouse click on Cancel while the finger is still down cancels; the lift still opens nothing.
      await hold();
      const cancel = await centre(page, '[data-arrange-cancel]');
      await page.mouse.click(cancel.x, cancel.y);
      await expect(bar(page)).toHaveCount(0);
      await touch.up();
      await page.waitForTimeout(300);
      expect(new URL(page.url()).pathname).toBe('/');

      // A lift that makes no click (the finger moved away first), then a quick tap: the tap works.
      const at = await hold();
      await touch.move(at, { x: at.x, y: at.y + 80 }, 6);
      await touch.up();
      const two = await centre(page, '[data-arrange-bar] [data-columns="2"]');
      await page.touchscreen.tap(two.x, two.y);
      await expect(bar(page).locator('[data-columns="2"]')).toHaveAttribute('aria-pressed', 'true');
      expect(errors).toEqual([]);
    });

    test('the guard swallows only its own pointer\'s click, and a hidden page leaves nothing armed', async ({ context, page }) => {
      // Synthetic pointer events, in both browsers: a touch press held on a tile (pointer 41) enters Arrange and arms
      // the guard; its lift and the clicks after it are dispatched as the review replayed them.
      const { errors } = await open(context, page, { size: [390, 844] });
      const press = (id: string, pointerId: number) => page.evaluate(([selector, pointerId]) => {
        const target = document.querySelector<HTMLElement>(selector)!;
        const r = target.getBoundingClientRect();
        target.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, composed: true, pointerId: pointerId as number, pointerType: 'touch', isPrimary: true, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 }));
      }, [tile(id), pointerId] as const);
      /** A lift of `pointerId` over the control, then a click from `clickId` there. */
      const liftAndClick = (selector: string, pointerId: number, clickId: number) => page.evaluate(([selector, pointerId, clickId]) => {
        const target = document.querySelector<HTMLElement>(selector as string)!;
        const r = target.getBoundingClientRect();
        const at = { clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 };
        target.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, composed: true, pointerId: pointerId as number, pointerType: 'touch', isPrimary: true, ...at }));
        target.dispatchEvent(new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, pointerId: clickId as number, pointerType: 'touch', isPrimary: true, detail: 1, ...at }));
      }, [selector, pointerId, clickId] as const);
      const pressed = (choice: string) => bar(page).locator(`[data-pictures="${choice}"]`);
      const hide = (how: 'visibility' | 'pagehide') => page.evaluate((how) => {
        if (how === 'pagehide') { dispatchEvent(new PageTransitionEvent('pagehide')); return; }
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
        document.dispatchEvent(new Event('visibilitychange'));
        delete (document as unknown as Record<string, unknown>).visibilityState;
        delete (document as unknown as Record<string, unknown>).hidden;
        document.dispatchEvent(new Event('visibilitychange'));
      }, how);

      // A click from another pointer at the lift's place goes through; the lift's own pointer's click is swallowed.
      await press(ids[0], 41);
      await expect(bar(page)).toBeVisible({ timeout: 2_000 });
      await liftAndClick('[data-arrange-bar] [data-pictures="whole"]', 41, 42);
      await expect(pressed('whole')).toHaveAttribute('aria-pressed', 'true');
      // A click of pointer 41 where it lifted (dispatched on Fill, at Whole's place) is the lift's own: swallowed.
      await page.evaluate(() => {
        const lift = document.querySelector<HTMLElement>('[data-arrange-bar] [data-pictures="whole"]')!.getBoundingClientRect();
        const target = document.querySelector<HTMLElement>('[data-arrange-bar] [data-pictures="fill"]')!;
        target.dispatchEvent(new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, pointerId: 41, pointerType: 'touch', isPrimary: true, detail: 1, clientX: lift.x + lift.width / 2, clientY: lift.y + lift.height / 2 }));
      });
      await expect(pressed('whole')).toHaveAttribute('aria-pressed', 'true');
      await page.keyboard.press('Escape');
      await expect(bar(page)).toHaveCount(0);

      for (const how of ['visibility', 'pagehide'] as const) {
        // Hidden while the press is held: the long press never fires.
        await press(ids[0], 51);
        await hide(how);
        await page.waitForTimeout(900);
        await expect(bar(page)).toHaveCount(0);
        await page.evaluate(() => { dispatchEvent(new PointerEvent('pointerup', { pointerId: 51, pointerType: 'touch', bubbles: true })); });
        // Hidden after the long press: the guard is gone, so the lift's own click goes through.
        await press(ids[0], 52);
        await expect(bar(page)).toBeVisible({ timeout: 2_000 });
        await hide(how);
        await liftAndClick('[data-arrange-bar] [data-pictures="whole"]', 52, 52);
        await expect(pressed('whole')).toHaveAttribute('aria-pressed', 'true');
        await page.keyboard.press('Escape');
        await expect(bar(page)).toHaveCount(0);
      }
      expect(new URL(page.url()).pathname).toBe('/');
      expect(errors).toEqual([]);
    });

    test('a second finger cancels a framing or grip drag under way, and Done keeps nothing of it', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const cdp = await page.context().newCDPSession(page);
      type Point = { id: number; x: number; y: number };
      const send = (type: string, points: Point[]) => cdp.send('Input.dispatchTouchEvent', {
        type, touchPoints: points.map(({ id, x, y }) => ({ id, x, y, radiusX: 1, radiusY: 1, force: 1 })),
      } as never);
      /** Finger 1 from `from` to `to`, then finger 2 down at `second`; both lifted. */
      const dragThenSecond = async (from: { x: number; y: number }, to: { x: number; y: number }, second: { x: number; y: number }, during: () => Promise<void>) => {
        await send('touchStart', [{ id: 1, ...from }]);
        for (let i = 1; i <= 10; i++) await send('touchMove', [{ id: 1, x: from.x + ((to.x - from.x) * i) / 10, y: from.y + ((to.y - from.y) * i) / 10 }]);
        await during();
        await send('touchStart', [{ id: 1, ...to }, { id: 2, ...second }]);
        await send('touchMove', [{ id: 1, x: to.x + 10, y: to.y + 10 }, { id: 2, ...second }]);
        await send('touchEnd', [{ id: 2, ...second }]);
        await send('touchEnd', []);
      };

      // Framing: the chosen tile of a phone's one column in Fill.
      const seed = JSON.stringify({ v: 2, cols: 1, order: ids, spans: {}, frames: {}, pictures: 'fill' });
      const { errors } = await open(context, page, { seed, size: [390, 844] });
      await page.keyboard.press('a');
      await settled(page);
      const chosen = ids[1];
      const tap = await centre(page, tile(chosen));
      await page.touchscreen.tap(tap.x, tap.y);
      await expect(page.locator(tile(chosen))).toHaveAttribute('data-chosen', '');
      const start = await picturePlace(page, chosen);
      const from = await centre(page, tile(chosen));
      await dragThenSecond(from, { x: from.x, y: from.y + 25 }, { x: from.x + 60, y: from.y }, async () => {
        await expect.poll(async () => Math.round((await picturePlace(page, chosen)).top - start.top)).toBe(25);
      });
      expect(await picturePlace(page, chosen)).toEqual(start);
      await page.locator('[data-arrange-done]').tap();
      expect(await stored(page)).toBe(seed);

      // The grip: three columns at 1024 × 768.
      await page.setViewportSize({ width: 1024, height: 768 });
      await page.keyboard.press('a');
      await bar(page).locator('[data-columns="3"]').tap();
      await settled(page);
      const before = await order(page);
      const grab = await centre(page, grip(before[0]));
      const onto = await centre(page, tile(before[2]));
      await dragThenSecond(grab, onto, { x: 40, y: 600 }, async () => {
        await expect.poll(() => order(page)).toEqual([before[1], before[2], before[0], ...before.slice(3)]);
      });
      await expect(page.locator('a.tile.dragging')).toHaveCount(0);
      expect(await order(page)).toEqual(before);
      await page.locator('[data-arrange-done]').tap();
      expect(JSON.parse((await stored(page))!).order).toEqual(before);
      expect(errors).toEqual([]);
    });

    test('two fingers held on a tile never enter Arrange', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const { errors } = await open(context, page, { size: [390, 844] });
      const cdp = await page.context().newCDPSession(page);
      const at = await centre(page, tile(ids[0]));
      const points = [{ id: 1, x: at.x - 20, y: at.y }, { id: 2, x: at.x + 20, y: at.y }];
      const send = (type: string, touches: typeof points) => cdp.send('Input.dispatchTouchEvent', {
        type, touchPoints: touches.map(({ id, x, y }) => ({ id, x, y, radiusX: 1, radiusY: 1, force: 1 })),
      } as never);
      await send('touchStart', [points[0]]);
      await page.waitForTimeout(100);
      await send('touchStart', points);
      await page.waitForTimeout(800);
      await send('touchEnd', [points[0]]);
      await send('touchEnd', []);
      await page.waitForTimeout(200);
      await expect(bar(page)).toHaveCount(0);
      expect(errors).toEqual([]);
    });

    test('a finger scrolling the grid scrolls it and never enters Arrange', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const seed = JSON.stringify({ v: 1, cols: 1, order: ids, spans: {}, frames: {} });
      const { errors } = await open(context, page, { seed, size: [390, 500] });
      const area = page.locator('[data-grid-area]');
      expect(await area.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true);
      const touch = await finger(page);
      const at = await centre(page, tile(ids[0]));
      await touch.down(at);
      await touch.move(at, { x: at.x, y: at.y - 150 }, 10);
      await page.waitForTimeout(800);
      await touch.up();
      await expect.poll(() => area.evaluate((element) => element.scrollTop)).toBeGreaterThan(50);
      await expect(bar(page)).toHaveCount(0);
      expect(new URL(page.url()).pathname).toBe('/');
      expect(errors).toEqual([]);
    });

    test('in Arrange a swipe on a tile not chosen scrolls the grid; a tap chooses a tile, and a drag on it frames it and does not scroll', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      // Six cameras in one column in Fill on a phone: every tile is cropped, so every tile can be framed.
      const seed = JSON.stringify({ v: 2, cols: 1, order: ids, spans: {}, frames: {}, pictures: 'fill' });
      const { errors } = await open(context, page, { seed, size: [390, 844] });
      await page.keyboard.press('a');
      await expect(bar(page)).toBeVisible();
      await settled(page);
      const area = page.locator('[data-grid-area]');
      const scrollTop = () => area.evaluate((element) => element.scrollTop);
      expect(await area.evaluate((element) => element.scrollHeight > element.clientHeight + 200)).toBe(true);
      await expect(page.locator(tile(ids[1]))).toHaveClass(/\bframed\b/);
      // The hint is on no tile until one is chosen.
      const hintShown = (id: string) => page.locator(`${tile(id)} .frame-hint`).evaluate((element) => getComputedStyle(element).display !== 'none' && Number(getComputedStyle(element).opacity) > 0).catch(() => false);
      expect(await hintShown(ids[1])).toBe(false);
      const touch = await finger(page);
      // A swipe up from the middle of a tile not chosen scrolls the grid and frames nothing.
      const before = await picturePlace(page, ids[1]);
      const at = await centre(page, tile(ids[1]));
      await touch.down(at);
      await touch.move(at, { x: at.x, y: at.y - 150 }, 10);
      await touch.up();
      await expect.poll(scrollTop).toBeGreaterThan(50);
      expect(await picturePlace(page, ids[1])).toEqual(before);
      // A tap chooses the tile: its hint shows, and it opens nothing.
      const chosen = ids[2];
      await page.locator(tile(chosen)).scrollIntoViewIfNeeded();
      const tap = await centre(page, tile(chosen));
      await page.touchscreen.tap(tap.x, tap.y);
      await expect(page.locator(tile(chosen))).toHaveAttribute('data-chosen', '');
      expect(await hintShown(chosen)).toBe(true);
      expect(await hintShown(ids[3])).toBe(false);
      expect(new URL(page.url()).pathname).toBe('/');
      // A drag on the chosen tile frames it and does not scroll.
      const start = await picturePlace(page, chosen);
      expect(start.top).toBeLessThan(-10);
      const scrolled = await scrollTop();
      const from = await centre(page, tile(chosen));
      await touch.down(from);
      await touch.move(from, { x: from.x, y: from.y + 25 }, 10);
      await touch.up();
      const moved = await picturePlace(page, chosen);
      expect(moved.top).toBeCloseTo(start.top + 25, 0);
      expect(await scrollTop()).toBe(scrolled);
      expect(errors).toEqual([]);
    });

    test('the grip moves a tile with a finger, a finger elsewhere scrolls, and a framed picture follows a finger', async ({ context, page, browserName }) => {
      test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
      const { errors } = await open(context, page, { size: [1024, 768] });
      const touch = await finger(page);
      await page.keyboard.press('a');
      await bar(page).locator('[data-columns="3"]').click();
      // A finger on a tile (not its grip) does not move it.
      const body = await centre(page, tile(ids[0]));
      await touch.down(body);
      await touch.move(body, { x: body.x + 300, y: body.y });
      await touch.up();
      expect(await order(page)).toEqual(ids);
      // The grip does.
      const from = await centre(page, grip(ids[0]));
      const to = await centre(page, tile(ids[2]));
      await touch.down(from);
      await touch.move(from, to);
      await expect.poll(() => order(page)).toEqual([ids[1], ids[2], ids[0], ...ids.slice(3)]);
      await touch.up();
      await expect(page.locator('a.tile.dragging')).toHaveCount(0);

      // Framing with a finger: a 2×1's picture moves up and down.
      await page.locator(sizeButton(ids[1])).tap();
      await page.locator('[data-span-picker] [data-cs="2"][data-rs="1"]').tap();
      const start = await picturePlace(page, ids[1]);
      expect(start.top).toBeLessThan(-1);
      const at = await centre(page, tile(ids[1]));
      await touch.down(at);
      await touch.move(at, { x: at.x, y: at.y + 25 });
      await touch.up();
      const moved = await picturePlace(page, ids[1]);
      expect(moved.top).toBeCloseTo(start.top + 25, 0);
      expect(moved.left).toBeCloseTo(start.left, 1);
      await page.locator('[data-arrange-done]').tap();
      const saved = JSON.parse((await stored(page))!);
      expect(saved.order).toEqual([ids[1], ids[2], ids[0], ...ids.slice(3)]);
      expect(saved.frames[ids[1]][1]).toBeLessThan(0.5);
      expect(errors).toEqual([]);
    });
  });

  test.describe('screenshots', () => {
    // Never camera video: the media socket is answered in the test (no stream is requested), and every tile's picture is
    // replaced by a test picture drawn here (`testPictures`), placed where the tile's canvas is, so the crop shows.
    for (const [name, width, height, touch] of [['desktop', 1440, 900, false], ['phone', 390, 844, true]] as const) {
      test(`${name}: the grid and the size picker, with Whole picture and with Fill`, async ({ browser, browserName }) => {
        test.skip(browserName !== 'chromium', 'one set of screenshots');
        await mkdir(SHOTS, { recursive: true });
        for (const pictures of ['whole', 'fill'] as const) {
          const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: touch, viewport: { width, height }, deviceScaleFactor: touch ? 2 : 1 });
          const page = await context.newPage();
          // The desktop: six cameras, a 2×2 and a 1×2 in three columns. The phone: one column of six.
          const seed = touch
            ? JSON.stringify({ v: 2, pictures, cols: 1, order: ids, spans: {}, frames: {} })
            : JSON.stringify({ v: 2, pictures, cols: 3, order: ids, spans: { [ids[0]]: [2, 2], [ids[1]]: [1, 2] }, frames: { [ids[1]]: [0.35, 0.5] } });
          await open(context, page, { seed, size: [width, height] });
          await testPictures(page);
          await page.mouse.move(0, 0);
          await page.screenshot({ path: join(SHOTS, `${touch ? 'phone-one-column' : 'desktop-six-layout'}-${pictures}.png`) });
          await page.keyboard.press('a');
          await page.locator(sizeButton(ids[2])).click();
          await expect(page.locator('[data-span-picker]')).toBeVisible();
          await page.locator('[data-span-picker] [data-cs="2"][data-rs="2"]').hover();
          await testPictures(page);
          await page.mouse.move(0, 0);
          await page.locator('[data-span-picker] [data-cs="2"][data-rs="2"]').focus();
          await page.screenshot({ path: join(SHOTS, `picker-${name}-${pictures}.png`) });
          await context.close();
        }
      });
    }
  });
});

test.describe('screenshots: nine cameras in Fit all', () => {
  let fixture: RecorderFixture;
  let viewer: Cookie;
  let installation: string;
  const viewerId = randomUUID();

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(9);
    installation = (await fixture.api<Info>('GET', '/info')).value.id;
    const grants = fixture.cameras.map((camera) => ({ camera_id: camera.id, live: true, playback: true }));
    await fixture.user(viewerId, { role: 'viewer', name: 'Shots viewer', grants });
    viewer = await fixture.sessionCookie(viewerId);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  for (const [width, height] of [[1440, 900], [1920, 1080]] as const) {
    test(`${width} × ${height}, with Whole picture and with Fill`, async ({ browser, browserName }) => {
      test.skip(browserName !== 'chromium', 'one set of screenshots');
      await mkdir(SHOTS, { recursive: true });
      for (const pictures of ['whole', 'fill'] as const) {
        const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width, height } });
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([viewer]);
        const page = await context.newPage();
        await page.routeWebSocket(/\/v0\/media/, () => {});
        await context.addInitScript(([key, value]) => { if (value) localStorage.setItem(key, value); else localStorage.removeItem(key); },
          [`sw.grid.${installation}.${viewerId}`, pictures === 'whole' ? '{"v":2,"pictures":"whole"}' : ''] as const);
        await page.emulateMedia({ reducedMotion: 'reduce' });
        await page.goto(fixture.origin + '/');
        await expect(page.locator('a.tile')).toHaveCount(9);
        await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'fit-all');
        // The simulated cameras of a server just started are still connecting: the shots wait for all nine.
        await expect(page.locator('a.tile', { hasText: /connecting/i })).toHaveCount(0, { timeout: 60_000 });
        await testPictures(page);
        await page.mouse.move(0, 0);
        await page.screenshot({ path: join(SHOTS, `nine-fit-all-${width}-${pictures}.png`) });
        await context.close();
      }
    });
  }
});
