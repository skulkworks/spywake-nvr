import { spawn, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera, Lane, MediaCommand, Page_for_Range, ReadSetting } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, root, until, useLoopbackApp } from './fixture';

// Playback and live behaviour when a camera's main stream has long or irregular keyframe gaps.
// Against a loopback fixture server and loopback fakecam processes; every context goes through useLoopbackApp before
// its first page, so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches any picture of a
// camera: every assertion reads DOM attributes, text, the timeline/playback readout, live stats and the media census.

const S = 1_000_000;

type LaneCensus = { purpose: 'live' | 'archive'; camera: string; stream: 'main' | 'sub'; kind: 'live' | 'recorded' };
type Census = { lanes: LaneCensus[]; decoders: number };
type TimelineReadout = {
  earliestUs: number | null;
  serverNowUs: number;
  live: boolean;
  daysLoaded: number;
  runsInView: number;
  inFlight: number;
  status: string;
  nowUs: number;
  playback: {
    kind: string;
    pictureUs: number | null;
    playheadUs: number | null;
    recordedShown: boolean;
    error: string;
  };
  census: Census | null;
};
type PictureReadout = {
  cameraId: string;
  started: boolean;
  paused: boolean;
  pictured: boolean;
  arriving: boolean;
  stream: string | null;
  stats: LiveStats | null;
};
type PlayStartCapture = { seekPlayheadUs: number | null; firstPictureUs: number | null };
type TestWindow = Window & {
  swCameraTimeline?: () => TimelineReadout;
  swCameraPicture?: () => PictureReadout;
  swMediaCensus?: () => Census | null;
  __cspViolations?: string[];
  __swPlayStart?: PlayStartCapture;
  __swPlayStartObs?: MutationObserver;
  __swStates?: string[];
  __swStatesObs?: MutationObserver;
};

type FakeCamera = {
  endpoints: { main: string; sub: string };
  stop: () => Promise<void>;
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const timelineReadout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const pictureReadout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraPicture?.() ?? null));
const lanesOf = (census: Census | null, camera: string) =>
  (census?.lanes ?? []).filter((lane) => lane.camera === camera).map((lane) => `${lane.purpose} ${lane.stream} ${lane.kind}`).sort();

function watchArchivePlay(page: Page, camera: string) {
  const streams: string[] = [];
  page.on('websocket', (socket) => {
    const url = new URL(socket.url());
    if (url.pathname !== '/v0/media' || url.searchParams.get('purpose') !== 'archive') return;
    const initial = url.searchParams.get('initial');
    let lanes: Lane[] = initial ? (JSON.parse(initial) as { lanes: Lane[] }).lanes : [];
    socket.on('framesent', ({ payload }) => {
      if (typeof payload !== 'string') return;
      const message = JSON.parse(payload) as MediaCommand;
      if (message.type === 'subscribe') lanes = message.lanes;
      if (message.type === 'playback' && message.action.op === 'play') {
        const lane = lanes.find((lane) => lane.lane === message.lane && lane.camera_id === camera);
        if (lane) streams.push(lane.stream);
      }
    });
  });
  return streams;
}

async function stopChild(child: ChildProcess) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  const ended = once(child, 'exit');
  child.kill('SIGTERM');
  const timer = setTimeout(() => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
  }, 5_000);
  try { await ended; } finally { clearTimeout(timer); }
}

async function startFakecam(extraArgs: string[]): Promise<FakeCamera> {
  const child = spawn(
    'nice',
    ['-n', '15', 'python3', '-B', join(root, 'tools/fakecam/camera.py'), '--rtsp-auth', 'none', ...extraArgs],
    {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, FAKECAM_USERNAME: 'fixture', FAKECAM_PASSWORD: 'fixture-secret' },
    },
  );
  let output = '';
  let stderr = '';
  child.stdout.on('data', (chunk) => { output += String(chunk); });
  child.stderr.on('data', (chunk) => { stderr = (stderr + String(chunk)).slice(-4_000); });
  try {
    const { rtsp } = await until(async () => {
      if (!child.pid || child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`Fakecam exited early: ${stderr}`);
      }
      if (output.includes('\n')) return JSON.parse(output.split('\n')[0]) as { rtsp: number };
      return undefined;
    }, 15_000, 'Timed out waiting for fakecam to start.');
    const base = `rtsp://127.0.0.1:${rtsp}/cam/realmonitor?channel=1`;
    return {
      endpoints: { main: `${base}&subtype=0`, sub: `${base}&subtype=1` },
      stop: () => stopChild(child),
    };
  } catch (error) {
    await stopChild(child);
    throw error;
  }
}

