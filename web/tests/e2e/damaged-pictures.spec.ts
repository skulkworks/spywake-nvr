import { randomUUID } from 'node:crypto';
import { expect, test, type Page } from '@playwright/test';
import type { PutCamera } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Live video past a damaged picture (LIVESTALL), on the camera screen and on the grid at once, from one camera whose clip
// has a damaged picture in every second (`h264-damaged` in camsim.py), among them a key and two in a row, 2 s between
// keys. Chrome's and WebKit's decoders fail on each, and waiting for the next key stood still for up to 2 s. Only the
// pipeline's own counters are read, never a picture.

type Readout = Window & {
  swCameraPicture?: () => { stats: LiveStats | null };
  swGridPictures?: () => { cameras: Record<string, { stats: LiveStats | null }> };
  __gaps?: { drawn: number; since: number; longest: number };
};

async function stats(page: Page, id: string) {
  return page.evaluate((id) => {
    const w = window as Readout;
    return w.swCameraPicture?.().stats ?? w.swGridPictures?.().cameras[id]?.stats ?? null;
  }, id);
}

/** Follows the counter of pictures drawn every 20 ms (the worker reports every 100 ms) for the longest time it stood still. */
async function watchGaps(page: Page, id: string) {
  await page.evaluate((id) => {
    const w = window as Readout;
    const gaps = w.__gaps = { drawn: 0, since: performance.now(), longest: 0 };
    setInterval(() => {
      const found = w.swCameraPicture?.().stats ?? w.swGridPictures?.().cameras[id]?.stats;
      const now = performance.now();
      if (found && found.drawn !== gaps.drawn) { gaps.drawn = found.drawn; gaps.since = now; }
      gaps.longest = Math.max(gaps.longest, now - gaps.since);
    }, 20);
  }, id);
}

test('a damaged picture is left out and live video goes on, on the camera screen and on the grid', async ({ browser }) => {
  test.setTimeout(150_000);
  const fixture = await RecorderFixture.start(0);
  try {
    const source = await fixture.separateSource(undefined, 'h264-damaged');
    const id = randomUUID();
    const off = [{ key: 'mode', value: 'off' }] as const;
    const config: PutCamera = { name: 'Damaged', enabled: true, credential_id: null, management: null, endpoints: source.endpoints,
      settings: { main: [...off], sub: [...off] } };
    await fixture.api('PUT', '/cameras/' + id, config, { 'If-None-Match': '*' });
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 800 },
      // Twice the pixels: both views are larger than the 720p sub stream, so they show main, and could step down from it.
      deviceScaleFactor: 2 });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await context.addInitScript(() => { (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true; });
    const screens = { camera: await context.newPage(), grid: await context.newPage() };
    await screens.camera.goto(`${fixture.origin}/camera/${id}`);
    await screens.grid.goto(fixture.origin + '/');
    for (const page of Object.values(screens)) {
      await expect.poll(async () => (await stats(page, id))?.drawn ?? 0, { timeout: 30_000 }).toBeGreaterThan(15);
      await watchGaps(page, id);
    }
    // Two rounds of the clip: every kind of damage twice on each screen.
    await screens.camera.waitForTimeout(17_000);
    for (const [screen, page] of Object.entries(screens)) {
      const now = (await stats(page, id))!;
      const longest = await page.evaluate(() => Math.round((window as Readout).__gaps!.longest));
      console.log(`${screen}: longest still ${longest} ms, repairs ${now.decoderRepairs}, errors ${now.decoderErrors}, drawn ${now.drawn}, dropped ${now.dropped}, ${now.profile} for ${now.reason}`);
      expect.soft(now.decoderRepairs, `${screen}: damaged pictures left out`).toBeGreaterThanOrEqual(16);
      expect.soft(now.decoderErrors, `${screen}: no wait for a key`).toBe(0);
      // Main all along, and by the usual rule: damage is not a computer that can't keep up.
      expect.soft(now.profile, `${screen}: the stream`).toBe('main');
      expect.soft(now.reason, `${screen}: why`).toBe('size');
      expect.soft(now.stepDowns, `${screen}: step downs`).toBe(0);
      expect.soft(longest, `${screen}: the longest the picture stood still, in ms`).toBeLessThan(700);
    }
    await context.close();
  } finally {
    await fixture.close();
  }
});
