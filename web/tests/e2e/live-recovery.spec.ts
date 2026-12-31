import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { LivePhase, LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A live view recovers by itself, on the grid, against a server with simulated cameras. Every context goes through
// useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing outside
// 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture of a tile: every assertion is on the
// pipeline's own counters and states, read in the page.

type Tile = { stats: LiveStats | null };

/** Each tile's stats, by camera name, or null without pictures. */
async function readout(page: Page): Promise<Record<string, Tile> | null> {
  return page.evaluate(() => {
    const read = (window as Window & { swGridPictures?: () => { cameras: Record<string, Tile> } }).swGridPictures;
    if (!read) return null;
    const named: Record<string, Tile> = {};
    for (const [id, tile] of Object.entries(read().cameras)) {
      named[document.querySelector(`a.tile[data-camera="${id}"] .name`)?.textContent ?? id] = tile;
    }
    return named;
  });
}

async function drawn(page: Page): Promise<Record<string, number>> {
  const tiles = (await readout(page)) ?? {};
  return Object.fromEntries(Object.entries(tiles).map(([name, tile]) => [name, tile.stats?.drawn ?? 0]));
}

async function view(page: Page, name: string) {
  const stats = (await readout(page))?.[name]?.stats;
  return stats ? { phase: stats.phase, heldBy: stats.heldBy } : null;
}

const names = (count: number) => Array.from({ length: count }, (_, index) => `Camera ${index + 1}`);

/** Waits until every named tile has drawn at least `count` pictures more than in `since`. */
async function drawing(page: Page, tiles: readonly string[], since: Record<string, number> = {}, count = 5, timeout = 30_000) {
  await expect.poll(async () => {
    const now = await drawn(page);
    return tiles.filter((name) => (now[name] ?? 0) - (since[name] ?? 0) < count);
  }, { timeout, message: `tiles not drawing: ${tiles.join(', ')}` }).toEqual([]);
}

type Row = { t: number; drawn: Record<string, number>; phase: Record<string, LivePhase | undefined> };
type Counting = Window & { __counts?: Row[]; __counter?: ReturnType<typeof setInterval>; swGridPictures?: () => { cameras: Record<string, Tile> } };

/**
 * Reads every tile's picture counter and phase in the page, by camera ID, every 50 ms (the worker reports every
 * 100 ms). Returns the page's clock when counting began.
 */
async function startCounting(page: Page) {
  return page.evaluate(() => {
    const w = window as Counting;
    w.__counts = [];
    w.__counter = setInterval(() => {
      const read = w.swGridPictures?.();
      if (!read) return;
      const row: Row = { t: performance.now(), drawn: {}, phase: {} };
      for (const [id, tile] of Object.entries(read.cameras)) {
        row.drawn[id] = tile.stats?.drawn ?? 0;
        row.phase[id] = tile.stats?.phase;
      }
      w.__counts!.push(row);
    }, 50);
    return performance.now();
  });
}

/**
 * Whether the tile of camera `id` was seen to react since `from` (page clock): its phase left live, or its pictures
 * stopped for 1 s, five times the longest stillness its 100 ms reports show while it draws. Then the picture count
 * when the reaction last showed (the latest one while it still shows), or null if nothing happened.
 */
function reaction(page: Page, id: string, from: number) {
  return page.evaluate(({ id, from }) => {
    const rows = ((window as Counting).__counts ?? []).filter((row) => row.t >= from && id in row.drawn);
    let since = rows[0]?.t ?? 0;
    let seen: number | null = null;
    for (let index = 0; index < rows.length; index++) {
      if (index && rows[index].drawn[id] > rows[index - 1].drawn[id]) since = rows[index].t;
      if (rows[index].phase[id] !== 'live' || rows[index].t - since >= 1_000) seen = rows[index].drawn[id];
    }
    return seen;
  }, { id, from });
}

/**
 * Stops counting; for each tile (by camera ID), how much its counter rose, the longest time it stood still, and how
 * many samples were taken over how long.
 */
function stopCounting(page: Page, ids: readonly string[]) {
  return page.evaluate((ids) => {
    const w = window as Counting;
    clearInterval(w.__counter);
    const rows = w.__counts!.filter((row) => ids.every((id) => id in row.drawn));
    const elapsedMs = rows.length ? rows[rows.length - 1].t - rows[0].t : 0;
    return Object.fromEntries(ids.map((id) => {
      let still = 0;
      let since = rows[0]?.t ?? 0;
      for (let index = 1; index < rows.length; index++) {
        if (rows[index].drawn[id] > rows[index - 1].drawn[id]) since = rows[index].t;
        still = Math.max(still, rows[index].t - since);
      }
      const rise = rows.length ? rows[rows.length - 1].drawn[id] - rows[0].drawn[id] : 0;
      return [id, { rise, stillMs: Math.round(still), samples: rows.length, elapsedMs: Math.round(elapsedMs) }];
    }));
  }, ids);
}

/** The lowest frame rate the server probed on either stream of each camera, by camera ID. */
async function frameRates(fixture: RecorderFixture) {
  type Probe = { fps?: number | null };
  const status = await fixture.api<{ cameras: { id: string; value: { streams: { main: { probe: Probe }; sub: { probe: Probe } } } }[] }>('GET', '/status');
  return new Map(fixture.cameras.map((camera) => {
    const streams = status.value.cameras.find((item) => item.id === camera.id)?.value.streams;
    return [camera.id, Math.min(streams?.main.probe.fps ?? 0, streams?.sub.probe.fps ?? 0)];
  }));
}

/** Page errors and console errors, from before the first load. */
function watchErrors(page: Page) {
  const errors: string[] = [];
  page.on('console', (message) => { if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`); });
  page.on('pageerror', (error) => errors.push(error.message));
  return errors;
}

test.describe('a live view recovers by itself', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4);
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
  }

  test('a camera turned off and on again gets its pictures back without a reload, and the other tiles never stop', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const errors = watchErrors(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await drawing(page, names(4));
    const others = fixture.cameras.slice(0, 3).map((camera) => camera.id);
    const fourth = fixture.cameras[3].id;
    const fps = await frameRates(fixture);
    await startCounting(page);

    // Off for a while: the server marks the camera Disabled, and a Disabled camera has no tile (the grid
    // leaves out Disabled cameras), so its tile and its view go while the others draw on. Back on,
    // its tile comes back and draws again, with a new view counting from nothing, without a reload.
    const tile4 = page.locator(`a.tile[data-camera="${fourth}"]`);
    try {
      await fixture.updateCamera(3, { enabled: false });
      await expect(tile4).toHaveCount(0, { timeout: 15_000 });
      await expect(page.locator('a.tile')).toHaveCount(3);
      await expect.poll(() => view(page, 'Camera 4')).toBeNull();
      await drawing(page, names(3), await drawn(page));
    } finally {
      await fixture.updateCamera(3, { enabled: true });
    }
    await expect(tile4).toHaveCount(1, { timeout: 15_000 });
    await expect(page.locator('a.tile')).toHaveCount(4);
    await drawing(page, ['Camera 4']);
    await expect.poll(() => view(page, 'Camera 4'), { timeout: 15_000 }).toEqual({ phase: 'live', heldBy: null });

    // Off and on again at once, so that health may never say it was off: back by itself all the same. The tile must
    // be seen to react, or the camera was back before the server noticed and nothing was tested: then again, off for
    // twice as long, up to 2.4 s.
    for (let offMs = 300; ; offMs *= 2) {
      const from = await page.evaluate(() => performance.now());
      try {
        await fixture.updateCamera(3, { enabled: false });
        await page.waitForTimeout(offMs);
      } finally {
        await fixture.updateCamera(3, { enabled: true });
      }
      await page.waitForTimeout(2_000);
      const reacted = await reaction(page, fourth, from);
      if (reacted !== null) {
        console.log(`Camera 4 reacted to being off for ${offMs} ms`);
        await drawing(page, ['Camera 4'], { 'Camera 4': reacted });
        await expect.poll(() => view(page, 'Camera 4'), { timeout: 15_000 }).toEqual({ phase: 'live', heldBy: null });
        break;
      }
      expect(offMs, `Camera 4 never reacted to being turned off, up to ${offMs} ms at a time`).toBeLessThan(2_400);
    }

    // The other tiles drew all along: their counters rose throughout and never stood still for long.
    const counted = await stopCounting(page, others);
    for (const id of others) {
      const { samples, rise, stillMs, elapsedMs } = counted[id];
      console.log(`${id}: ${samples} samples, ${rise} pictures, still at most ${stillMs} ms, in ${elapsedMs} ms at ${fps.get(id)} fps`);
      // Counting ran for elapsedMs (at least 3 s off, 2 s after each quick toggle and the waits to draw again: over
      // 5 s). At one sample every 50 ms that is elapsedMs / 50 samples, and at the camera's probed rate
      // elapsedMs / 1000 * fps pictures. The floors are half of each, so a loaded machine that runs its timers or
      // draws at half speed still passes, while a tile that stopped for more than half the time does not.
      expect(fps.get(id), `${id}: probed frame rate`).toBeGreaterThan(0);
      expect(samples, `${id}: samples in ${elapsedMs} ms`).toBeGreaterThanOrEqual(Math.floor(elapsedMs / 50 / 2));
      expect(rise, `${id}: pictures drawn in ${elapsedMs} ms at ${fps.get(id)} fps`).toBeGreaterThanOrEqual(Math.floor(elapsedMs / 1_000 * fps.get(id)! / 2));
      // A tile still for 2.5 s fails: a stall of the kind this guards against (a tile caught up in another tile's
      // recovery, waiting on a reconnect or a refused set) lasts far longer, while a busy machine can pause drawing
      // for a second or so.
      expect(stillMs, `${id}: longest time without a new picture`).toBeLessThan(2_500);
    }
    for (const name of names(3)) expect(await view(page, name), name).toEqual({ phase: 'live', heldBy: null });
    expect(errors).toEqual([]);
  });
});