async function serverNowUs(fixture: RecorderFixture): Promise<number> {
  return (await fixture.api<Info>('GET', '/info')).value.now_us;
}

async function streamCoverage(fixture: RecorderFixture, cameraId: string, stream: 'main' | 'sub', startUs: number, endUs: number) {
  const res = await fixture.api<Page_for_Range>(
    'GET',
    `/cameras/${cameraId}/coverage?stream=${stream}&start_us=${startUs}&end_us=${endUs}&limit=50`,
  );
  return res.value.items;
}

async function setCameraStreamModes(
  fixture: RecorderFixture,
  cameraId: string,
  mainMode: 'continuous' | 'off',
  subMode: 'continuous' | 'off',
  rolls?: { preUs: number; postUs: number },
) {
  const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${cameraId}`);
  const keep = (list: readonly ReadSetting[], mode: 'continuous' | 'off', withRolls: boolean) => {
    const base = list.filter((s) => s.key !== 'mode' && (!withRolls || (s.key !== 'pre_roll_us' && s.key !== 'post_roll_us')));
    const out = [...base, { key: 'mode', value: mode }];
    if (withRolls && rolls) {
      out.push({ key: 'pre_roll_us', value: rolls.preUs }, { key: 'post_roll_us', value: rolls.postUs });
    }
    return out;
  };
  await fixture.api('PUT', `/cameras/${cameraId}`, {
    ...current.value.value,
    settings: {
      main: keep(current.value.value.settings.main, mainMode, true),
      sub: keep(current.value.value.settings.sub, subMode, false),
    },
  }, { 'If-Match': current.etag ?? '' });
}

async function listClosedIncidents(fixture: RecorderFixture, cameraId: string): Promise<IncidentItem[]> {
  const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${cameraId}&kinds=object&order=desc&limit=50`);
  return res.value.items.filter((item) => item.end_us != null);
}

function walk(fromUs: number, toUs: number) {
  return {
    from_us: fromUs,
    to_us: toUs,
    from: [0.15, 0.35, 0.14, 0.3] as [number, number, number, number],
    to: [0.7, 0.35, 0.14, 0.3] as [number, number, number, number],
  };
}

async function watch(page: Page) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

async function drawing(page: Page, count = 3) {
  await expect.poll(async () => (await pictureReadout(page))?.stats?.drawn ?? 0, { timeout: 30_000 }).toBeGreaterThanOrEqual(count);
}

async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await timelineReadout(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
}

async function armPlayStartCapture(page: Page) {
  await page.evaluate(() => {
    const w = window as TestWindow;
    w.__swPlayStartObs?.disconnect();
    const el = document.querySelector('[data-camera-screen]')!;
    const cap: PlayStartCapture = { seekPlayheadUs: null, firstPictureUs: null };
    w.__swPlayStart = cap;
    let sawSeeking = el.getAttribute('data-playback') === 'seeking';
    const record = () => {
      const pb = el.getAttribute('data-playback');
      if (pb === 'seeking') {
        sawSeeking = true;
        const ph = Number(el.getAttribute('data-playhead-us'));
        if (Number.isFinite(ph)) cap.seekPlayheadUs = ph;
      } else if (sawSeeking && pb === 'playing' && cap.firstPictureUs === null) {
        const pic = Number(el.getAttribute('data-picture-us'));
        if (Number.isFinite(pic)) cap.firstPictureUs = pic;
      }
    };
    const obs = new MutationObserver(record);
    obs.observe(el, { attributes: true, attributeFilter: ['data-playback', 'data-playhead-us', 'data-picture-us'] });
    w.__swPlayStartObs = obs;
  });
}

