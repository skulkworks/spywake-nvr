import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { Info, Lane, Range } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import type { PlaybackStatus } from '../../src/lib/sw/playback';
import type {} from './driver';
import { buildDriver } from './driver-build';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Analysis v1 advertisement and live/recorded track delivery, in Chrome and WebKit. Every context goes through
// useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing outside
// 127.0.0.1 is contacted. Nothing here saves, opens or attaches any picture, screenshot, video or canvas export.

const SEC = 1_000_000;

type Tile = { started: boolean; stats: LiveStats | null };
type CameraReadout = { cameraId: string; started: boolean; pictured: boolean; stats: LiveStats | null };

function gridReadout(page: Page): Promise<Record<string, Tile> | null> {
  return page.evaluate(() => (window as Window & { swGridPictures?: () => { cameras: Record<string, Tile> } }).swGridPictures?.().cameras ?? null);
}

function cameraReadout(page: Page): Promise<CameraReadout | null> {
  return page.evaluate(() => (window as Window & { swCameraPicture?: () => CameraReadout }).swCameraPicture?.() ?? null);
}

async function recordingsStatus(page: Page): Promise<PlaybackStatus | null> {
  const raw = await page.locator('[data-testid="archive"]').evaluateAll((elements) => elements[0]?.getAttribute('data-status'));
  return raw ? JSON.parse(raw) : null;
}

/** Collects console errors, page errors and CSP violations from before the first page load. */
async function watchErrors(page: Page) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    const violations = await page.evaluate(() => (window as Window & { __cspViolations?: string[] }).__cspViolations ?? []);
    expect(violations, where).toEqual([]);
    expect(errors, where).toEqual([]);
  };
}

type MediaSubscription = { purpose: string; cameraId: string; stream: string; tracks: boolean; sourceKind: string };
type TracksBatch = { purpose: string; lane: number; epoch: number; sampleUs: number; count: number; firstOp: number };

/** Observes media WebSocket subscriptions and binary Tracks records on `page`. */
function watchMedia(page: Page) {
  const subscriptions: MediaSubscription[] = [];
  const tracks: TracksBatch[] = [];
  const recordLanes = (purpose: string, value: unknown) => {
    const lanes = (value as { lanes?: Lane[] } | null)?.lanes ?? [];
    for (const lane of lanes) {
      subscriptions.push({
        purpose,
        cameraId: lane.camera_id,
        stream: lane.stream,
        tracks: lane.tracks,
        sourceKind: lane.source.kind,
      });
    }
  };
  page.on('websocket', (socket) => {
    if (!socket.url().includes('/v0/media')) return;
    const url = new URL(socket.url());
    const purpose = url.searchParams.get('purpose') ?? '';
    const initial = url.searchParams.get('initial');
    if (initial) recordLanes(purpose, JSON.parse(initial));
    socket.on('framesent', ({ payload }) => {
      if (typeof payload !== 'string') return;
      const message = JSON.parse(payload) as { type?: string };
      if (message.type === 'subscribe') recordLanes(purpose, message);
    });
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload === 'string') return;
      if (payload.length >= 23 && payload[4] === 0 && payload[5] === 3) {
        tracks.push({
          purpose,
          lane: payload.readUInt16BE(6),
          epoch: payload.readUInt32BE(8),
          sampleUs: Number(payload.readBigInt64BE(12)),
          count: payload.readUInt16BE(20),
          firstOp: payload[22],
        });
      }
    });
  });
  return {
    subscriptions: () => [...subscriptions],
    tracks: () => [...tracks],
  };
}

function walk(fromUs: number, toUs: number) {
  return {
    from_us: fromUs,
    to_us: toUs,
    from: [0.1, 0.4, 0.1, 0.25] as [number, number, number, number],
    to: [0.7, 0.4, 0.1, 0.25] as [number, number, number, number],
  };
}

async function coverageFor(fixture: RecorderFixture, cameraId: string, stream: 'main' | 'sub' = 'sub') {
  const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
  return (await fixture.api<{ items: Range[] }>('GET',
    `/cameras/${cameraId}/coverage?stream=${stream}&start_us=${now - 180 * SEC}&end_us=${now + 10 * SEC}`)).value.items;
}

