import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Camera screen events list, track marks, unified picking, arrow keys, new-event pill and Go live badge,
// against a loopback fixture server with simulated cameras. Every context goes through useLoopbackApp before its first
// page, and every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing
// here saves, opens or attaches any screenshot, video or picture of a camera: assertions read DOM geometry,
// accessible names, text, attributes, the page's timeline/playback readout, and pixels of the dock's timeline track
// canvas only (drawn data, never the picture).

const S = 1_000_000;
/** One frame interval of the fixture's 20 fps main stream (`camsim.py`: main profile is 20 fps -> 50 ms). */
const MAIN_FRAME_US = 50_000;

/** A seek returns the sample covering `startUs` (`docs/api.md`): `startUs - one frame < picture <= startUs`. */
function expectCoveringFrame(pictureUs: number, startUs: number) {
  expect(pictureUs).toBeGreaterThan(startUs - MAIN_FRAME_US);
  expect(pictureUs).toBeLessThanOrEqual(startUs);
}

type PlayStartCapture = {
  seekPlayheadUs: number | null;
  firstPictureUs: number | null;
};

/**
 * Watches `[data-camera-screen]` attributes so the test captures the exact `data-playhead-us` requested during
 * `seeking` and the exact `data-picture-us` shown on the instant `data-playback` transitions to `playing` (before
 * Playwright polling lets playback advance).
 */
async function armPlayStartCapture(page: Page) {
  await page.evaluate(() => {
    const w = window as Window & { __swPlayStart?: PlayStartCapture; __swPlayStartObs?: MutationObserver };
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
    const w = window as Window & { __swPlayStart?: PlayStartCapture; __swPlayStartObs?: MutationObserver };
    w.__swPlayStartObs?.disconnect();
    return w.__swPlayStart ?? { seekPlayheadUs: null, firstPictureUs: null };
  });
}

/**
 * Counts pixels matching orange (`--sw-person` / `--sw-accent`, #FF7400 = 255,116,0) inside a CSS-pixel box on the
 * dock's timeline track canvas only (drawn marks and brackets, never any camera picture).
 */
async function countTrackCopperPixels(
  page: Page,
  box: { x1: number; x2: number; y1: number; y2: number },
): Promise<number> {
  return page.locator('[data-dock] .sw-track canvas').evaluate((canvas: HTMLCanvasElement, b) => {
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0 || canvas.width === 0 || canvas.height === 0) return 0;
    const dprX = canvas.width / rect.width;
    const dprY = canvas.height / rect.height;
    const sx = Math.max(0, Math.floor(b.x1 * dprX));
    const sy = Math.max(0, Math.floor(b.y1 * dprY));
    const ex = Math.min(canvas.width, Math.ceil(b.x2 * dprX));
    const ey = Math.min(canvas.height, Math.ceil(b.y2 * dprY));
    if (ex <= sx || ey <= sy) return 0;
    const data = canvas.getContext('2d')!.getImageData(sx, sy, ex - sx, ey - sy).data;
    let count = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (data[i + 3] >= 200 && Math.abs(data[i] - 255) <= 12 && Math.abs(data[i + 1] - 116) <= 12 && Math.abs(data[i + 2] - 0) <= 12) {
        count++;
      }
    }
    return count;
  }, box);
}

async function countTrackLeftObjectPixels(
  page: Page,
  box: { x1: number; x2: number; y1: number; y2: number },
): Promise<number> {
  return page.locator('[data-dock] .sw-track canvas').evaluate((canvas: HTMLCanvasElement, b) => {
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0 || canvas.width === 0 || canvas.height === 0) return 0;
    const dprX = canvas.width / rect.width;
    const dprY = canvas.height / rect.height;
    const sx = Math.max(0, Math.floor(b.x1 * dprX));
    const sy = Math.max(0, Math.floor(b.y1 * dprY));
    const ex = Math.min(canvas.width, Math.ceil(b.x2 * dprX));
    const ey = Math.min(canvas.height, Math.ceil(b.y2 * dprY));
    if (ex <= sx || ey <= sy) return 0;
    const data = canvas.getContext('2d')!.getImageData(sx, sy, ex - sx, ey - sy).data;
    let count = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (data[i + 3] >= 200 && Math.abs(data[i] - 176) <= 12 && Math.abs(data[i + 1] - 124) <= 12 && Math.abs(data[i + 2] - 198) <= 12) {
        count++;
      }
    }
    return count;
  }, box);
}

type Readout = {
  earliestUs: number | null;
  serverNowUs: number;
  live: boolean;
  daysLoaded: number;
  runsInView: number;
  inFlight: number;
  status: string;
  view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number };
  nowUs: number;
  playback: {
    kind: string;
    pictureUs: number | null;
    playheadUs: number | null;
    recordedShown: boolean;
    error: string;
  };
  events: {
    available: boolean;
    trackEvents: number;
    selectedEventId: string | null;
    listRows: number;
    newEventCount: number;
    goLiveCount: number;
  };
};

