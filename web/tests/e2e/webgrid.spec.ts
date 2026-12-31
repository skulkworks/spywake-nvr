import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

const comparison = process.env.SW_WEBGRID_BEFORE_BUNDLE;
const baseline = comparison ? resolve(comparison) : undefined;
const cameras = 6;
const seconds = 1_000_000;
type Overview = {
  painted: boolean;
  range: { startUs: number; endUs: number };
  nowUs: number;
  playheadUs: number;
  widthPx: number;
  rowPx: number;
  axisPx: number;
};

const overview = (page: Page) => page.evaluate(() =>
  (window as Window & { swOverview?: () => Overview }).swOverview?.(),
);

test.describe('shared grid playback', () => {
  let fixture: RecorderFixture;
  let footageStarted = 0;

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(cameras, 'h264');
  });
  test.afterAll(async () => { await fixture?.close(); });

  for (const [width, height] of [[402, 874], [1032, 1376], [1512, 982], [1800, 1000]]) {
    test(`scrubs the grid at ${width}×${height}`, async ({ context, page, browserName }) => {
      const screenshots = browserName === 'chromium' && width <= 1512;
      test.skip(baseline !== undefined && !screenshots, 'Baseline evidence uses Chrome at the three requested sizes.');
      const shot = async (state: string) => {
        if (!screenshots) return;
        await mkdir('test-results', { recursive: true });
        await page.screenshot({
          path: `test-results/webgrid-${baseline ? 'before' : 'after'}-${width}-${state}.png`,
          animations: 'disabled', scale: 'css',
        });
      };
      await useLoopbackApp(context, fixture.origin, baseline);
      await context.addCookies([await fixture.sessionCookie()]);
      await context.addInitScript(() => {
        (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true;
      });
      await page.setViewportSize({ width, height });
      await page.goto(fixture.origin + '/');
      const tiles = page.locator('a.tile');
      const live = page.locator('[data-grid-state="live"]');
      const sheet = page.locator('[data-overview]');
      const timeline = page.locator('[data-overview-toggle]');
      await expect(tiles.locator('canvas.shown')).toHaveCount(cameras, { timeout: 30_000 });
      await expect(sheet).toHaveCount(0);
      if (!baseline) {
        await expect(live).toHaveText('Live');
        await expect(tiles.getByText('Live', { exact: true })).toHaveCount(0);
      }
      await shot('live');

      await timeline.click();
      await expect.poll(async () => (await overview(page))?.painted).toBe(true);
      const canvas = sheet.locator('canvas');
      await sheet.evaluate((node) => Promise.all(node.getAnimations().map((animation) => animation.finished)));
      await canvas.evaluate((node) => node.parentElement!.scrollIntoView({ block: 'nearest' }));
      // Phone CSS hides the range slider. Set the same one-hour span at every size.
      await sheet.locator('input[type="range"]').evaluate((node: HTMLInputElement) => {
        node.value = node.max;
        node.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await expect(sheet.locator('[data-overview-span]')).toHaveText('1 h');
      await expect.poll(async () => {
        const o = await overview(page);
        return o && o.range.endUs - o.range.startUs;
      }).toBe(3600 * seconds);
      const first = (await overview(page))!;
      if (!baseline) {
        expect(first.playheadUs).toBe(first.nowUs);
        expect(first.rowPx).toBeGreaterThanOrEqual(20);
        expect(first.rowPx).toBeLessThanOrEqual(24);
        await expect.poll(async () => (await overview(page))?.playheadUs ?? 0, { timeout: 15_000 }).toBeGreaterThan(first.playheadUs);
        expect(await sheet.evaluate((node) => {
          const body = node.querySelector('.body')!;
          const area = node.previousElementSibling!;
          return body.scrollHeight === body.clientHeight &&
            Math.abs(node.getBoundingClientRect().top - area.getBoundingClientRect().bottom) < 1;
        })).toBe(true);
        if (width >= 1032) {
          const { topGap, bottomGap } = await page.locator('[data-grid-area]').evaluate((area) => {
            const box = area.getBoundingClientRect();
            const tiles = [...area.querySelectorAll('a.tile')].map((tile) => tile.getBoundingClientRect());
            return { topGap: Math.min(...tiles.map((tile) => tile.top)) - box.top,
              bottomGap: box.bottom - Math.max(...tiles.map((tile) => tile.bottom)) };
          });
          expect(topGap).toBeLessThan(40);
          expect(bottomGap).toBeLessThan(4);
        }
      }
      await shot('timeline');

      // Give every fixture camera footage before the scrub target. At one hour on a phone, one pixel is about 11 s.
      const hold = footageStarted ||= (await overview(page))!.nowUs;
      await expect.poll(async () => (await overview(page))?.nowUs ?? 0, { timeout: 70_000 }).toBeGreaterThan(hold + 45 * seconds);
      const view = (await overview(page))!;
      const box = (await canvas.boundingBox())!;
      const xAt = (time: number) => box.x + box.width * (time - view.range.startUs) / (view.range.endUs - view.range.startUs);
      const y = box.y + view.axisPx + view.rowPx / 2;
      await page.mouse.move(xAt(view.nowUs), y);
      await page.mouse.down();
      if (baseline) await page.mouse.move(xAt(view.nowUs) - 34, y);
      await page.mouse.move(xAt(view.nowUs - 32 * seconds), y, { steps: 5 });
      await page.mouse.up();
      await page.mouse.move(box.x - 10, y - 32);
      if (baseline) {
        await shot('dragged');
        return;
      }

      const address = new URL(page.url());
      const timeUs = Number(address.searchParams.get('t'));
      expect(address.searchParams.get('ov')).toBe('1');
      expect(timeUs).toBeGreaterThan(hold);
      await expect(page.locator('[data-grid-state="recorded"] time')).toBeVisible();
      const stills = tiles.locator('[data-recorded-picture]');
      await expect(stills).toHaveCount(cameras, { timeout: 25_000 });
      for (const at of await stills.evaluateAll((nodes) => nodes.map((node) => Number(node.getAttribute('data-recorded-picture'))))) {
        expect(Math.abs(at - timeUs)).toBeLessThan(4 * seconds);
      }
      await expect.poll(async () => (await overview(page))?.playheadUs).toBe(timeUs);
      await shot('dragged');

      // A paused picture's canvas holds the part in view alone. After a resize it still covers all of the tile the picture
      // does, at the picture's own place: read again where the tile shows more, and cut off by the tile where it shows less.
      const held = () => tiles.evaluateAll((nodes) => nodes.map((tile) => {
        const t = tile.getBoundingClientRect(), c = tile.querySelector('[data-recorded-picture]')?.getBoundingClientRect();
        const [x, y, w, h] = tile.querySelector<HTMLElement>('.frame')!.dataset.picture!.split(' ').map(Number);
        if (!c) return { tile: Math.round(t.width), missing: Infinity, over: Infinity };
        // How far each side of the canvas is outside the visible part of the picture (less than nothing: inside it).
        const past = [t.left + Math.max(0, x) - c.left, t.top + Math.max(0, y) - c.top,
          c.right - t.left - Math.min(t.width, x + w), c.bottom - t.top - Math.min(t.height, y + h)];
        const picture = [t.left + x - c.left, t.top + y - c.top, c.right - t.left - x - w, c.bottom - t.top - y - h];
        return { tile: Math.round(t.width), missing: Math.max(...past.map((side) => -side)), over: Math.max(...past), beyond: Math.max(...picture) };
      }));
      const most = async (key: 'missing' | 'over' | 'beyond') => Math.max(...(await held()).map((tile) => tile[key] ?? Infinity));
      expect(await most('missing')).toBeLessThan(1);
      expect(await most('over')).toBeLessThan(1);
      for (const size of [{ width: Math.round(width * 0.75), height }, { width, height }]) {
        const before = (await held())[0].tile;
        await page.setViewportSize(size);
        await expect.poll(async () => (await held())[0].tile, { message: 'the tile has its new width' }).not.toBe(before);
        await expect.poll(() => most('missing'), { timeout: 25_000 }).toBeLessThan(1);
        expect(await most('beyond')).toBeLessThan(1);
        await expect(stills).toHaveCount(cameras);
      }

      await tiles.first().click();
      await expect(page).toHaveURL(new RegExp(`/camera/[^?]+\\?t=${timeUs}(?:&|$)`));
      await page.goBack();
      await expect(page).toHaveURL(address.href);
      await expect(tiles.locator('[data-recorded-picture]')).toHaveCount(cameras, { timeout: 25_000 });
      await sheet.getByRole('button', { name: 'Go live', exact: true }).click();
      await expect(live).toHaveText('Live');
      await expect(tiles.locator('canvas.shown')).toHaveCount(cameras, { timeout: 30_000 });
      await expect(tiles.locator('[data-recorded-picture]')).toHaveCount(0);
      expect(new URL(page.url()).searchParams.has('t')).toBe(false);

      await canvas.click({ position: { x: 14, y: view.axisPx + view.rowPx / 2 } });
      // Timed stills are on by default, but the fixture can skip a camera's tick while doing other work.
      const empty = tiles.getByText(/^(No picture near this time|No footage here)$/);
      await expect(empty).toHaveCount(cameras);
      await timeline.click();
      await expect(sheet).toHaveCount(0);
      await expect(empty).toHaveCount(cameras);
      await page.locator('[data-grid-strip]').getByRole('button', { name: 'Go live', exact: true }).click();
      await expect(live).toHaveText('Live');
      await expect(tiles.locator('canvas.shown')).toHaveCount(cameras, { timeout: 30_000 });
    });
  }
});
