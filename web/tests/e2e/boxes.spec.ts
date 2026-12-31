import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// Detection boxes on live and recorded pictures, in Chrome and WebKit, against the fixture server with its
// test analysis and scripted boxes. Every context goes through useLoopbackApp before its first page, and every browser
// is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or
// attaches any picture, screenshot, video or canvas export, and no pixel of a video canvas is read: every assertion
// is on the pipeline's own counters.

const SEC = 1_000_000;
type Tile = { stats: LiveStats | null };
type Counters = { drawn: number; dropped: number; stepDowns: number; profile: string; hold: number };

async function tiles(page: Page): Promise<Record<string, Tile>> {
  return page.evaluate(() => (window as Window & { swGridPictures?: () => { cameras: Record<string, Tile> } }).swGridPictures?.().cameras ?? {});
}

async function counters(page: Page): Promise<Record<string, Counters>> {
  return Object.fromEntries(Object.entries(await tiles(page)).flatMap(([id, { stats }]) => stats ? [[id, {
    drawn: stats.drawn, dropped: stats.dropped, stepDowns: stats.stepDowns, profile: stats.profile, hold: stats.playoutDelayUs,
  }]] : []));
}

/** Each tile's pictures drawn and dropped, its step-downs and its largest hold over `ms`, sampled every second. */
async function measure(page: Page, ms: number) {
  const before = await counters(page);
  const largest: Record<string, number> = {};
  for (let elapsed = 0; elapsed < ms; elapsed += 1_000) {
    await page.waitForTimeout(1_000);
    for (const [id, now] of Object.entries(await counters(page))) largest[id] = Math.max(largest[id] ?? 0, now.hold);
  }
  const after = await counters(page);
  return Object.fromEntries(Object.entries(after).map(([id, now]) => {
    const then = before[id] ?? { drawn: 0, dropped: 0, stepDowns: 0 };
    return [id, { drawn: now.drawn - then.drawn, dropped: now.dropped - then.dropped, stepDowns: now.stepDowns - then.stepDowns,
      profile: now.profile, largestHold: largest[id] ?? now.hold }];
  }));
}

type Boxes = LiveStats['boxes'];

async function cameraBoxes(page: Page): Promise<Boxes | null> {
  return page.evaluate(() => (window as Window & { swCameraPicture?: () => { stats: LiveStats | null } }).swCameraPicture?.().stats?.boxes ?? null);
}

/** Tracks records on the page's live media sockets: time, first operation and the time they were received. */
function watchTracks(page: Page) {
  const records: { sampleUs: number; firstOp: number }[] = [];
  page.on('websocket', (socket) => {
    if (!socket.url().includes('/v0/media') || !socket.url().includes('purpose=live')) return;
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload === 'string' || payload.length < 23 || payload[4] !== 0 || payload[5] !== 3) return;
      records.push({ sampleUs: Number(payload.readBigInt64BE(12)), firstOp: payload[22] });
    });
  });
  return records;
}

type MirrorTrack = { camera_id: string; stationary_since_us?: number | null };

async function mirrorTracks(fixture: RecorderFixture, cameraId: string) {
  const page = (await fixture.api<{ items: { id: string; resource: { kind: string; data: MirrorTrack } }[] }>('GET', '/snapshot?limit=200')).value;
  return page.items.filter(({ resource }) => resource.kind === 'track' && resource.data.camera_id === cameraId);
}

const still = (fromUs: number, toUs: number, x: number): ScriptedBox =>
  ({ from_us: fromUs, to_us: toUs, from: [x, 0.5, 0.15, 0.3], to: [x, 0.5, 0.15, 0.3] });

