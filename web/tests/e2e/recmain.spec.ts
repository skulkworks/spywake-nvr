import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import type { Info, Page_for_Range } from '../../src/lib/sw/api';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

test('large recorded grid tiles play Main and resize without resetting the clock', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(2, 'all-hevc');
  try {
    const at = await until(async () => {
      const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
      const target = now - 16_000_000;
      const streams = await Promise.all(fixture.cameras.flatMap(({ id }) => ['main', 'sub'].map(async (stream) =>
        (await fixture.api<Page_for_Range>('GET', `/cameras/${id}/coverage?stream=${stream}&start_us=${target - 1_000_000}&end_us=${now}`)).value.items)));
      if (streams.every((ranges) => ranges.some((run) => run.start_us <= target && run.end_us > target + 3_000_000))) return target;
    }, 40_000);
    const baseline = process.env.SW_RECMAIN_BASELINE;
    await useLoopbackApp(context, fixture.origin, baseline);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 2000, height: 1200 });
    await page.goto(fixture.origin + '/?ov=1&t=' + at);
    await page.getByRole('button', { name: 'Performance figures' }).click();
    const tile = page.locator('a.tile').first();
    await expect(tile.locator('[data-recorded-picture]')).toBeVisible({ timeout: 15_000 });
    if (!baseline) await expect(tile.getByText('Main', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Play', exact: true }).click();
    const moving = tile.locator('[data-grid-player][data-recorded-picture]');
    await expect(moving).toHaveAttribute('data-grid-player', baseline ? 'sub' : 'main', { timeout: 10_000 });
    if (process.env.SW_RECMAIN_EVIDENCE) {
      await page.screenshot({ path: baseline ? 'test-results/recmain-web-before.png' : 'test-results/recmain-web.png' });
    }
    if (baseline) return;
    await expect(tile.getByText('Main', { exact: true })).toBeVisible();
    const previous = Number(await moving.getAttribute('data-recorded-picture'));
    await page.setViewportSize({ width: 510, height: 720 });
    await expect(moving).toHaveAttribute('data-grid-player', 'sub', { timeout: 8_000 });
    await expect.poll(async () => Number(await moving.getAttribute('data-recorded-picture'))).toBeGreaterThan(previous);
    await expect(tile.getByText('Sub', { exact: true })).toBeVisible();
  } finally {
    await fixture.close();
  }
});

test('a timeline click seeks a main frame and pause keeps the presented frame', async ({ context, page, browserName }) => {
  test.skip(browserName !== 'chromium', 'The HEVC fixture uses the Chrome decoder.');
  const fixture = await RecorderFixture.start(2, 'all-hevc', false, false, false, { analysis: true });
  try {
    const from = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: from, to_us: from + 120_000_000, from: [0.15, 0.32, 0.18, 0.3], to: [0.65, 0.32, 0.18, 0.3] },
      { from_us: from, to_us: from + 120_000_000, from: [0.24, 0.4, 0.2, 0.3], to: [0.74, 0.4, 0.2, 0.3], class: 2 },
    ]);
    const at = await until(async () => {
      const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
      const target = now - 27_000_000;
      const { value: { items } } = await fixture.api<Page_for_Range>('GET',
        `/cameras/${fixture.cameras[0].id}/coverage?stream=main&start_us=${target - 2_000_000}&end_us=${now}`);
      if (items.some((run) => run.start_us < target - 1_000_000 && run.end_us > target + 5_000_000)) return target;
    }, 55_000);
    const baseline = process.env.SW_GRIDPAUSE_BASELINE && resolve(process.env.SW_GRIDPAUSE_BASELINE);
    await useLoopbackApp(context, fixture.origin, baseline);
    await context.addCookies([await fixture.sessionCookie()]);
    await context.addInitScript(() => {
      (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true;
    });
    await page.setViewportSize({ width: 2000, height: 1200 });
    await page.goto(fixture.origin + '/?ov=1&t=' + at);
    await page.getByRole('button', { name: 'Performance figures' }).click();
    const track = page.locator('[data-overview] canvas');
    await expect(track).toBeVisible();
    await page.locator('[data-overview] input[type="range"]').evaluate((node: HTMLInputElement) => {
      node.value = node.max;
      node.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await expect(page.locator('[data-overview-span]')).toHaveText('1 h');
    await expect.poll(() => page.evaluate(() => {
      const view = (window as Window & { swOverview?: () => {
        painted: boolean; range: { startUs: number; endUs: number };
      } }).swOverview?.();
      return view?.painted && view.range.endUs - view.range.startUs;
    })).toBe(3_600_000_000);
    const point = await page.evaluate((time) => {
      const overview = (window as Window & { swOverview?: () => {
        range: { startUs: number; endUs: number }; widthPx: number; axisPx: number; rowPx: number;
      } }).swOverview?.();
      if (!overview) throw new Error('Overview not ready');
      const { range, widthPx, axisPx, rowPx } = overview;
      return { x: widthPx * (time - range.startUs) / (range.endUs - range.startUs), y: axisPx + rowPx / 2 };
    }, at);
    await track.click({ position: point });
    await expect(page).toHaveURL(/\bt=\d+/);
    const tile = page.locator('a.tile').first();
    const picture = tile.locator('[data-recorded-picture]');
    await expect(picture).toBeVisible({ timeout: 15_000 });
    if (process.env.SW_GRIDPAUSE_EVIDENCE) {
      await page.screenshot({ path: `test-results/gridpause-web-${baseline ? 'before' : 'after'}.png` });
    }
    await expect(tile.getByText('Main', { exact: true })).toBeVisible();
    const selected = Number(new URL(page.url()).searchParams.get('t'));
    const shown = Number(await picture.getAttribute('data-recorded-picture'));
    expect(Math.abs(shown - selected)).toBeLessThan(150_000);
    await tile.evaluate((element) => {
      const observer = new MutationObserver(() => {
        const first = element.querySelector('[data-grid-player][data-recorded-picture]');
        if (!first) return;
        element.setAttribute('data-test-first-frame', first.getAttribute('data-recorded-picture')!);
        observer.disconnect();
      });
      observer.observe(element, { attributes: true, childList: true, subtree: true });
    });
    await page.getByRole('button', { name: 'Play', exact: true }).click();
    const player = tile.locator('[data-grid-player][data-recorded-picture]');
    await expect(tile).toHaveAttribute('data-test-first-frame', String(shown));
    await expect.poll(async () => Number(await player.getAttribute('data-recorded-picture'))).toBeGreaterThan(shown);
    if (process.env.SW_GRIDPAUSE_EVIDENCE) {
      await expect.poll(() => page.evaluate(() => {
        const log = (window as Window & { swRecordedPaints?: { paints: { boxes: unknown[] }[] } }).swRecordedPaints;
        return Boolean(log?.paints.some(({ boxes }) => boxes.length > 0));
      })).toBe(true);
      await page.screenshot({ path: 'test-results/gridpause-boxes-web.png' });
    }
    await player.evaluate((canvas) => { canvas.setAttribute('data-test-playing-frame', ''); });
    await page.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect(tile.locator('[data-test-playing-frame][data-recorded-picture]')).toBeVisible();
    await expect(tile.locator('[data-grid-player]')).toHaveCount(0);
  } finally {
    await fixture.close();
  }
});