async function openDriver(page: Page, fixture: RecorderFixture) {
  await page.goto(fixture.origin + '/#diagnostics');
  await page.evaluate(await buildDriver());
  await page.waitForFunction(() => !!window.fixturePlayback);
}

test.describe('analysis.v1 advertised with a model loaded', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
  });

  test.afterAll(async () => { await fixture?.close(); });

  test('lists analysis.v1 in /info and opens live lanes with tracks on grid and camera screen', async ({ context, page }) => {
    test.setTimeout(60_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const checkErrors = await watchErrors(page);
    const media = watchMedia(page);
    let sessionInfo: Info | null = null;
    page.on('response', async (response) => {
      if (new URL(response.url()).pathname === '/v0/info' && response.status() === 200) {
        sessionInfo = await response.json() as Info;
      }
    });

    // Grid screen: session /info lists analysis.v1, tiles open live lanes with tracks: true.
    await page.goto(fixture.origin + '/');
    const cameraIds = fixture.cameras.map((camera) => camera.id);
    await expect.poll(() => sessionInfo?.capabilities ?? [], { timeout: 10_000 }).toContain('analysis.v1');
    await expect.poll(async () => {
      const tiles = (await gridReadout(page)) ?? {};
      return cameraIds.filter((id) => (tiles[id]?.stats?.drawn ?? 0) < 3);
    }, { timeout: 30_000, message: 'grid tiles not drawing' }).toEqual([]);

    const gridSubs = media.subscriptions().filter((sub) => sub.purpose === 'live');
    expect(gridSubs.length).toBeGreaterThanOrEqual(cameraIds.length);
    for (const id of cameraIds) {
      expect(gridSubs.some((sub) => sub.cameraId === id && sub.tracks)).toBe(true);
    }
    expect(gridSubs.every((sub) => sub.tracks)).toBe(true);

    // Script a moving object and verify live Tracks records arrive on the grid's socket.
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([walk(t0, t0 + 30 * SEC)]);
    await expect.poll(() => media.tracks().filter((batch) => batch.purpose === 'live' && batch.firstOp === 1).length, {
      timeout: 20_000,
      message: 'grid live socket did not receive measured Tracks records',
    }).toBeGreaterThanOrEqual(3);

    // Camera screen: opens live lane with tracks: true and receives Tracks records.
    const beforeCameraTracks = media.tracks().length;
    const beforeCameraSubs = media.subscriptions().length;
    await page.goto(`${fixture.origin}/camera/${cameraIds[0]}`);
    await expect.poll(async () => (await cameraReadout(page))?.stats?.drawn ?? 0, {
      timeout: 20_000,
      message: 'camera screen not drawing',
    }).toBeGreaterThanOrEqual(3);

    await expect.poll(() => {
      const subs = media.subscriptions().slice(beforeCameraSubs).filter((sub) => sub.purpose === 'live');
      return subs.some((sub) => sub.cameraId === cameraIds[0] && sub.tracks);
    }, { timeout: 10_000 }).toBe(true);
    const cameraSubs = media.subscriptions().slice(beforeCameraSubs).filter((sub) => sub.purpose === 'live');
    expect(cameraSubs.every((sub) => sub.tracks)).toBe(true);

    await expect.poll(() => media.tracks().slice(beforeCameraTracks).filter((batch) => batch.purpose === 'live' && batch.firstOp === 1).length, {
      timeout: 20_000,
      message: 'camera screen live socket did not receive measured Tracks records',
    }).toBeGreaterThanOrEqual(3);
    // Live overlay hold reflects the detector period / analysis delay from Timing + Tracks.
    await expect.poll(async () => (await cameraReadout(page))?.stats?.playoutDelayUs ?? 0, {
      timeout: 10_000,
    }).toBeGreaterThan(0);

    await fixture.scriptAnalysis([]);
    await checkErrors('grid and camera live tracks');
  });

  test('delivers stored tracks on recorded lanes after seek, none at 8x, and drains cleanly on ended', async ({ context, page }) => {
    test.setTimeout(90_000);
    const cameraId = fixture.cameras[0].id;

    // Create a clean 6 s scripted walk and wait for its samples to be stored and covered by recording.
    const startUs = (await fixture.api<Info>('GET', '/info')).value.now_us + SEC;
    const walkEndUs = startUs + 6 * SEC;
    await fixture.scriptAnalysis([walk(startUs, walkEndUs)]);

    let storedTimes: number[] = [];
    await expect.poll(async () => {
      const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
      if (now < walkEndUs + 4 * SEC) return 0;
      const sidecar = (await fixture.api<{ tracks: { samples?: [number, number, number, number, number, number][] }[] }>(
        'GET', `/cameras/${cameraId}/tracks?start_us=${startUs - SEC}&end_us=${walkEndUs + 2 * SEC}`,
      )).value;
      storedTimes = sidecar.tracks.flatMap((track) => (track.samples ?? []).map((sample) => sample[0])).sort((a, b) => a - b);
      return storedTimes.length;
    }, { timeout: 30_000, message: 'stored samples for scripted walk' }).toBeGreaterThanOrEqual(10);

    let interval: Range | undefined;
    await expect.poll(async () => {
      const items = await coverageFor(fixture, cameraId, 'sub');
      interval = items.find((item) => item.start_us <= startUs && item.end_us >= walkEndUs + 2 * SEC);
      return !!interval;
    }, { timeout: 20_000, message: 'recorded coverage spanning scripted walk' }).toBe(true);
    const recorded = interval!;
    const midWalk = storedTimes[Math.floor(storedTimes.length / 2)];

    // Part A: The one UI path in the client that opens a recorded lane today (#diagnostics -> Recordings.svelte).
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const checkUiErrors = await watchErrors(page);
    const uiMedia = watchMedia(page);
    await page.goto(fixture.origin + '/#diagnostics');
    await page.getByRole('link', { name: 'Recordings' }).first().click();
    await expect.poll(async () => (await recordingsStatus(page))?.displayed?.ptsUs ?? 0, { timeout: 15_000 }).toBeGreaterThan(0);
    await expect.poll(() => uiMedia.subscriptions().some((sub) => sub.purpose === 'archive' && sub.tracks), { timeout: 10_000 }).toBe(true);
    await page.getByRole('button', { name: 'Play', exact: true }).click();
    await page.waitForTimeout(400);
    await page.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect.poll(async () => (await recordingsStatus(page))?.phase).toBe('paused');
    await page.getByLabel('Speed').selectOption('32');
    await page.waitForTimeout(400);
    await page.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect.poll(async () => (await recordingsStatus(page))?.phase).toBe('paused');
    expect((await recordingsStatus(page))?.error ?? '').toBe('');
    await checkUiErrors('diagnostics Recordings screen');

    // Part B: ArchiveEngine directly (driver.ts) to inspect exact wire Timing, Tracks, 8x, seek/pause/scrub and ended drain.
    const enginePage = await context.newPage();
    const checkEngineErrors = await watchErrors(enginePage);
    await openDriver(enginePage, fixture);

    const events = () => enginePage.evaluate(() => window.fixturePlayback.events());
    const status = (id = 0) => enginePage.evaluate((view) => window.fixturePlayback.status(view), id);

    await enginePage.evaluate(({ cameraId, recorded }) =>
      window.fixturePlayback.archive(cameraId, recorded, [recorded]), { cameraId, recorded });
    await expect.poll(async () => (await events()).some(({ reply }) => reply?.type === 'accepted'), { timeout: 10_000 }).toBe(true);

    // ArchiveEngine automatically asked for tracks: true because /info lists analysis.v1.
    const initialLanes = (await events()).flatMap(({ initial }) => initial ?? []);
    expect(initialLanes.length).toBeGreaterThan(0);
    expect(initialLanes.every((lane) => lane.tracks)).toBe(true);

    // Seek into the middle of the scripted walk: stored Tracks records arrive with period 100_000.
    await enginePage.evaluate((at) => window.fixturePlayback.seek(at), midWalk);
    await expect.poll(async () => (await status()).phase, { timeout: 10_000 }).toBe('paused');
    await expect.poll(async () => (await events()).filter(({ tracks }) => !!tracks && tracks.ops.includes('measured')).length, {
      timeout: 10_000,
      message: 'recorded lane did not receive stored Tracks records after seek',
    }).toBeGreaterThan(0);
    const seekTiming = (await events()).filter(({ timing }) => !!timing).map(({ timing }) => timing!);
    expect(seekTiming.some((t) => t.periodUs === 100_000)).toBe(true);

    // Play at 1x, pause, and scrub around the walk: no epoch or overlay errors.
    await enginePage.evaluate((at) => window.fixturePlayback.seek(at), startUs);
    await expect.poll(async () => (await status()).phase).toBe('paused');
    await enginePage.evaluate(() => window.fixturePlayback.play(4));
    await expect.poll(async () => (await status()).displayed?.ptsUs ?? 0, { timeout: 10_000 }).toBeGreaterThan(startUs + 1_500_000);
    await enginePage.evaluate(() => window.fixturePlayback.pause());
    await expect.poll(async () => (await status()).phase).toBe('paused');

    await enginePage.evaluate((at) => window.fixturePlayback.scrub(at), midWalk);
    await expect.poll(async () => (await status()).phase, { timeout: 10_000 }).toBe('paused');
    await enginePage.evaluate((at) => window.fixturePlayback.scrub(at), startUs + SEC);
    await expect.poll(async () => (await status()).phase, { timeout: 10_000 }).toBe('paused');
    expect((await status()).error).toBe('');

    // 8x (32 quarters, key-only): zero detector period and no Tracks records on the 8x epochs.
    const beforeFast = (await events()).length;
    await enginePage.evaluate(() => window.fixturePlayback.play(32));
    await expect.poll(async () => (await events()).slice(beforeFast).filter(({ timing }) => !!timing && timing.periodUs === 0).length, {
      timeout: 10_000,
      message: '8x play did not start a zero-period epoch',
    }).toBeGreaterThan(0);
    await expect.poll(async () => (await events()).slice(beforeFast).filter(({ picture }) => !!picture).length, {
      timeout: 10_000,
    }).toBeGreaterThanOrEqual(2);
    await enginePage.evaluate(() => window.fixturePlayback.pause());
    await expect.poll(async () => (await status()).phase).toBe('paused');
    const fastEvents = (await events()).slice(beforeFast);
    const fastEpochs = new Set(fastEvents.filter(({ timing }) => !!timing && timing.periodUs === 0).map(({ timing }) => timing!.epoch));
    expect(fastEpochs.size).toBeGreaterThan(0);
    expect(fastEvents.filter(({ tracks }) => !!tracks && fastEpochs.has(tracks.epoch))).toEqual([]);

    // End-of-binding close (`ended`, with the server's up-to-4-second track drain near the live edge):
    // script a fresh walk right up to now, wait until a track is active, bind a short tail extending past now so its
    // last picture is within the 3 s settle window, and play at 4x so trailing tracks arrive after the last picture.
    const liveNow = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([walk(liveNow - 3 * SEC, liveNow + 20 * SEC)]);
    await expect.poll(async () => {
      const snapshot = (await fixture.api<{ items: { resource: { kind: string; data: { camera_id?: string } } }[] }>('GET', '/snapshot?limit=200')).value;
      return snapshot.items.some((entry) => entry.resource.kind === 'track' && entry.resource.data.camera_id === cameraId);
    }, { timeout: 15_000, message: 'active track for ended drain' }).toBe(true);
    const bindNow = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const shortRange: Range = { start_us: bindNow - 1_500_000, end_us: bindNow + 5 * SEC };
    const beforeEnded = (await events()).length;
    await enginePage.evaluate(({ cameraId, shortRange }) =>
      window.fixturePlayback.archive(cameraId, shortRange, [shortRange]), { cameraId, shortRange });
    await expect.poll(async () => (await events()).slice(beforeEnded).some(({ reply }) => reply?.type === 'accepted'), {
      timeout: 10_000,
    }).toBe(true);
    await enginePage.evaluate(() => window.fixturePlayback.play(16, 1));
    await expect.poll(async () => (await events()).slice(beforeEnded).some(({ reply }) =>
      reply?.type === 'closed' && reply.reason === 'ended'), {
      timeout: 15_000,
      message: 'recorded lane did not close as ended after draining tracks',
    }).toBe(true);
    await expect.poll(async () => (await status(1)).phase, { timeout: 10_000 }).toBe('closed');
    expect((await status(1)).error).toBe('ended');

    const endedSlice = (await events()).slice(beforeEnded);
    const closedIndex = endedSlice.findIndex(({ reply }) => reply?.type === 'closed' && reply.reason === 'ended');
    expect(closedIndex).toBeGreaterThan(0);
    const closedReply = endedSlice[closedIndex].reply as { type: 'closed'; lane: number; reason: string };
    const closedLane = closedReply.lane;
    let lastPicIndex = -1;
    for (let i = 0; i < closedIndex; i++) {
      if (endedSlice[i].picture?.lane === closedLane) lastPicIndex = i;
    }
    expect(lastPicIndex).toBeGreaterThanOrEqual(0);
    const drainWindow = endedSlice.slice(lastPicIndex + 1, closedIndex + 1);
    expect(endedSlice.filter(({ reply }) => reply?.type === 'rejected')).toEqual([]);
    expect(drainWindow.filter(({ tracks }) => tracks?.lane === closedLane).length).toBeGreaterThan(0);

    await fixture.scriptAnalysis([]);
    await checkEngineErrors('ArchiveEngine recorded tracks, 8x, and ended drain');
    await enginePage.close();
  });
});