type TestWindow = Window & {
  swCameraTimeline?: () => Readout;
  swCameraTimelineCounters?: { loadersMade: number; loadersDisposed: number; timersAlive: number; screenTimersAlive: number };
  swCameraPicture?: () => { stats: { drawn: number } | null };
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
  __cspViolations?: string[];
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;

async function probeRegion(page: Page, incidentId: string, lane: 'live' | 'recorded' = 'recorded') {
  const probe = await page.evaluate((which) => (window as TestWindow).swCameraProbe?.(which) ?? null, lane);
  if (!probe || !probe.reference) return null;
  const box = probe.boxes.find((entry) => entry.identity === `region:${incidentId}`);
  return box ? { probe, box } : null;
}

async function drawing(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
}

async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await readout(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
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

function walk(fromUs: number, toUs: number) {
  return {
    from_us: fromUs,
    to_us: toUs,
    from: [0.15, 0.35, 0.14, 0.3] as [number, number, number, number],
    to: [0.7, 0.35, 0.14, 0.3] as [number, number, number, number],
  };
}

async function listObjectIncidents(fixture: RecorderFixture, cameraId: string): Promise<IncidentItem[]> {
  const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${cameraId}&kinds=object&order=desc&limit=50`);
  return res.value.items;
}

test.describe('Without analysis.v1: camera screen stays unchanged with no events list or incident requests', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(1, 'h264');
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('has no events list, zero-size events region, and sends no incident requests', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    const incidentRequests: string[] = [];
    page.on('request', (req) => { if (req.url().includes('/v0/incidents')) incidentRequests.push(req.url()); });

    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);
    await expect(screen(page)).toHaveAttribute('data-has-events', 'false');
    await expect(page.locator('[data-events-list]')).toHaveCount(0);

    const geom = await page.evaluate(() => {
      const stage = document.querySelector('[data-camera-screen] .stage')!.getBoundingClientRect();
      const events = document.querySelector('[data-events]')!.getBoundingClientRect();
      return { stageW: stage.width, eventsW: events.width, eventsH: events.height };
    });
    expect(geom.stageW).toBe(1440);
    expect(geom.eventsW).toBe(0);
    expect(incidentRequests).toEqual([]);
    expect((await readout(page)).events.available).toBe(false);
    // No event marks painted in the track well without analysis.
    expect(await countTrackCopperPixels(page, { x1: 0, x2: 1440, y1: 18, y2: 56 })).toBe(0);
    await policy('Camera screen without analysis');
  });
});

test.describe('With analysis.v1: camera events list, marks, picking, keys, chips, pill and Go live count', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let seeded: IncidentItem[] = [];

  test.beforeAll(async () => {
    test.setTimeout(420_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;

    // Shorten pre/post roll on the camera so scripted detections produce distinct closed incidents quickly.
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
    const settings = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S },
      { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${id}`, {
      ...current.value.value,
      settings: { main: settings, sub: current.value.value.settings.sub },
    }, { 'If-Match': current.etag ?? '' });

    // Add a full-frame zone so mirror zone names are exercised end-to-end in event headlines.
    const zoneId = randomUUID();
    await fixture.api('PUT', `/zones/${zoneId}`, {
      camera_id: id,
      name: 'Porch steps',
      polygon: [{ x: 0, y: 0 }, { x: 1, y: 0 }, { x: 1, y: 1 }, { x: 0, y: 1 }],
    }, { 'If-None-Match': '*' });

    // Script 3 distinct walking-person events separated by quiet gaps, starting after pre_roll_us of footage exists. They
    // are 68 s apart, a little over the minute that would make them one grouped row ("Grouped
    // rows"), so the list keeps three rows to pick and walk; event-groups.spec.ts covers grouped rows.
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 5 * S;
    await fixture.scriptAnalysis([
      walk(base, base + 3 * S),
      walk(base + 68 * S, base + 71 * S),
      walk(base + 136 * S, base + 139 * S),
    ]);

    await expect.poll(async () => {
      const items = await listObjectIncidents(fixture, id);
      seeded = items.filter((item) => item.end_us != null);
      return seeded.length;
    }, { timeout: 240_000, message: '3 closed fixture incidents' }).toBeGreaterThanOrEqual(3);

    // Keep the newest 3 closed incidents in newest-first order.
    seeded = (await listObjectIncidents(fixture, id)).filter((i) => i.end_us != null);
    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  test('renders events newest first in day sections with zone headlines, 360 px column on desktop, stacked on phone portrait, and absent on phone landscape', async ({ browser, context, page }) => {
    await open(context, page, { width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    await expect(screen(page)).toHaveAttribute('data-layout', 'side');
    await expect(screen(page)).toHaveAttribute('data-has-events', 'true');
    await expect(page.locator('[data-events-heading]')).toHaveText('Camera 1 · events');
    await expect(page.locator('[data-events-list] a')).toHaveCount(0);

    const rows = page.locator('[data-event-row]');
    await expect(rows).toHaveCount(seeded.length, { timeout: 15_000 });
    // Desktop side column is taller than 3 rows, so automatic paging loads all 30 days and shows the 30-day end message.
    await expect(page.locator('[data-events-end]')).toBeVisible({ timeout: 15_000 });
    const renderedIds = await rows.evaluateAll((els) => els.map((e) => e.getAttribute('data-event-row')));
    expect(renderedIds).toEqual(seeded.map((i) => i.id));

    // Day section is a level-3 heading showing Today and exact count; rows are buttons with headline, start time and duration.
    const section = page.locator('[data-day-section]').first();
    await expect(section).toHaveAttribute('role', 'heading');
    await expect(section).toHaveAttribute('aria-level', '3');
    await expect(page.locator('[data-events-list]').getByRole('heading', { level: 3 }).first()).toContainText('Today');
    await expect(section.locator('.sec-label')).toHaveText('Today');
    await expect(section.locator('.sec-count')).toHaveText(`${seeded.length} events`);
    const firstRow = rows.first();
    expect(await firstRow.evaluate((e) => e.tagName)).toBe('BUTTON');
    await expect(firstRow.locator('[data-row-headline]')).toHaveText('Person · Porch steps');
    const accessible = (await firstRow.getAttribute('aria-label')) ?? '';
    expect(accessible).toContain('Person · Porch steps');
    expect(accessible).toMatch(/\d{2}:\d{2}/);
    expect(accessible).toMatch(/\d+[sm]/);

    // Desktop side layout: 360 px column on the right, full height; 96 px thumbnail slot.
    const desktopGeom = await page.evaluate(() => {
      const stage = document.querySelector('[data-camera-screen] .stage')!.getBoundingClientRect();
      const events = document.querySelector('[data-events]')!.getBoundingClientRect();
      const thumb = document.querySelector('[data-event-row] .thumb')!.getBoundingClientRect();
      return { stageW: stage.width, eventsX: events.x, eventsW: events.width, eventsH: events.height, thumbW: thumb.width };
    });
    expect(desktopGeom.eventsW).toBe(360);
    expect(desktopGeom.eventsH).toBe(900);
    expect(desktopGeom.stageW).toBe(1080);
    expect(desktopGeom.thumbW).toBe(80);
    await policy('desktop events list');

    // Phone portrait: 16:9 picture on top, dock under it, events list filling the rest with 80 px thumbnails.
    const portraitCtx = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    try {
      await useLoopbackApp(portraitCtx, fixture.origin);
      await portraitCtx.addCookies([admin]);
      const pPage = await portraitCtx.newPage();
      const pPolicy = await watch(pPage);
      await pPage.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(pPage);
      await expect(screen(pPage)).toHaveAttribute('data-layout', 'stacked');
      await expect(screen(pPage)).toHaveAttribute('data-has-events', 'true');
      await expect(pPage.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });
      const pGeom = await pPage.evaluate(() => {
        const stage = document.querySelector('[data-camera-screen] .stage')!.getBoundingClientRect();
        const dock = document.querySelector('[data-dock]')!.getBoundingClientRect();
        const events = document.querySelector('[data-events]')!.getBoundingClientRect();
        const thumb = document.querySelector('[data-event-row] .thumb')!.getBoundingClientRect();
        return { stage, dock, events, thumbW: thumb.width };
      });
      expect(pGeom.stage.width / pGeom.stage.height).toBeCloseTo(16 / 9, 1);
      expect(pGeom.dock.y).toBeCloseTo(pGeom.stage.y + pGeom.stage.height, 0);
      expect(pGeom.events.y).toBeCloseTo(pGeom.dock.y + pGeom.dock.height, 0);
      expect(pGeom.events.y + pGeom.events.height).toBeCloseTo(844, 0);
      expect(pGeom.events.height).toBeGreaterThan(200);
      expect(pGeom.thumbW).toBe(80);
      await pPolicy('phone portrait events list');
    } finally {
      await portraitCtx.close();
    }

    // Phone landscape: floating layout, no list at all.
    const landscapeCtx = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 844, height: 390 } });
    try {
      await useLoopbackApp(landscapeCtx, fixture.origin);
      await landscapeCtx.addCookies([admin]);
      const lPage = await landscapeCtx.newPage();
      const lPolicy = await watch(lPage);
      await lPage.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(lPage);
      await expect(screen(lPage)).toHaveAttribute('data-layout', 'floating');
      await expect(screen(lPage)).toHaveAttribute('data-has-events', 'false');
      await expect(lPage.locator('[data-events-list]')).toHaveCount(0);
      await expect(lPage.locator('[data-events]')).toBeHidden();
      await lPolicy('phone landscape no list');
    } finally {
      await landscapeCtx.close();
    }
  });

  test('selecting a row plays from exact start_us, brackets its mark, second pick restarts, track mark tap selects its row, and arrow keys walk rows', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);
    await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });
    await expect.poll(async () => (await readout(page)).events.trackEvents, { timeout: 15_000 }).toBeGreaterThanOrEqual(seeded.length);

    // Zoom to 5 min so all 3 marks are clearly separated on the track.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));

    const [newest, middle, oldest] = seeded;

    // Verify all 3 person marks are actually painted on the dock track's canvas (well y = 20..50 px).
    const initialView = (await readout(page)).view;
    for (const ev of [oldest, middle, newest]) {
      const x1 = ((ev.start_us - initialView.startUs) / initialView.spanUs) * initialView.widthPx;
      const x2 = (((ev.end_us ?? ev.start_us) - initialView.startUs) / initialView.spanUs) * initialView.widthPx;
      await expect.poll(
        () => countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 20, y2: 50 }),
        { timeout: 10_000, message: `mark painted for ${ev.id}` },
      ).toBeGreaterThan(20);
    }

    // 1. Click middle row -> selects row, brackets mark, plays from middle.start_us (no padding).
    await armPlayStartCapture(page);
    await page.locator(`[data-event-row="${middle.id}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-selected-event', middle.id);
    await expect(page.locator(`[data-event-row="${middle.id}"]`)).toHaveAttribute('aria-pressed', 'true');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    const startedCap = await readPlayStartCapture(page);
    const started = await readout(page);
    expect(startedCap.seekPlayheadUs).toBe(middle.start_us);
    expect(startedCap.firstPictureUs).not.toBeNull();
    // Exact start_us: server seek(start_us) selects the sample covering start_us (docs/api.md:197),
    // so the first picture shown satisfies start_us - 50 ms < picture <= start_us (20 fps main stream).
    expectCoveringFrame(startedCap.firstPictureUs!, middle.start_us);
    expect(started.playback.pictureUs).not.toBeNull();
    expect(started.playback.pictureUs!).toBeGreaterThan(middle.start_us - MAIN_FRAME_US);
    // Selected orange bracket is painted in the 16 px track head above middle's mark.
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((middle.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((middle.end_us ?? middle.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 0, y2: 15 });
    }, { timeout: 10_000, message: 'selected bracket painted in track head for middle' }).toBeGreaterThan(5);

    // Let playback advance, then pick the same row again -> plays again from its start.
    await page.waitForTimeout(1_800);
    const advanced = (await readout(page)).playback.pictureUs!;
    expect(advanced).toBeGreaterThan(started.playback.pictureUs!);
    await armPlayStartCapture(page);
    await page.locator(`[data-event-row="${middle.id}"]`).click();
    await expect.poll(async () => {
      const r = await readout(page);
      return r.playback.kind === 'playing' && r.playback.pictureUs !== null && r.playback.pictureUs < advanced;
    }, { timeout: 15_000, message: 'second pick restarts from start_us' }).toBe(true);
    const restartedCap = await readPlayStartCapture(page);
    expect(restartedCap.seekPlayheadUs).toBe(middle.start_us);
    expect(restartedCap.firstPictureUs).not.toBeNull();
    expectCoveringFrame(restartedCap.firstPictureUs!, middle.start_us);

    // Pause during a seek so the lane lands paused on middle's exact first picture, then re-pick middle again:
    // must transition to playing (never hang in seeking on the identical picture).
    await page.evaluate((rowId) => {
      const btn = document.querySelector(`[data-event-row="${rowId}"]`) as HTMLButtonElement;
      btn.click();
      // Dispatch Space from main (not the button) while seeking so playAfterSeek toggles off and it lands paused.
      const main = document.querySelector('main[data-screen]') as HTMLElement;
      main.focus();
      main.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
    }, middle.id);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const pausedFirstUs = (await readout(page)).playback.pictureUs!;
    expectCoveringFrame(pausedFirstUs, middle.start_us);
    await armPlayStartCapture(page);
    await page.locator(`[data-event-row="${middle.id}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    const repickedCap = await readPlayStartCapture(page);
    expect(repickedCap.seekPlayheadUs).toBe(middle.start_us);
    expect(repickedCap.firstPictureUs).not.toBeNull();
    expectCoveringFrame(repickedCap.firstPictureUs!, middle.start_us);
    await expect.poll(
      async () => (await readout(page)).playback.pictureUs ?? 0,
      { timeout: 10_000, message: 're-picked paused first picture advances playback' },
    ).toBeGreaterThan(pausedFirstUs);

    // 2. Arrow keys walk rows while playing; zoom slider wins when focused.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('ArrowDown');
    await expect(screen(page)).toHaveAttribute('data-selected-event', oldest.id);
    await expect(page.locator(`[data-event-row="${oldest.id}"]`)).toHaveAttribute('aria-pressed', 'true');

    await page.keyboard.press('ArrowUp');
    await expect(screen(page)).toHaveAttribute('data-selected-event', middle.id);
    await page.keyboard.press('ArrowUp');
    await expect(screen(page)).toHaveAttribute('data-selected-event', newest.id);
    // ArrowUp at newest stays on newest.
    await page.keyboard.press('ArrowUp');
    await expect(screen(page)).toHaveAttribute('data-selected-event', newest.id);

    // Focus zoom slider: ArrowDown moves the slider, not the list selection.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('ArrowDown');
    await expect(screen(page)).toHaveAttribute('data-selected-event', newest.id);

    // 3. Tap oldest event's mark on the track -> selects its row and plays from its start.
    const viewNow = (await readout(page)).view;
    const trackBox = (await page.locator('[data-camera-dock] .sw-gestures').boundingBox())!;
    const markCenterUs = (oldest.start_us + (oldest.end_us ?? oldest.start_us)) / 2;
    const markX = trackBox.x + ((markCenterUs - viewNow.startUs) / viewNow.spanUs) * trackBox.width;
    const markY = trackBox.y + trackBox.height / 2;
    await page.mouse.move(markX, markY);
    await expect(page.locator('[data-camera-dock] .sw-gestures')).toHaveAttribute('data-over-event', 'true');
    await armPlayStartCapture(page);
    await page.mouse.click(markX, markY);
    await expect(screen(page)).toHaveAttribute('data-selected-event', oldest.id, { timeout: 10_000 });
    await expect(page.locator(`[data-event-row="${oldest.id}"]`)).toHaveAttribute('aria-pressed', 'true');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    const markCap = await readPlayStartCapture(page);
    expect(markCap.seekPlayheadUs).toBe(oldest.start_us);
    expect(markCap.firstPictureUs).not.toBeNull();
    expectCoveringFrame(markCap.firstPictureUs!, oldest.start_us);
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((oldest.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((oldest.end_us ?? oldest.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 0, y2: 15 });
    }, { timeout: 10_000, message: 'selected bracket painted in track head for oldest' }).toBeGreaterThan(5);

    // 4. Going live clears selection and removes the orange bracket from the track head.
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(screen(page)).toHaveAttribute('data-selected-event', '');
    await expect(page.locator('[data-event-row][aria-pressed="true"]')).toHaveCount(0);
    await expect.poll(
      () => countTrackCopperPixels(page, { x1: 0, x2: 1440, y1: 0, y2: 15 }),
      { timeout: 10_000, message: 'bracket cleared from track head on Go live' },
    ).toBe(0);
    await policy('row/mark picking and keys');
  });

  test('chips filter the list and Clear filters restores it', async ({ context, page }) => {
    await open(context, page, { width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);
    await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });

    // Vehicles matches nothing -> empty message names camera and class with Clear filters.
    await page.locator('[data-class-chip="vehicle"]').click();
    await expect(page.locator('[data-class-chip="vehicle"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-events-empty="no-matches"]')).toContainText('No vehicles on Camera 1');
    await expect(page.locator('[data-event-row]')).toHaveCount(0);

    // Clear filters restores all seeded events.
    await page.locator('[data-clear-filters]').click();
    await expect(page.locator('[data-class-chip="vehicle"]')).toHaveAttribute('aria-pressed', 'false');
    await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length);

    // People matches all seeded person events.
    await page.locator('[data-class-chip="person"]').click();
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length);
    await policy('chips filter');
  });

  test('Try again retries the list history only, keeping the selected event, track bracket and track history', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 1440, height: 900 });
    const pageErrors: string[] = [];
    page.on('pageerror', (e) => pageErrors.push(e.message));
    await page.addInitScript(() => {
      const w = window as TestWindow;
      const violations: string[] = [];
      w.__cspViolations = violations;
      document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    });

    let failList = true;
    let retrying = false;
    let trackRequestsAfterRetry = 0;
    await page.route('**/v0/incidents*', async (route) => {
      const url = new URL(route.request().url());
      const isListQuery = url.searchParams.get('kinds') === 'camera,left_object,object,object_removed';
      if (failList && isListQuery) {
        await route.fulfill({
          status: 404,
          contentType: 'application/json',
          body: JSON.stringify({ code: 'not_found', message: 'Simulated list failure' }),
        });
        return;
      }
      if (retrying && !isListQuery) trackRequestsAfterRetry++;
      await route.continue();
    });

    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);
    await expect.poll(async () => (await readout(page)).events.trackEvents, { timeout: 15_000 }).toBeGreaterThanOrEqual(seeded.length);

    // List history failed -> shows "Events could not be loaded." with Try again, while track marks are still available.
    await expect(page.locator('[data-events-empty="error"]')).toContainText('Events could not be loaded.', { timeout: 15_000 });
    await expect(page.locator('[data-events-retry]')).toHaveText('Try again');

    // Select the middle event via its mark on the dock track while the list is in error state.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));
    const middle = seeded[1];
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((middle.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((middle.end_us ?? middle.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 20, y2: 50 });
    }, { timeout: 10_000, message: 'middle mark painted at 5 min zoom' }).toBeGreaterThan(20);
    const viewNow = (await readout(page)).view;
    const trackBox = (await page.locator('[data-camera-dock] .sw-gestures').boundingBox())!;
    const markCenterUs = (middle.start_us + (middle.end_us ?? middle.start_us)) / 2;
    const markX = trackBox.x + ((markCenterUs - viewNow.startUs) / viewNow.spanUs) * trackBox.width;
    const markY = trackBox.y + trackBox.height / 2;
    await page.mouse.move(markX, markY);
    await expect(page.locator('[data-camera-dock] .sw-gestures')).toHaveAttribute('data-over-event', 'true');
    await page.mouse.click(markX, markY);
    await expect(screen(page)).toHaveAttribute('data-selected-event', middle.id, { timeout: 10_000 });
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((middle.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((middle.end_us ?? middle.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 0, y2: 15 });
    }, { timeout: 10_000, message: 'bracket painted before retry' }).toBeGreaterThan(5);

    // Allow list history to succeed and press Try again: rows load, selection and track bracket stay, and track history is not rebuilt.
    failList = false;
    retrying = true;
    await page.locator('[data-events-retry]').click();
    await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });
    await expect(page.locator('[data-events-empty="error"]')).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-selected-event', middle.id);
    await expect(page.locator(`[data-event-row="${middle.id}"]`)).toHaveAttribute('aria-pressed', 'true');
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((middle.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((middle.end_us ?? middle.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackCopperPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 0, y2: 15 });
    }, { timeout: 10_000, message: 'bracket preserved after retry' }).toBeGreaterThan(5);
    expect(trackRequestsAfterRetry).toBe(0);

    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(pageErrors).toEqual([]);
  });

  test('closing the panel cancels a pending ArrowDown load-more step', async ({ browser }) => {
    test.setTimeout(120_000);
    // Phone portrait 390x660 overflows with 3 rows so only the first 2 days load initially; ArrowDown at oldest loads day 3.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 660 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);

      const olderId = randomUUID();
      let listCalls = 0;
      let releaseOlderDay: (() => void) | null = null;
      const olderDayHeld = new Promise<void>((resolve) => {
        page.route('**/v0/incidents*', async (route) => {
          const url = new URL(route.request().url());
          if (url.searchParams.get('kinds') !== 'camera,left_object,object,object_removed') {
            await route.continue();
            return;
          }
          listCalls++;
          if (listCalls <= 2) {
            await route.continue();
            return;
          }
          if (listCalls === 3) {
            const dayStart = Number(url.searchParams.get('start_us'));
            resolve();
            await new Promise<void>((go) => { releaseOlderDay = go; });
            const synthStart = dayStart + 3_600 * S;
            const synth: IncidentItem = {
              ...seeded[0],
              id: olderId,
              start_us: synthStart,
              end_us: synthStart + 20 * S,
            };
            await route.fulfill({
              status: 200,
              contentType: 'application/json',
              body: JSON.stringify({ items: [synth], next_cursor: null }),
            });
            return;
          }
          await route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({ items: [], next_cursor: null }),
          });
        });
      });

      await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
      await drawing(page);
      await covered(page);
      await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });

      // Select the oldest seeded row, then press ArrowDown to arm a pending load-more step for day 3.
      const oldest = seeded[seeded.length - 1];
      await page.locator(`[data-event-row="${oldest.id}"]`).click();
      await expect(screen(page)).toHaveAttribute('data-selected-event', oldest.id);
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press('ArrowDown');
      await olderDayHeld;

      // Close the panel while day 3 is still in flight -> must cancel the pending step.
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await expect(page.locator('[data-events-list]')).toHaveCount(0);

      // Release day 3's response: the older incident arrives in the model, but selection stays on oldest.
      releaseOlderDay!();
      await expect.poll(async () => (await readout(page)).events.listRows, { timeout: 10_000 }).toBe(seeded.length + 1);
      await expect(screen(page)).toHaveAttribute('data-selected-event', oldest.id);
      await policy('panel close cancels pending ArrowDown step');
    } finally {
      await context.close();
    }
  });

  test('new event while scrolled down shows the pill without moving the list, and Go live shows the arrival count in dock and picture chip', async ({ browser }) => {
    test.setTimeout(320_000);
    // Phone portrait at 390x660 keeps .scroll short enough that 3 rows always overflow so we can scroll down cleanly.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 660 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
      await drawing(page);
      await covered(page);
      await expect(page.locator('[data-event-row]')).toHaveCount(seeded.length, { timeout: 15_000 });

      // Leave live by picking the oldest seeded event so Go live badge is armed too.
      const oldest = seeded[seeded.length - 1];
      await page.locator(`[data-event-row="${oldest.id}"]`).click();
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
      await expect(page.locator('[data-camera-dock] [data-go-live]')).toHaveText('Go live');

      // Scroll the events list down past the 20 px threshold (not all the way to the bottom footer so paging cannot
      // clamp scrollTop independently of the arriving event).
      const scrolledTop = await page.evaluate(() => {
        const el = document.querySelector('[data-events-scroll]') as HTMLElement;
        el.scrollTop = Math.min(40, el.scrollHeight - el.clientHeight);
        el.dispatchEvent(new Event('scroll'));
        return el.scrollTop;
      });
      expect(scrolledTop).toBeGreaterThan(20);
      const countBefore = await page.locator('[data-event-row]').count();

      // Script a brand new live event, more than a minute after the newest seeded one's activity so it is a row of its
      // own rather than joining that row in place.
      const nowAtScript = (await fixture.api<Info>('GET', '/info')).value.now_us;
      const tNew = Math.max(nowAtScript, Math.max(...seeded.map((item) => item.activity_end_us)) + 65 * S);
      await fixture.scriptAnalysis([walk(tNew, tNew + 25 * S)]);
      const pillWaitMs = 25_000 + Math.ceil((tNew - nowAtScript) / 1_000);

      // Pill appears with "1 new event ↑", list has NOT moved, and Go live button says "Go live · 1".
      await expect(page.locator('[data-new-events-pill]')).toHaveText('1 new event ↑', { timeout: pillWaitMs });
      expect(await page.locator('[data-event-row]').count()).toBe(countBefore);
      expect(await page.evaluate(() => (document.querySelector('[data-events-scroll]') as HTMLElement).scrollTop)).toBe(scrolledTop);
      await expect(page.locator('[data-camera-dock] [data-go-live]')).toHaveText('Go live · 1');

      // The pill, pressed from the keyboard -> scrolls to top, reveals the new active event with pulsing "Now", and
      // hands the focus to it as the pill goes.
      await page.keyboard.press('Shift');
      await page.locator('[data-new-events-pill]').focus();
      await page.keyboard.press('Enter');
      await expect(page.locator('[data-new-events-pill]')).toHaveCount(0);
      expect(await page.evaluate(() => (document.querySelector('[data-events-scroll]') as HTMLElement).scrollTop)).toBe(0);
      await expect(page.locator('[data-event-row]')).toHaveCount(countBefore + 1);
      await expect(page.locator('[data-event-row]').first().locator('[data-row-now]')).toHaveText('Now');
      await expect(page.locator('[data-event-row]').first()).toBeFocused();

      // While the active row ticks every second, its duration updates and its aria-label stays stable,
      // while an ended row records zero DOM mutations (tick does not touch ended rows).
      const tickCheck = await page.evaluate(async (endedId) => {
        const activeRow = document.querySelector('[data-event-row][data-active="true"]') as HTMLElement;
        const endedRow = document.querySelector(`[data-event-row="${endedId}"]`) as HTMLElement;
        const activeLabelBefore = activeRow.getAttribute('aria-label');
        const activeDurBefore = activeRow.querySelector('[data-row-duration]')?.textContent;
        let endedMutations = 0;
        const obs = new MutationObserver((records) => { endedMutations += records.length; });
        obs.observe(endedRow, { attributes: true, characterData: true, childList: true, subtree: true });
        await new Promise((r) => setTimeout(r, 2_200));
        obs.disconnect();
        return {
          activeLabelBefore,
          activeLabelAfter: activeRow.getAttribute('aria-label'),
          activeDurBefore,
          activeDurAfter: activeRow.querySelector('[data-row-duration]')?.textContent,
          endedMutations,
        };
      }, oldest.id);
      expect(tickCheck.activeDurAfter).not.toBe(tickCheck.activeDurBefore);
      expect(tickCheck.activeLabelAfter).toBe(tickCheck.activeLabelBefore);
      expect(tickCheck.activeLabelAfter).toContain(', now');
      expect(tickCheck.endedMutations).toBe(0);

      // Closing the panel while scrolled down unmounts the list and keeps Go live · 1 on the picture chip.
      await page.evaluate(() => {
        const el = document.querySelector('[data-events-scroll]') as HTMLElement;
        el.scrollTop = Math.min(40, el.scrollHeight - el.clientHeight);
        el.dispatchEvent(new Event('scroll'));
      });
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await expect(page.locator('[data-events-list]')).toHaveCount(0);
      await expect(page.locator('[data-picture-go-live]')).toHaveText('Go live · 1');

      // Reopen panel -> remounts with selected oldest row scrolled into view and Go live · 1 intact.
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(page.locator('[data-new-events-pill]')).toHaveCount(0);

      // Going live clears the Go live count and selection; scrolling down and closing/reopening resets to scrollTop 0.
      await page.locator('[data-camera-dock] [data-go-live]').click();
      await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
      expect((await readout(page)).events.goLiveCount).toBe(0);
      await expect(screen(page)).toHaveAttribute('data-selected-event', '');
      await page.evaluate(() => {
        const el = document.querySelector('[data-events-scroll]') as HTMLElement;
        el.scrollTop = Math.min(40, el.scrollHeight - el.clientHeight);
        el.dispatchEvent(new Event('scroll'));
      });
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      expect(await page.evaluate(() => (document.querySelector('[data-events-scroll]') as HTMLElement).scrollTop)).toBe(0);
      await expect(page.locator('[data-new-events-pill]')).toHaveCount(0);

      // End the earlier live incident and open a new one after reopening at scrollTop 0:
      // must appear directly at the top with no "1 new event ↑" pill (pins the unmount/mount scroll sync).
      await fixture.scriptAnalysis([]);
      await expect(page.locator('[data-event-row][data-active="true"]')).toHaveCount(0, { timeout: 20_000 });
      const countAfterReopen = await page.locator('[data-event-row]').count();
      const topIdBefore = await page.locator('[data-event-row]').first().getAttribute('data-event-row');
      // More than a minute after the last incident's activity, so it is a new row rather than joining that one.
      const nowAtReopen = (await fixture.api<Info>('GET', '/info')).value.now_us;
      const tAfterReopen = Math.max(nowAtReopen, Math.max(...(await listObjectIncidents(fixture, id)).map((item) => item.activity_end_us)) + 65 * S);
      await fixture.scriptAnalysis([walk(tAfterReopen, tAfterReopen + 15 * S)]);
      await expect(page.locator('[data-event-row]')).toHaveCount(countAfterReopen + 1, { timeout: 25_000 + Math.ceil((tAfterReopen - nowAtReopen) / 1_000) });
      expect(await page.locator('[data-event-row]').first().getAttribute('data-event-row')).not.toBe(topIdBefore);
      await expect(page.locator('[data-event-row]').first().locator('[data-row-now]')).toHaveText('Now');
      await expect(page.locator('[data-new-events-pill]')).toHaveCount(0);

      // Leaving to the grid leaves zero timers/loaders behind.
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await page.keyboard.press('Escape');
      await expect(page).toHaveURL(`${fixture.origin}/`);
      await expect.poll(async () => {
        const c = await page.evaluate(() => (window as TestWindow).swCameraTimelineCounters!);
        return { loaders: c.loadersMade - c.loadersDisposed, timers: c.timersAlive, screenTimers: c.screenTimersAlive };
      }, { timeout: 10_000 }).toEqual({ loaders: 0, timers: 0, screenTimers: 0 });

      await fixture.scriptAnalysis([]);
      await policy('new-event pill, Go live badge, and cleanup');
    } finally {
      await context.close();
    }
  });

  test('shows camera-reported events titled by camera_kind with no thumbnail and their own colour on the timeline', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const earliest = Math.min(now, ...seeded.map((item) => item.activity_start_us));
    const base = earliest - 600 * S;
    const cases = [
      ['person', 'Person (camera)'],
      ['line_crossing', 'Line crossing (camera)'],
      ['motion', 'Motion (camera)'],
      ['intrusion', 'Intrusion (camera)'],
      ['vehicle', 'Vehicle (camera)'],
    ] as const;
    const camIncidents: IncidentItem[] = cases.map(([camera_kind], i) => ({
      id: randomUUID(),
      camera_id: id,
      kind: 'camera',
      camera_kind,
      topic: `topic/${camera_kind}`,
      classes: [],
      track_ids: [],
      zone_ids: [],
      snapshot: null,
      start_us: base + i * 90 * S,
      end_us: base + i * 90 * S + 15 * S,
      activity_start_us: base + i * 90 * S,
      activity_end_us: base + i * 90 * S + 15 * S,
    }));
    const seenKinds = new Set<string>();
    await page.route('**/v0/incidents*', async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname !== '/v0/incidents') return route.fallback();
      const kinds = url.searchParams.get('kinds') ?? '';
      seenKinds.add(kinds);
      const response = await route.fetch();
      const body = await response.json() as IncidentPage;
      if (kinds.split(',').includes('camera')) {
        const start = Number(url.searchParams.get('start_us') ?? '-Infinity');
        const end = Number(url.searchParams.get('end_us') ?? 'Infinity');
        const matching = camIncidents.filter((item) => (item.end_us ?? item.start_us) > start && item.start_us < end);
        body.items = [...body.items, ...matching].sort((a, b) => (url.searchParams.get('order') === 'asc' ? a.start_us - b.start_us : b.start_us - a.start_us));
      }
      await route.fulfill({ response, json: body });
    });

    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);
    await expect.poll(() => seenKinds.has('camera,left_object,object,object_removed'), { timeout: 15_000 }).toBe(true);
    await expect.poll(() => seenKinds.has('camera,left_object,motion,object,object_removed'), { timeout: 15_000 }).toBe(true);

    for (const [idx, [, label]] of cases.entries()) {
      const row = page.locator(`[data-event-row="${camIncidents[idx].id}"]`);
      await expect(row).toBeVisible({ timeout: 15_000 });
      await expect(row.locator('[data-row-headline]')).toHaveText(label);
      await expect(row.locator('[data-thumb]')).toHaveAttribute('data-thumb', 'none');
      await expect(row.locator('[data-class-glyph]')).toHaveAttribute('data-class-glyph', 'camera');
    }

    // Their own violet colour (--sw-camera: #9B7EDE = 155,126,222) is painted on the timeline track canvas.
    await expect.poll(async () => page.locator('[data-dock] .sw-track canvas').evaluate((canvas: HTMLCanvasElement) => {
      if (canvas.width === 0 || canvas.height === 0) return 0;
      const data = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;
      let count = 0;
      for (let i = 0; i < data.length; i += 4) {
        if (data[i + 3] >= 200 && Math.abs(data[i] - 155) <= 12 && Math.abs(data[i + 1] - 126) <= 12 && Math.abs(data[i + 2] - 222) <= 12) {
          count++;
        }
      }
      return count;
    }), { timeout: 15_000, message: 'camera event violet mark painted on track' }).toBeGreaterThan(10);

    await policy('camera-reported events');
  });

  test('lists left_object and object_removed with crop thumbnails, zone names, purple track marks, and excludes them under class chips', async ({ context, page }) => {
    test.setTimeout(180_000);
    const parcelZoneId = randomUUID();
    await fixture.api('PUT', `/zones/${parcelZoneId}`, {
      camera_id: id,
      name: 'Parcel zone',
      polygon: [{ x: 0.1, y: 0.1 }, { x: 0.9, y: 0.1 }, { x: 0.9, y: 0.9 }, { x: 0.1, y: 0.9 }],
      classes: [],
      left_objects: true,
    }, { 'If-None-Match': '*' });

    // Give analysis a moment to apply the watched zone and prime the background reference.
    await new Promise((r) => setTimeout(r, 3_000));
    const tAppear = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: tAppear, to_us: tAppear + 2 * S, from: [0.13, 0.30, 0.12, 0.16], to: [0.13, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
      { from_us: tAppear + 2 * S, to_us: tAppear + 300 * S, from: [0.25, 0.30, 0.12, 0.16], to: [0.25, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
    ]);

    let leftItem!: IncidentItem;
    await expect.poll(async () => {
      const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=left_object&order=desc&limit=10`);
      if (!res.value.items.length) return false;
      leftItem = res.value.items[0];
      return true;
    }, { timeout: 60_000, message: 'real left_object incident' }).toBe(true);
    expect(leftItem.snapshot?.subject?.widths.length).toBeGreaterThan(0);
    const zoneNames = new Map<string, string>([[parcelZoneId, 'Parcel zone']]);
    const allZones = await fixture.api<{ items: { id: string; value: { name: string } }[] }>('GET', '/zones');
    for (const z of allZones.value.items) zoneNames.set(z.id, z.value.name);
    const expectedZone = leftItem.zone_ids[0] ? zoneNames.get(leftItem.zone_ids[0]) : undefined;
    const expectedHeadline = expectedZone ? `Left object · ${expectedZone}` : 'Left object';

    const kindsAsked: (string | null)[] = [];
    page.on('request', (req) => {
      const url = new URL(req.url());
      if (url.pathname === '/v0/incidents') kindsAsked.push(url.searchParams.get('kinds'));
    });

    await open(context, page, { width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await drawing(page);
    await covered(page);

    const leftRow = page.locator(`[data-event-row="${leftItem.id}"]`);
    await expect(leftRow).toBeVisible({ timeout: 15_000 });
    expect(kindsAsked.some((k) => k?.includes('left_object') && k.includes('object_removed'))).toBe(true);
    await expect(leftRow.locator('[data-row-headline]')).toHaveText(expectedHeadline);
    // Its title names it, so no chip says it again.
    await expect(leftRow.locator('.tag')).toHaveCount(0);
    await expect(leftRow.locator('[data-thumb-crop]')).toHaveAttribute('data-thumb-crop', 'subject');

    // Timeline draws the left_object mark in --sw-left-object (#B07CC6).
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));
    await expect.poll(async () => {
      const v = (await readout(page)).view;
      const x1 = ((leftItem.start_us - v.startUs) / v.spanUs) * v.widthPx;
      const x2 = (((leftItem.end_us ?? leftItem.start_us) - v.startUs) / v.spanUs) * v.widthPx;
      return countTrackLeftObjectPixels(page, { x1: x1 - 2, x2: Math.max(x2, x1 + 8) + 2, y1: 20, y2: 50 });
    }, { timeout: 10_000, message: 'left_object purple mark painted on track' }).toBeGreaterThan(20);

    // People chip excludes left_object; clearing restores it.
    await page.locator('[data-class-chip="person"]').click();
    await expect(leftRow).toHaveCount(0, { timeout: 10_000 });
    await page.locator('[data-class-chip="person"]').click();
    await expect(leftRow).toBeVisible({ timeout: 10_000 });

    // Opening the left_object event draws its region box solid in --sw-left-object with label LEFT OBJECT.
    await leftRow.click();
    await expect(screen(page)).toHaveAttribute('data-selected-event', leftItem.id);
    let leftDrawn: NonNullable<Awaited<ReturnType<typeof probeRegion>>> | null = null;
    await expect.poll(async () => {
      leftDrawn = await probeRegion(page, leftItem.id);
      return leftDrawn !== null;
    }, { timeout: 20_000, message: 'left_object region box drawn' }).toBe(true);
    expect(leftDrawn!.box.colour).toEqual([176, 124, 198, 1]);
    expect(leftDrawn!.box.dashed).toBe(false);
    expect(leftDrawn!.box.alpha).toBe(1);
    expect(leftDrawn!.box.label?.text).toBe('LEFT OBJECT');
    expect(leftDrawn!.box.picture[0]).toBeCloseTo(leftItem.region!.x, 2);
    expect(leftDrawn!.box.picture[1]).toBeCloseTo(leftItem.region!.y, 2);
    expect(leftDrawn!.box.picture[2]).toBeCloseTo(leftItem.region!.width, 2);
    expect(leftDrawn!.box.picture[3]).toBeCloseTo(leftItem.region!.height, 2);
    expect(leftDrawn!.box.ink.length).toBeGreaterThan(0);
    expect(leftDrawn!.box.ink.every(Boolean)).toBe(true);
    expect(leftDrawn!.box.labelInk).toBe(true);

    // Hovering the region box highlights it with its seen-for duration.
    const picBox = (await page.locator('[data-recorded-canvas]').boundingBox())!;
    const canvas = leftDrawn!.box.canvas;
    const hoverX = picBox.x + (canvas[0] + canvas[2] / 2) / leftDrawn!.probe.width * picBox.width;
    const hoverY = picBox.y + (canvas[1] + canvas[3] / 2) / leftDrawn!.probe.height * picBox.height;
    await page.mouse.move(hoverX, hoverY);
    await expect.poll(async () => (await probeRegion(page, leftItem.id))?.box.label?.text ?? '', { timeout: 5_000 })
      .toMatch(/^LEFT OBJECT · \d+:\d{2}$/);
    // And it stays while the event plays on under the resting mouse (box-hover.spec.ts looks at that more closely).
    await page.waitForTimeout(500);
    expect((await probeRegion(page, leftItem.id))?.box.label?.text ?? '').toMatch(/^LEFT OBJECT · \d+:\d{2}$/);
    await page.mouse.move(picBox.x + 2, picBox.y + 2);

    // Boxes toggle (B) hides the region box too and restores it.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('b');
    await expect.poll(async () => await probeRegion(page, leftItem.id), { timeout: 10_000 }).toBeNull();
    await page.keyboard.press('b');
    await expect.poll(async () => (await probeRegion(page, leftItem.id))?.box.label?.text ?? null, { timeout: 10_000 }).toBe('LEFT OBJECT');

    // Remove the parcel and wait for object_removed to appear too.
    const tPickup = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: tAppear + 2 * S, to_us: tPickup + 2 * S, from: [0.25, 0.30, 0.12, 0.16], to: [0.25, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
      { from_us: tPickup, to_us: tPickup + 2 * S, from: [0.13, 0.30, 0.12, 0.16], to: [0.13, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
    ]);
    let removedItem!: IncidentItem;
    await expect.poll(async () => {
      const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object_removed&order=desc&limit=10`);
      if (!res.value.items.length) return false;
      removedItem = res.value.items[0];
      return true;
    }, { timeout: 60_000, message: 'real object_removed incident' }).toBe(true);
    const removedRow = page.locator(`[data-event-row="${removedItem.id}"]`);
    await expect(removedRow).toBeVisible({ timeout: 15_000 });
    const removedZone = removedItem.zone_ids[0] ? zoneNames.get(removedItem.zone_ids[0]) : undefined;
    await expect(removedRow.locator('[data-row-headline]')).toHaveText(removedZone ? `Object removed · ${removedZone}` : 'Object removed');
    await expect(removedRow.locator('[data-row-headline]')).toContainText('Object removed');

    // Opening the object_removed event draws its region box dashed in --sw-left-object with label OBJECT REMOVED.
    await removedRow.click();
    await expect(screen(page)).toHaveAttribute('data-selected-event', removedItem.id);
    let removedDrawn: NonNullable<Awaited<ReturnType<typeof probeRegion>>> | null = null;
    await expect.poll(async () => {
      removedDrawn = await probeRegion(page, removedItem.id);
      return removedDrawn !== null;
    }, { timeout: 20_000, message: 'object_removed region box drawn' }).toBe(true);
    expect(removedDrawn!.box.colour).toEqual([176, 124, 198, 1]);
    expect(removedDrawn!.box.dashed).toBe(true);
    expect(removedDrawn!.box.alpha).toBe(1);
    expect(removedDrawn!.box.label?.text).toBe('OBJECT REMOVED');
    expect(removedDrawn!.box.ink.length).toBeGreaterThan(0);
    expect(removedDrawn!.box.ink.every(Boolean)).toBe(true);
    expect(removedDrawn!.box.labelInk).toBe(true);

    // Moving the playhead inside leftItem without selecting it still draws leftItem's region box.
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(screen(page)).toHaveAttribute('data-selected-event', '');
    await page.locator('main[data-screen]').focus();
    const leftEnd = leftItem.end_us ?? leftItem.activity_end_us;
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    for (let step = 0; step < 20; step++) {
      const pic = (await readout(page)).playback.pictureUs;
      if (pic !== null && pic >= leftItem.start_us && pic <= leftEnd) break;
      const key = pic !== null && pic < leftItem.start_us
        ? 'ArrowRight'
        : (pic !== null && pic - leftEnd > 25 * S ? 'r' : 'ArrowLeft');
      await page.keyboard.press(key);
      await expect.poll(async () => (await readout(page)).playback.pictureUs, { timeout: 10_000 }).not.toBe(pic);
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    }
    await expect(screen(page)).toHaveAttribute('data-selected-event', '');
    await expect.poll(async () => (await probeRegion(page, leftItem.id))?.box.label?.text ?? null, { timeout: 15_000, message: 'playhead inside unselected left_object draws its region box' }).toBe('LEFT OBJECT');

    await fixture.scriptAnalysis([]);
    await policy('left and removed camera events');
  });
});