async function readPlayStartCapture(page: Page): Promise<PlayStartCapture> {
  return page.evaluate(() => {
    const w = window as TestWindow;
    w.__swPlayStartObs?.disconnect();
    return w.__swPlayStart ?? { seekPlayheadUs: null, firstPictureUs: null };
  });
}

test.describe('Recorded clips with long keyframe gaps, late 4K and no-4K segments', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camLongSource: FakeCamera;
  let camFastSource: FakeCamera;
  let camLoneSource: FakeCamera;
  let longCamId = '';
  let lateCamId = '';
  let noMainCamId = '';
  let loneCamId = '';
  let loneMainCoverage: Page_for_Range['items'];
  let loneEvent: IncidentItem;
  let longEvent!: IncidentItem;
  let lateEvent!: IncidentItem;
  let noMainEvent!: IncidentItem;
  let longMainStartUs = 0;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(0, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    const bootUs = await serverNowUs(fixture);

    // 16 s first GOP (320 frames at 20 fps), then 8 s GOP: an event at +8.2 s has > 160 preroll frames (> 128
    // interactive decode_limit) and > 8 s preroll span, with the next keyframe ~8 s later at +16 s.
    camLongSource = await startFakecam(['--main-size', '640x360', '--main-fps', '20', '--main-gop', '160', '--main-key-gaps', '2,1']);
    camFastSource = await startFakecam(['--main-size', '640x360', '--main-fps', '10', '--main-gop', '5']);

    camLoneSource = await startFakecam(['--main-picture-limit', '1']);
    const camLone = await fixture.addCamera('Old main key', { main: camLoneSource.endpoints.main, sub: camFastSource.endpoints.sub });
    loneCamId = camLone.id;
    loneMainCoverage = await until(async () => {
      const cov = await streamCoverage(fixture, loneCamId, 'main', bootUs, (await serverNowUs(fixture)) + S);
      return cov.length ? cov : undefined;
    }, 10_000, 'The lone main key did not record.');
    await setCameraStreamModes(fixture, loneCamId, 'off', 'continuous', { preUs: 0, postUs: 2 * S });
    await camLoneSource.stop();

    const camLate = await fixture.addCamera('Late 4K', camFastSource.endpoints, 'continuous', 'continuous');
    const camNoMain = await fixture.addCamera('No 4K clip', camFastSource.endpoints, 'continuous', 'continuous');
    lateCamId = camLate.id;
    noMainCamId = camNoMain.id;

    // Zero pre-roll and 2 s post-roll so each scripted event starts right at the requested second and closes quickly.
    await Promise.all([
      setCameraStreamModes(fixture, lateCamId, 'continuous', 'continuous', { preUs: 0, postUs: 2 * S }),
      setCameraStreamModes(fixture, noMainCamId, 'continuous', 'continuous', { preUs: 0, postUs: 2 * S }),
    ]);

    // Wait for initial main footage on Late 4K and No 4K clip so both have main footage before the upcoming event.
    await until(async () => {
      const now = await serverNowUs(fixture);
      const [lateCov, noMainCov] = await Promise.all([
        streamCoverage(fixture, lateCamId, 'main', bootUs - 10 * S, now + 10 * S),
        streamCoverage(fixture, noMainCamId, 'main', bootUs - 10 * S, now + 10 * S),
      ]);
      return lateCov.length && noMainCov.length ? true : undefined;
    }, 20_000, 'Initial main footage did not appear for Late 4K and No 4K clip.');

    // Pause main recording on Late 4K and No 4K clip while keeping sub continuous. Day-level GET /coverage uses
    // resolution_us = 86_400 s / 2048 (~42.2 s), so wait > 45 s past their last main end before scripting the event
    // so loaded coverage keeps the gap separate instead of joining the pre- and post-event runs.
    await Promise.all([
      setCameraStreamModes(fixture, lateCamId, 'off', 'continuous', { preUs: 0, postUs: 2 * S }),
      setCameraStreamModes(fixture, noMainCamId, 'off', 'continuous', { preUs: 0, postUs: 2 * S }),
    ]);
    await delay(2_000);
    const pausedEndUs = await until(async () => {
      const now = await serverNowUs(fixture);
      const [lateCov, noMainCov] = await Promise.all([
        streamCoverage(fixture, lateCamId, 'main', bootUs - 10 * S, now + 10 * S),
        streamCoverage(fixture, noMainCamId, 'main', bootUs - 10 * S, now + 10 * S),
      ]);
      if (!lateCov.length || !noMainCov.length) return undefined;
      return Math.max(lateCov[lateCov.length - 1].end_us, noMainCov[noMainCov.length - 1].end_us);
    }, 10_000, 'Initial main runs did not finish for Late 4K and No 4K clip.');
    await until(async () => ((await serverNowUs(fixture)) >= pausedEndUs + 45 * S ? true : undefined), 60_000);

    // Add Long GOP right before scripting so its first 16 s GOP spans evStart cleanly.
    const camLong = await fixture.addCamera('Long GOP', camLongSource.endpoints, 'continuous', 'continuous');
    longCamId = camLong.id;
    await setCameraStreamModes(fixture, longCamId, 'continuous', 'continuous', { preUs: 0, postUs: 2 * S });
    longMainStartUs = await until(async () => {
      const now = await serverNowUs(fixture);
      const longCov = await streamCoverage(fixture, longCamId, 'main', bootUs - 10 * S, now + 10 * S);
      return longCov.length ? longCov[0].start_us : undefined;
    }, 20_000, 'Initial main footage did not appear for Long GOP.');

    // Script one walking-person event at [t0 + 8.3 s, t0 + 12.8 s] (+ 2 s post-roll -> ends ~t0 + 14.8 s).
    const evStart = longMainStartUs + 8_300_000;
    const evEnd = longMainStartUs + 12_800_000;
    await fixture.scriptAnalysis([walk(evStart, evEnd)]);

    // Wait until ~4.0 s after evStart (well past the 1 s late-main threshold even with detection cadence) then turn
    // Late 4K's main back on so main starts > 2 s late during the clip and brackets it.
    await until(async () => ((await serverNowUs(fixture)) >= evStart + 4_000_000 ? true : undefined), 30_000);
    await setCameraStreamModes(fixture, lateCamId, 'continuous', 'continuous', { preUs: 0, postUs: 2 * S });

    // Wait until each incident closes.
    await until(async () => {
      const [longItems, lateItems, noMainItems, loneItems] = await Promise.all([
        listClosedIncidents(fixture, longCamId),
        listClosedIncidents(fixture, lateCamId),
        listClosedIncidents(fixture, noMainCamId),
        listClosedIncidents(fixture, loneCamId),
      ]);
      if (!longItems.length || !lateItems.length || !noMainItems.length || !loneItems.length) return undefined;
      longEvent = longItems[0];
      lateEvent = lateItems[0];
      noMainEvent = noMainItems[0];
      loneEvent = loneItems[0];
      return true;
    }, 45_000, 'Scripted incidents did not close on all cameras.');

    // Wait briefly past No 4K clip's event end before turning its main recording back on, so main brackets the event
    // cleanly with nothing during the clip itself.
    await until(async () => ((await serverNowUs(fixture)) >= (noMainEvent.end_us ?? noMainEvent.start_us) + 1_000_000 ? true : undefined), 20_000);
    await setCameraStreamModes(fixture, noMainCamId, 'continuous', 'continuous', { preUs: 0, postUs: 2 * S });

    // Wait until Long GOP main footage reaches past its second keyframe (+17 s) and Late 4K / No 4K clip have post-event main.
    await until(async () => {
      const now = await serverNowUs(fixture);
      const [longCov, lateCov, noMainCov] = await Promise.all([
        streamCoverage(fixture, longCamId, 'main', bootUs - 10 * S, now + 10 * S),
        streamCoverage(fixture, lateCamId, 'main', bootUs - 10 * S, now + 10 * S),
        streamCoverage(fixture, noMainCamId, 'main', bootUs - 10 * S, now + 10 * S),
      ]);
      const longEnd = longCov.length ? longCov[longCov.length - 1].end_us : 0;
      const lateHasLateMain = lateCov.some((r) => r.start_us > lateEvent.start_us + 1_500_000);
      const noMainHasAfter = noMainCov.some((r) => r.start_us > (noMainEvent.end_us ?? noMainEvent.start_us));
      return longEnd >= longMainStartUs + 17 * S && lateHasLateMain && noMainHasAfter ? true : undefined;
    }, 30_000, 'Expected post-event main coverage did not commit.');

    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]).catch(() => {});
    await Promise.allSettled([
      camLongSource?.stop(),
      camFastSource?.stop(),
      camLoneSource?.stop(),
      fixture?.close(),
    ]);
  });

  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
  }

  test('measures where a clip starts when the preceding keyframe is 8 s earlier and the next is 8 s later', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const streams = watchArchivePlay(page, longCamId);
    await page.goto(`${fixture.origin}/camera/${longCamId}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    const row = page.locator(`[data-event-row="${longEvent.id}"]`);
    await expect(row).toBeVisible({ timeout: 15_000 });
    await armPlayStartCapture(page);
    await row.click();

    // Wait for playback to start on main (snapping forward to the next keyframe can land near now and move straight
    // through following to live).
    await expect(screen(page)).toHaveAttribute('data-playback', /^(playing|following|live)$/, { timeout: 15_000 });
    await expect.poll(async () => (await readPlayStartCapture(page)).firstPictureUs, { timeout: 15_000 }).not.toBeNull();
    const start = await readPlayStartCapture(page);
    console.log(
      `${test.info().project.name} exact-start measurement: asked=${longEvent.start_us} firstPictureUs=${start.firstPictureUs} `
      + `deltaUs=${start.firstPictureUs! - longEvent.start_us} mainStartUs=${longMainStartUs}`,
    );
    await expect.poll(() => streams, { timeout: 5_000 }).toEqual(['main']);
    await policy('Long GOP clip measurement');
  });

  test('starts on SD from coverage for a clip when main starts more than 1 s after the clip start', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const streams = watchArchivePlay(page, lateCamId);
    await page.goto(`${fixture.origin}/camera/${lateCamId}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    const row = page.locator(`[data-event-row="${lateEvent.id}"]`);
    await expect(row).toBeVisible({ timeout: 15_000 });
    await armPlayStartCapture(page);
    await row.click();

    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    expect(streams).toEqual(['sub']);
    const start = await readPlayStartCapture(page);
    expect(start.firstPictureUs).not.toBeNull();
    // Must start near the event's start in SD instead of jumping > 3 s forward to where main began.
    expect(start.firstPictureUs!).toBeGreaterThanOrEqual(lateEvent.start_us - 400_000);
    expect(start.firstPictureUs!).toBeLessThan(lateEvent.start_us + 1_500_000);

    const t0 = await timelineReadout(page);
    expect(lanesOf(t0.census, lateCamId)).toContain('archive sub recorded');
    expect(lanesOf(t0.census, lateCamId)).not.toContain('archive main recorded');
    const p0 = t0.playback.pictureUs!;
    await expect.poll(async () => (await timelineReadout(page)).playback.pictureUs! - p0, { timeout: 8_000 }).toBeGreaterThan(1_000_000);
    await policy('Late 4K clip plays SD');
  });

  test('starts on SD from coverage for a clip with sub footage and no main footage during the clip', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const streams = watchArchivePlay(page, noMainCamId);
    await page.goto(`${fixture.origin}/camera/${noMainCamId}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    const row = page.locator(`[data-event-row="${noMainEvent.id}"]`);
    await expect(row).toBeVisible({ timeout: 15_000 });
    await armPlayStartCapture(page);
    await row.click();

    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    expect(streams).toEqual(['sub']);
    const start = await readPlayStartCapture(page);
    expect(start.firstPictureUs).not.toBeNull();
    expect(start.firstPictureUs!).toBeGreaterThanOrEqual(noMainEvent.start_us - 400_000);
    expect(start.firstPictureUs!).toBeLessThan(noMainEvent.start_us + 1_500_000);

    const t0 = await timelineReadout(page);
    expect(lanesOf(t0.census, noMainCamId)).toContain('archive sub recorded');
    expect(lanesOf(t0.census, noMainCamId)).not.toContain('archive main recorded');
    const p0 = t0.playback.pictureUs!;
    await expect.poll(async () => (await timelineReadout(page)).playback.pictureUs! - p0, { timeout: 8_000 }).toBeGreaterThan(1_000_000);
    await policy('No-4K clip plays SD');
  });

  test('starts on SD from coverage when the only main footage is an old key', async ({ context, page }) => {
    const actualMain = await streamCoverage(fixture, loneCamId, 'main', loneMainCoverage[0].start_us, (await serverNowUs(fixture)) + S);
    expect(actualMain).toEqual(loneMainCoverage);
    expect(actualMain).toHaveLength(1);
    expect(actualMain[0].end_us - actualMain[0].start_us).toBeLessThan(S);
    expect(actualMain[0].end_us).toBeLessThan(loneEvent.start_us);

    await open(context, page);
    const policy = await watch(page);
    const streams = watchArchivePlay(page, loneCamId);
    await page.goto(`${fixture.origin}/camera/${loneCamId}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    const row = page.locator(`[data-event-row="${loneEvent.id}"]`);
    await expect(row).toBeVisible({ timeout: 15_000 });
    await row.click();

    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    expect(streams).toEqual(['sub']);
    const t = await timelineReadout(page);
    expect(lanesOf(t.census, loneCamId).filter((lane) => lane.startsWith('archive'))).toEqual(['archive sub recorded']);
    expect(t.playback.pictureUs).toBeGreaterThanOrEqual(loneEvent.start_us);
    expect(t.playback.pictureUs).toBeLessThan(loneEvent.start_us + 1_500_000);
    await policy('Old main key starts on SD from coverage');
  });
});