test.describe('without analysis (default fixture)', () => {
  let fixture: RecorderFixture;
  let cookie: Cookie;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(1, 'h264');
    cookie = await fixture.sessionCookie();
  });

  test.afterAll(async () => { await fixture?.close(); });

  test('omits analysis.v1 from /info and never asks for tracks on live or recorded lanes', async ({ context, page }) => {
    test.setTimeout(60_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const checkErrors = await watchErrors(page);
    const media = watchMedia(page);
    let sessionInfo: Info | null = null;
    page.on('response', async (response) => {
      if (new URL(response.url()).pathname === '/v0/info' && response.status() === 200) {
        sessionInfo = await response.json() as Info;
      }
    });

    const cameraId = fixture.cameras[0].id;
    await page.goto(fixture.origin + '/');
    await expect.poll(() => sessionInfo, { timeout: 10_000 }).not.toBeNull();
    expect(sessionInfo!.capabilities).not.toContain('analysis.v1');
    await expect.poll(async () => ((await gridReadout(page)) ?? {})[cameraId]?.stats?.drawn ?? 0, {
      timeout: 25_000,
    }).toBeGreaterThanOrEqual(3);

    await page.goto(`${fixture.origin}/camera/${cameraId}`);
    await expect.poll(async () => (await cameraReadout(page))?.stats?.drawn ?? 0, {
      timeout: 20_000,
    }).toBeGreaterThanOrEqual(3);

    const liveSubs = media.subscriptions();
    expect(liveSubs.length).toBeGreaterThanOrEqual(2);
    expect(liveSubs.every((sub) => !sub.tracks)).toBe(true);

    // Recorded lane via ArchiveEngine also sends tracks: false when analysis.v1 is absent.
    let interval: Range | undefined;
    await expect.poll(async () => {
      interval = (await coverageFor(fixture, cameraId, 'sub')).find((item) => item.end_us - item.start_us >= 2 * SEC);
      return !!interval;
    }, { timeout: 20_000 }).toBe(true);
    const enginePage = await context.newPage();
    const checkEngineErrors = await watchErrors(enginePage);
    await openDriver(enginePage, fixture);
    await enginePage.evaluate(({ cameraId, interval }) =>
      window.fixturePlayback.archive(cameraId, interval, [interval]), { cameraId, interval: interval! });
    await expect.poll(async () => (await enginePage.evaluate(() => window.fixturePlayback.events()))
      .some(({ reply }) => reply?.type === 'accepted'), { timeout: 10_000 }).toBe(true);
    const archiveInitial = (await enginePage.evaluate(() => window.fixturePlayback.events()))
      .flatMap(({ initial }) => initial ?? []);
    expect(archiveInitial.length).toBeGreaterThan(0);
    expect(archiveInitial.every((lane) => !lane.tracks)).toBe(true);

    await checkErrors('default fixture without analysis');
    await checkEngineErrors('default fixture ArchiveEngine without analysis');
    await enginePage.close();
  });
});