test.describe('boxes with analysis', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(6, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
  });

  test.afterAll(async () => { await fixture?.close(); });

  test('still tracks do not raise the hold, drop pictures or step 4K grid tiles down', async ({ browser }) => {
    test.setTimeout(240_000);
    // Six 4K main-stream tiles: each tile's share of the decoded pool holds six 3840 × 2160 pictures (300 ms at
    // 20 pictures a second), so a hold near its 400 ms cap would drop pictures on every tile.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1600, height: 900 }, deviceScaleFactor: 2 });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const drawing = async (count: number) => expect.poll(async () =>
      Object.values(await counters(page)).filter((tile) => tile.drawn >= count && tile.profile === 'main').length,
    { timeout: 60_000, message: 'six 4K tiles drawing' }).toBe(6);

    await fixture.scriptAnalysis([]);
    await page.goto(fixture.origin + '/');
    await drawing(20);
    const without = await measure(page, 20_000);

    // Three still objects on every camera, measured about once a second; the grid opened again after they are
    // tracked, so every lane starts with a seed of samples up to two seconds old.
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([0.1, 0.4, 0.7].map((x) => still(t0, t0 + 600 * SEC, x)));
    await page.waitForTimeout(6_000);
    await page.reload();
    await drawing(5);
    const withTracks = await measure(page, 30_000);
    await fixture.scriptAnalysis([]);
    console.log('without tracks', JSON.stringify(without));
    console.log('with still tracks', JSON.stringify(withTracks));

    for (const [id, tile] of Object.entries(withTracks)) {
      const base = without[id];
      // The hold follows how late live samples are (more under load), but a seed drove it to its 400 ms cap.
      expect(tile.largestHold, `hold of ${id}`).toBeLessThan(350_000);
      expect(tile.stepDowns, `step-downs of ${id}`).toBeLessThanOrEqual(base.stepDowns);
      expect(tile.profile, `stream of ${id}`).toBe('main');
      expect(tile.dropped / Math.max(1, tile.drawn), `drops of ${id}`).toBeLessThanOrEqual(base.dropped / Math.max(1, base.drawn) + 0.02);
    }
    await context.close();
  });

  test('a still object stays drawn, faint, between samples seconds apart and goes at its end', async ({ browser }) => {
    test.setTimeout(180_000);
    const cameraId = fixture.cameras[0].id;
    // The earlier test's tracks end first, so every track here is this test's.
    await expect.poll(async () => (await mirrorTracks(fixture, cameraId)).length, { timeout: 60_000, intervals: [1_000] }).toBe(0);
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([still(t0, t0 + 600 * SEC, 0.4)]);
    // The server marks it not moving after 30 s; the mirror entry carries stationary_since_us.
    await expect.poll(async () => (await mirrorTracks(fixture, cameraId)).some(({ resource }) => resource.data.stationary_since_us != null),
      { timeout: 60_000, intervals: [1_000], message: 'mirror track entry with stationary_since_us' }).toBe(true);

    // A view opened onto the parked object draws it from its first picture, without 30 s of its own samples.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const records = watchTracks(page);
    await page.goto(`${fixture.origin}/camera/${cameraId}`);
    await expect.poll(async () => (await cameraBoxes(page))?.drawn ?? 0, { timeout: 30_000, message: 'still box drawn' }).toBe(1);
    const readings: Boxes[] = [];
    for (let i = 0; i < 50; i++) {
      readings.push((await cameraBoxes(page))!);
      await page.waitForTimeout(100);
    }
    const measured = records.filter(({ firstOp }) => firstOp === 1).map(({ sampleUs }) => sampleUs);
    const times = [...new Set(measured)].sort((a, b) => a - b);
    const gaps = times.slice(1).map((time, i) => time - times[i]);
    console.log('still: sample gaps (ms)', JSON.stringify(gaps.map((gap) => Math.round(gap / 1000))));
    // Samples about a second apart, far past the 600 ms an estimate lasts, and the box never left nor went bright.
    expect(Math.max(...gaps.slice(-3))).toBeGreaterThan(700_000);
    expect(readings.filter((reading) => reading.drawn !== 1 || reading.faint !== 1)).toEqual([]);

    // Ended: the server ends the track some seconds after the detector stops seeing it; the box is held until then.
    const before = records.length;
    await fixture.scriptAnalysis([]);
    await expect.poll(() => records.slice(before).some(({ firstOp }) => firstOp === 3),
      { timeout: 60_000, message: 'end of the still track' }).toBe(true);
    const endUs = records.slice(before).find(({ firstOp }) => firstOp === 3)!.sampleUs;
    const lastSampleUs = Math.max(...records.filter(({ firstOp, sampleUs }) => firstOp === 1 && sampleUs <= endUs).map(({ sampleUs }) => sampleUs));
    await expect.poll(async () => {
      const boxes = (await cameraBoxes(page))!;
      return boxes.drawn === 0 && boxes.ptsUs !== null && boxes.ptsUs > endUs + 200_000;
    }, { timeout: 10_000, message: 'still box gone after its end' }).toBe(true);
    const last = (await cameraBoxes(page))!.lastBoxPtsUs!;
    console.log('still: last sample, end, last picture with its box (ms after the last sample)',
      0, Math.round((endUs - lastSampleUs) / 1000), Math.round((last - lastSampleUs) / 1000));
    expect(endUs - lastSampleUs).toBeGreaterThan(600_000);
    expect(last).toBeGreaterThanOrEqual(endUs);
    expect(last).toBeLessThan(endUs + 200_000);
    await context.close();
  });

  test('a moving object is drawn at full strength and goes 600 ms after its last sample', async ({ browser }) => {
    test.setTimeout(120_000);
    const cameraId = fixture.cameras[0].id;
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const records = watchTracks(page);
    await page.goto(`${fixture.origin}/camera/${cameraId}`);
    await expect.poll(async () => (await cameraBoxes(page))?.ptsUs ?? null, { timeout: 30_000 }).not.toBeNull();
    expect((await cameraBoxes(page))!.drawn).toBe(0);

    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const endUs = t0 + 5 * SEC;
    await fixture.scriptAnalysis([{ from_us: t0 + SEC, to_us: endUs, from: [0.1, 0.4, 0.1, 0.25], to: [0.7, 0.4, 0.1, 0.25] }]);
    await expect.poll(async () => (await cameraBoxes(page))?.drawn ?? 0, { timeout: 20_000, message: 'moving box drawn' }).toBe(1);
    const readings: Boxes[] = [];
    while (((await cameraBoxes(page))!.ptsUs ?? 0) < endUs - 500_000) {
      readings.push((await cameraBoxes(page))!);
      await page.waitForTimeout(100);
    }
    expect(readings.filter((reading) => reading.drawn === 1).length).toBeGreaterThan(10);
    expect(readings.filter((reading) => reading.faint !== 0)).toEqual([]);
    await expect.poll(async () => {
      const boxes = (await cameraBoxes(page))!;
      return boxes.drawn === 0 && (boxes.ptsUs ?? 0) > endUs + SEC;
    }, { timeout: 15_000, message: 'moving box gone' }).toBe(true);
    const lastSampleUs = Math.max(...records.filter(({ firstOp }) => firstOp === 1).map(({ sampleUs }) => sampleUs));
    const last = (await cameraBoxes(page))!.lastBoxPtsUs!;
    console.log('moving: last picture with its box, ms after its last sample', Math.round((last - lastSampleUs) / 1000));
    expect(last).toBeGreaterThan(lastSampleUs + 450_000);
    expect(last).toBeLessThanOrEqual(lastSampleUs + 600_000);
    await fixture.scriptAnalysis([]);
    await context.close();
  });
});