test.describe('Live view waiting for a main keyframe', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camLiveSource: FakeCamera;
  let liveCamId = '';
  let liveMainStartUs = 0;
  let subGateDir: string;
  let subStartFile: string;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(0, 'h264');
    admin = await fixture.sessionCookie();
    const bootUs = await serverNowUs(fixture);

    // 16 s first GOP at 60 fps (960 frames) -> live ring truncates at 512 frames (~8.53 s), leaving ~7.5 s where new
    // main subscribers get a retained keyframe (`still: true`) and wait for keyframe 1 at +16 s; then a 2 s GOP.
    subGateDir = await mkdtemp(join(root, 'web/.cache/lg1a-sub-'));
    subStartFile = join(subGateDir, 'start');
    camLiveSource = await startFakecam([
      '--main-size', '640x360', '--main-fps', '60', '--main-gop', '60', '--main-key-gaps', '16,2',
      '--sub-start-file', subStartFile,
    ]);
    const cam = await fixture.addCamera('Long Live GOP', camLiveSource.endpoints, 'continuous', 'continuous');
    liveCamId = cam.id;

    liveMainStartUs = await until(async () => {
      const now = await serverNowUs(fixture);
      const cov = await streamCoverage(fixture, liveCamId, 'main', bootUs - 10 * S, now + 10 * S);
      return cov.length ? cov[0].start_us : undefined;
    }, 20_000, 'Main footage did not start for Long Live GOP.');
  });

  test.afterAll(async () => {
    await Promise.allSettled([
      camLiveSource?.stop(),
      fixture?.close(),
      subGateDir && rm(subGateDir, { recursive: true, force: true }),
    ]);
  });

  test('bridges with SD while waiting for main keyframe, never shows Waiting for pictures, cuts over to main, and returns to main after recorded playback', async ({ context, page }) => {
    test.setTimeout(90_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);

    // Wait until we are inside a truncated keyframe wait window: [9.0 s, 11.5 s] mod 18.0 s from keyframe 0.
    await until(async () => {
      const now = await serverNowUs(fixture);
      const phaseUs = (now - liveMainStartUs) % (18 * S);
      return phaseUs >= 9_000_000 && phaseUs <= 11_500_000 ? true : undefined;
    }, 25_000, 'Timed out waiting for truncated live keyframe gap.');

    // Record every `data-state` seen on `[data-camera-screen]` so we prove `stopped` ("Waiting for pictures") never appears.
    await page.addInitScript(() => {
      const w = window as TestWindow;
      w.__swStates = [];
      const attach = () => {
        const el = document.querySelector('[data-camera-screen]');
        if (!el || w.__swStatesObs) return;
        const push = () => {
          const s = el.getAttribute('data-state');
          if (s && w.__swStates![w.__swStates!.length - 1] !== s) w.__swStates!.push(s);
        };
        push();
        const obs = new MutationObserver(push);
        obs.observe(el, { attributes: true, attributeFilter: ['data-state'] });
        w.__swStatesObs = obs;
      };
      new MutationObserver(attach).observe(document, { childList: true, subtree: true });
    });

    await page.goto(`${fixture.origin}/camera/${liveCamId}?panel=1`);

    // Main already held its retained picture while sub was still starting. Sub becoming live must re-arm the bridge.
    await expect.poll(async () => {
      const p = await pictureReadout(page);
      return { waiting: p?.stats?.waitingForKey, profile: p?.stats?.profile, drawn: p?.stats?.drawn };
    }, { timeout: 4_000 }).toEqual({ waiting: true, profile: 'main', drawn: 1 });
    expect(lanesOf((await timelineReadout(page)).census, liveCamId)).toEqual(['live main live']);
    await writeFile(subStartFile, '');

    // 1. While main waits for its next natural keyframe, the view bridges with SD and keeps both live lanes open.
    await expect.poll(async () => {
      const p = await pictureReadout(page);
      const t = await timelineReadout(page);
      const lanes = lanesOf(t?.census ?? null, liveCamId);
      return {
        profile: p?.stats?.profile ?? null,
        arriving: p?.arriving ?? false,
        drawn: (p?.stats?.drawn ?? 0) >= 3,
        stepDowns: p?.stats?.stepDowns ?? -1,
        note: p?.stats?.note ?? null,
        bothLanes: lanes.includes('live main live') && lanes.includes('live sub live'),
      };
    }, { timeout: 10_000, message: 'Expected SD bridge while main waits for its keyframe' }).toEqual({
      profile: 'sub',
      arriving: true,
      drawn: true,
      stepDowns: 0,
      note: null,
      bothLanes: true,
    });
    await expect(page.getByText('Waiting for pictures')).toHaveCount(0);

    // 2. When main's next keyframe arrives, the view cuts over cleanly to main and closes the temporary sub bridge.
    await expect.poll(async () => {
      const p = await pictureReadout(page);
      const t = await timelineReadout(page);
      const lanes = lanesOf(t?.census ?? null, liveCamId);
      return {
        profile: p?.stats?.profile ?? null,
        arriving: p?.arriving ?? false,
        stepDowns: p?.stats?.stepDowns ?? -1,
        note: p?.stats?.note ?? null,
        mainOnly: lanes.includes('live main live') && !lanes.includes('live sub live'),
      };
    }, { timeout: 15_000, message: 'Expected cutover to main on next keyframe' }).toEqual({
      profile: 'main',
      arriving: true,
      stepDowns: 0,
      note: null,
      mainOnly: true,
    });

    // Confirm main is actively drawing live pictures.
    const drawnOnMain = (await pictureReadout(page))!.stats!.drawn;
    await expect.poll(async () => (await pictureReadout(page))!.stats!.drawn - drawnOnMain, { timeout: 6_000 }).toBeGreaterThanOrEqual(5);

    // 3. Leave live for recorded playback (Space pauses 1.5 s back), then return to live with Go live -> returns to main.
    await covered(page);
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded', { timeout: 10_000 });
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await delay(400);

    await page.keyboard.press('g');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 10_000 });
    await expect.poll(async () => {
      const p = await pictureReadout(page);
      return {
        profile: p?.stats?.profile ?? null,
        arriving: p?.arriving ?? false,
        stepDowns: p?.stats?.stepDowns ?? -1,
        note: p?.stats?.note ?? null,
      };
    }, { timeout: 20_000, message: 'Expected return to live on main' }).toEqual({
      profile: 'main',
      arriving: true,
      stepDowns: 0,
      note: null,
    });

    // Never entered `stopped` ("Waiting for pictures") at any point during the run.
    const observedStates = await page.evaluate(() => (window as TestWindow).__swStates ?? []);
    expect(observedStates.length).toBeGreaterThan(0);
    expect(observedStates).not.toContain('stopped');
    await policy('Live view with long keyframe gap');
  });
});
