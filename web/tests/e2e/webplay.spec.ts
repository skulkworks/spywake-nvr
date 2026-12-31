import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import type { IncidentPage, Info, Page_for_Range, Page_for_TimedStill, Range } from '../../src/lib/sw/api';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

const seconds = 1_000_000;
const baseline = process.env.SW_WEBPLAY_BEFORE_BUNDLE;
const evidence = !!process.env.SW_WEBPLAY_EVIDENCE;
const cameraCount = 5;
type Overview = {
  painted: boolean; range: { startUs: number; endUs: number }; playheadUs: number; axisPx: number; rowPx: number;
};
const overview = (page: Page) => page.evaluate(() =>
  (window as Window & { swOverview?: () => Overview }).swOverview?.());
const seekAddress = (at: number) => '/?ov=1&t=' + at;
const selection = (page: Page) => Number(new URL(page.url()).searchParams.get('t'));

test.describe('grid transport with incident recording and timed stills', () => {
  let fixture: RecorderFixture;
  let runs: Range[][];
  let stills: number[][];
  let gap: number;
  let overlapping: number;
  let stillStep: { camera: number; at: number };

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(cameraCount, 'h264', false, false, false, { analysis: true, incidentStills: true });
    const now = async () => (await fixture.api<Info>('GET', '/info')).value.now_us;
    const base = (await now()) + 12 * seconds;
    await fixture.scriptAnalysis([base, base + 66 * seconds].map((from_us) => ({
      from_us, to_us: from_us + 10 * seconds, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3],
      confidence: 0.9, class: 1,
    })));

    let latestRuns: Range[][] = [];
    let latestStills: number[][] = [];
    ({ runs, stills, gap, stillStep } = await until(async () => {
      await delay(900);
      const end = await now();
      latestRuns = await Promise.all(fixture.cameras.map(async ({ id }) =>
        (await fixture.api<Page_for_Range>('GET', `/cameras/${id}/coverage?stream=sub&start_us=${base - 25 * seconds}&end_us=${end}`)).value.items));
      latestStills = await Promise.all(fixture.cameras.map(async ({ id }) =>
        (await fixture.api<Page_for_TimedStill>('GET', `/cameras/${id}/stills?from=0&to=${end}&limit=20`)).value.items.map(({ time_us }) => time_us)));
      if (latestRuns.some((items) => items.length < 2 || items[1].end_us - items[1].start_us < 6 * seconds)) return;
      const gapStart = Math.max(...latestRuns.map((row) => row[0].end_us));
      const gapEnd = Math.min(...latestRuns.map((row) => row[1].start_us));
      const middle = Math.round((gapStart + gapEnd) / 2);
      const target = [middle, middle - 4 * seconds, middle + 4 * seconds].find((at) =>
        latestStills.every((row) => {
          const distance = Math.min(...row.map((stamp) => Math.abs(stamp - at)));
          return distance > 2 * seconds && distance <= 26 * seconds;
        }));
      const step = latestStills.flatMap((row, camera) => row.slice(1).map((stamp, index) =>
        ({ camera, at: Math.round((row[index] + stamp) / 2) })))
        .find(({ at }) => gapStart + 2 * seconds < at && at < gapEnd - 5 * seconds);
      if (target !== undefined && step) return { runs: latestRuns, stills: latestStills, gap: target, stillStep: step };
    }, 140_000).catch((error) => {
      const durations = latestRuns.map((row) => row.map((run) => (run.end_us - run.start_us) / seconds));
      throw new Error(`Fixture missed the scripted recordings or timed stills. Recording durations in seconds by camera: ${JSON.stringify(durations)}. Stills by camera: ${latestStills.map((row) => row.length)}.`, { cause: error });
    }));
    overlapping = Math.max(...runs.map((row) => row[1].start_us)) + seconds;
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, at: number) {
    await page.goto(fixture.origin + seekAddress(at));
    await expect.poll(async () => (await overview(page))?.painted).toBe(true);
  }

  async function openFixture(context: BrowserContext, page: Page, width: number, height: number, compare = false) {
    await useLoopbackApp(context, fixture.origin, compare && baseline ? resolve(baseline) : undefined);
    await context.addCookies([await fixture.sessionCookie()]);
    await context.addInitScript(() => {
      (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true;
    });
    await page.setViewportSize({ width, height });
  }

  async function zoomToHour(page: Page) {
    await page.locator('[data-overview-zoom]').evaluate((slider: HTMLInputElement) => {
      slider.value = '0';
      slider.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await expect.poll(async () => {
      const view = await overview(page);
      return view && view.range.endUs - view.range.startUs;
    }).toBe(3600 * seconds);
  }

  for (const phase of baseline ? ['before', 'after'] : ['after']) {
    const compare = phase === 'before';
    for (const [width, height] of [[402, 874], [1512, 982]]) {
      test(`captures the ${phase} fixture grid at ${width}px`, async ({ context, page, browserName }) => {
        test.skip(!evidence || browserName !== 'chromium', 'Evidence uses Chrome at the requested widths.');
        await openFixture(context, page, width, height, compare);
        await mkdir('test-results', { recursive: true });
        const shot = (state: string) => page.screenshot({
          path: `test-results/webplay-${phase}-${state}-${width}.png`, animations: 'disabled', scale: 'css',
        });
        await open(page, gap);
        const timeline = page.locator('[data-overview]');
        await timeline.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
        await zoomToHour(page);
        const view = (await overview(page))!;
        const bounds = (await timeline.locator('canvas').boundingBox())!;
        const x = bounds.x + bounds.width * (gap - view.range.startUs) / (view.range.endUs - view.range.startUs);
        const y = bounds.y + view.axisPx + view.rowPx / 2;
        await page.mouse.move(x - 20, y);
        await page.mouse.down();
        await page.mouse.move(x, y, { steps: 4 });
        await page.mouse.up();
        await page.mouse.move(bounds.x - 8, bounds.y - 8);
        if (compare) {
          await expect(page.getByText('No footage here', { exact: true })).toHaveCount(cameraCount, { timeout: 20_000 });
        } else {
          await expect(page.locator('[data-grid-still-time]')).toHaveCount(cameraCount);
        }
        await shot('stills');
        if (!compare && width < 700) await page.getByRole('button', { name: 'Timeline legend' }).click();
        if (!compare) await expect(page.locator('[data-overview-legend]')).toBeVisible();
        await shot('legend');
        await open(page, overlapping);
        await zoomToHour(page);
        if (compare) {
          await expect(page.locator('[data-recorded-picture]')).toHaveCount(cameraCount, { timeout: 20_000 });
        } else {
          await page.locator('[data-overview]').getByRole('button', { name: 'Play', exact: true }).click();
          await expect(page.locator('[data-grid-player][data-recorded-picture]')).toHaveCount(3, { timeout: 7500 });
        }
        await shot('playing');
      });
    }
  }

  test('stills, playback limit, scrubbing, event steps and keyboard shortcuts', async ({ context, page }) => {
    await openFixture(context, page, 1512, 982, !!process.env.SW_WEBPLAY_FAIL_FIRST);
    const scope = page.locator('[data-overview]');
    const play = scope.getByRole('button', { name: 'Play', exact: true });
    const pause = scope.getByRole('button', { name: 'Pause', exact: true });
    const previous = scope.getByRole('button', { name: 'Previous event' });
    const next = scope.getByRole('button', { name: 'Next event' });
    const moving = page.locator('[data-grid-player]');
    const timed = page.locator('[data-grid-still]');
    const chips = page.locator('[data-grid-still-time]');

    await open(page, gap);
    await expect(timed).toHaveCount(cameraCount);
    await expect(chips).toHaveCount(cameraCount);
    const exactCamera = stills.findIndex((row, index) =>
      row.some((at) => runs[index].every((run) => at < run.start_us || at >= run.end_us)));
    expect(exactCamera).toBeGreaterThanOrEqual(0);
    const exactTile = page.locator(`a.tile[data-camera="${fixture.cameras[exactCamera].id}"]`);
    const exact = stills[exactCamera].find((at) => runs[exactCamera].every((run) => at < run.start_us || at >= run.end_us))!;
    expect(exact).toBeGreaterThan(0);
    await open(page, exact);
    await expect(exactTile.locator('[data-grid-still]')).toHaveCount(1);
    await expect(exactTile.locator('[data-grid-still-time]')).toHaveCount(0);
    await open(page, Math.min(...stills.map((row) => row[0])) - 125 * seconds);
    await expect(page.getByText(/^(No picture near this time|No footage here)$/)).toHaveCount(cameraCount);

    // Every camera saw the same two boxes, so its events start together or nearly so: each different start is a step.
    const events = (await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=asc&limit=50')).value.items;
    const starts = [...new Set(events.map((event) => event.start_us))].sort((a, b) => a - b);
    expect(starts.length).toBeGreaterThanOrEqual(2);
    await open(page, starts[0] - seconds);
    await next.click();
    await expect.poll(() => selection(page)).toBe(starts[0]);
    await page.keyboard.press(']');
    await expect.poll(() => selection(page)).toBe(starts[1]);
    await page.keyboard.press('[');
    await expect.poll(() => selection(page)).toBe(starts[0]);
    await expect(previous).toBeDisabled();
    await open(page, starts.at(-1)!);
    await expect(next).toBeEnabled();
    await expect(previous).toBeEnabled();

    // The grid leaves shortcuts to the user's input.
    await page.evaluate(() => {
      const input = document.createElement('input');
      document.body.append(input);
      input.focus();
    });
    for (const key of ['Space', '[', ']']) await page.keyboard.press(key);
    await expect(page.locator('body > input')).toHaveValue(' []');
    expect(selection(page)).toBe(starts.at(-1));
    await expect(play).toBeVisible();

    const { at: stepAt, camera: stepCamera } = stillStep;
    const steppingTile = page.locator(`a.tile[data-camera="${fixture.cameras[stepCamera].id}"]`);
    await open(page, stepAt - seconds);
    const oldStill = await steppingTile.locator('[data-grid-still]').getAttribute('data-grid-still');
    await page.keyboard.press('Space');
    await expect(pause).toBeVisible();
    await expect.poll(async () => (await overview(page))?.playheadUs).toBeGreaterThan(stepAt);
    await expect(steppingTile.locator('[data-grid-still]')).not.toHaveAttribute('data-grid-still', oldStill!, { timeout: 6500 });
    await expect(moving).toHaveCount(0);
    await page.keyboard.press('Space');
    await expect(play).toBeVisible();

    await open(page, overlapping);
    await play.click();
    await expect(moving).toHaveCount(3);
    await expect(page.locator('[data-grid-player][data-recorded-picture]')).toHaveCount(3, { timeout: 7500 });
    await expect(timed).toHaveCount(cameraCount - 3);
    const ids = await moving.evaluateAll((nodes) => nodes.map((node) => node.closest('a.tile')?.getAttribute('data-camera')));
    expect(ids).toEqual(await page.locator('a.tile').evaluateAll((nodes) => nodes.slice(0, 3).map((node) => node.getAttribute('data-camera'))));
    const stamps = await moving.evaluateAll((nodes) => nodes.map((node) => Number(node.getAttribute('data-recorded-picture'))));
    await expect.poll(async () => moving.evaluateAll((nodes, before) => nodes.length === 3 && nodes.every((node, index) => Number(node.getAttribute('data-recorded-picture')) > before[index]), stamps)).toBe(true);

    const canvas = scope.locator('canvas');
    const bounds = (await canvas.boundingBox())!;
    const state = (await overview(page))!;
    const y = bounds.y + state.axisPx + state.rowPx / 2;
    await page.mouse.move(bounds.x + bounds.width * 0.9, y);
    await page.mouse.down();
    await expect(play).toBeVisible();
    await page.mouse.move(bounds.x + bounds.width * 0.8, y, { steps: 5 });
    await expect.poll(async () => (await overview(page))?.playheadUs).toBeLessThan(overlapping);
    await page.mouse.up();
    await expect.poll(() => selection(page)).toBeLessThan(overlapping);
    expect(selection(page)).toBeGreaterThan(0);
    await expect(moving).toHaveCount(0);

    const nearNow = (await fixture.api<Info>('GET', '/info')).value.now_us - 3 * seconds;
    await open(page, nearNow);
    await play.click();
    await expect(page.locator('[data-grid-state="live"]')).toBeVisible({ timeout: 8000 });
    await expect(moving).toHaveCount(0);
    expect(new URL(page.url()).searchParams.has('t')).toBe(false);
  });
});
