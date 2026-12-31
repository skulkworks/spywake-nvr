import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Recorded playback on the camera screen: the timeline drives the picture. Against a server with
// simulated cameras; every context goes through useLoopbackApp before its first page, and every browser is the
// project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches a
// picture of a camera, and nothing is set with test.use: every check is on numbers and words read in the page (the
// screen's data attributes, its timeline readout with the playback state, the card's counts and the media worker's
// census of lanes and decoders, element geometry and text).
//
// Input: drags on the track, clicks, and the Space, `,`, `.`, T and Esc keys are real browser input (Playwright's
// mouse and keyboard) in both browsers. Nothing is dispatched. The server's 30 s idle close is shortened for two
// describes by its test switch (SW_TEST_LANE_IDLE_MS, passed by the fixture); one test waits the real 30 s. One
// describe runs the server's test analysis (`{ analysis: true }`) with a scripted box, for boxes on recorded pictures.
//
// Not here, and why: the before-oldest state and its Go to the oldest are reached in the page only when the oldest
// footage moves later than a playhead already placed (every drag, tap and glide holds the playhead at the oldest
// footage), which needs pruning, and the server keeps its newest hour; camera-playback.test.ts covers them, and the
// test below checks the hold. A format change inside a range needs a camera that changes codec or size while
// recording, which the fixture's simulated cameras do not do.

type LaneCensus = { purpose: 'live' | 'archive'; camera: string; stream: 'main' | 'sub'; kind: 'live' | 'recorded' };
type Census = { lanes: LaneCensus[]; decoders: number };
type Readout = {
  earliestUs: number | null; serverNowUs: number; live: boolean; daysLoaded: number; runsInView: number; inFlight: number; status: string;
  view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number }; nowUs: number;
  playback: {
    kind: string; pictureUs: number | null; playheadUs: number | null; recordedShown: boolean; lane: number | null; slow: boolean;
    gap: { atUs: number; nextUs: number | null; playing: boolean } | null; error: string; liveInUse: boolean; timers: number;
    repaints: number; boxes: number; faint: number; phase: string | null; afterPause: { records: number; boxesBefore: number } | null;
  };
  card: { lane: number | null; pictureUs: number | null; noPicture: boolean; asked: number; answered: number; coalesced: number; inFlight: number; timers: number; stream: string };
  census: Census | null;
};
type Running = { timers: Set<number>; listeners: Record<string, number> };
type LogEntry = { at: number; kind: string; pictureUs: string; playheadUs: string; timeline: string; live: string; recorded: string; message: string; text: string };
type TestWindow = Window & {
  swCameraTimeline?: () => Readout;
  swCameraTimelineCounters?: { screenTimersAlive: number };
  swCameraPicture?: () => { stats: { drawn: number } | null };
  swGridPictures?: () => { cameras: Record<string, { stats: { drawn: number } | null }> };
  swRunning?: Running;
  swPlaybackLog?: LogEntry[];
  swMediaCensus?: () => Census | null;
  __cspViolations?: string[];
};

const S = 1_000_000;
const screen = (page: Page) => page.locator('[data-camera-screen]');
const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');
const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const attr = async (page: Page, name: string) => (await screen(page).getAttribute(name)) ?? '';
/** The playback state, the picture time and the playhead, read together. */
const picture = (page: Page) => page.evaluate(() => {
  const root = document.querySelector('[data-camera-screen]')!;
  return { kind: root.getAttribute('data-playback') ?? '', pictureUs: Number(root.getAttribute('data-picture-us') || NaN), playheadUs: Number(root.getAttribute('data-playhead-us')) };
});
/** The camera's lanes in the census, as `purpose stream kind` strings, sorted. */
const lanesOf = (census: Census | null, camera: string) =>
  (census?.lanes ?? []).filter((lane) => lane.camera === camera).map((lane) => `${lane.purpose} ${lane.stream} ${lane.kind}`).sort();

/** The design table for the normal card, as x,y,w,h from the card's corner: timeline-card.spec's LAYOUT. */
const CARD = { size: '184×150', inner: '6,6,172,97 | 6,108,172,18 | 20,109,94,16 | 120,109,58,16 | 6,128,172,16' };
// The second row's own parts go by its words: a time with no event has no icons in it.
const CARD_PARTS = ['picture', 'row1', 'label', 'time', 'row2'] as const;

async function drawing(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
}

async function gridDrawing(page: Page) {
  await expect.poll(() => page.evaluate(() => {
    const all = Object.values((window as TestWindow).swGridPictures?.().cameras ?? {});
    return all.length > 0 && all.every((tile) => (tile.stats?.drawn ?? 0) >= 3);
  }), { timeout: 30_000, message: 'grid tiles not drawing' }).toBe(true);
}

async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await readout(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
}

async function footageOlderThan(page: Page, ageUs: number) {
  await expect.poll(async () => {
    const t = await readout(page);
    return t?.earliestUs == null ? 0 : t.nowUs - t.earliestUs;
  }, { timeout: 90_000, message: 'the footage is not getting older' }).toBeGreaterThan(ageUs);
}

/**
 * Collects content-policy violations, page errors and console errors from before the first page load, and counts the
 * timers pending and the listeners on the window and the document, so a test can tell nothing outlives the screen.
 */
async function watch(page: Page) {
  const errors: string[] = [];
  page.on('console', (message) => { if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`); });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    const running: Running = { timers: new Set(), listeners: {} };
    w.swRunning = running;
    const set = window.setTimeout.bind(window);
    const clear = window.clearTimeout.bind(window);
    window.setTimeout = ((cb: TimerHandler, ms?: number, ...rest: unknown[]) => {
      const id: number = set((...a: unknown[]) => {
        running.timers.delete(id);
        if (typeof cb === 'function') (cb as (...x: unknown[]) => void)(...a);
      }, ms, ...rest);
      running.timers.add(id);
      return id;
    }) as typeof window.setTimeout;
    window.clearTimeout = ((id?: number) => {
      if (id !== undefined) running.timers.delete(id);
      clear(id);
    }) as typeof window.clearTimeout;
    for (const target of [window, document] as EventTarget[]) {
      const name = target === window ? 'window' : 'document';
      const add = target.addEventListener.bind(target);
      const remove = target.removeEventListener.bind(target);
      target.addEventListener = (type: string, fn: EventListenerOrEventListenerObject | null, opts?: boolean | AddEventListenerOptions) => {
        if (fn) running.listeners[`${name}:${type}`] = (running.listeners[`${name}:${type}`] ?? 0) + 1;
        add(type, fn, opts);
      };
      target.removeEventListener = (type: string, fn: EventListenerOrEventListenerObject | null, opts?: boolean | EventListenerOptions) => {
        if (fn) running.listeners[`${name}:${type}`] = (running.listeners[`${name}:${type}`] ?? 0) - 1;
        remove(type, fn, opts);
      };
    }
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      styleAttributes: [...document.querySelectorAll('[style]')].filter((e) => !(e instanceof HTMLCanvasElement) && e.closest('[data-camera-screen]') && e.getAttribute('style')?.includes('url(')).length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, styleAttributes: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

/**
 * Records every change of the playback state, the picture time, the timeline's mode, the two canvases (whether each
 * is there, shown, pending or dimmed) and the message, with the page's time, from now on.
 */
async function startLog(page: Page) {
  await page.evaluate(() => {
    const w = window as TestWindow;
    const root = document.querySelector('[data-camera-screen]')!;
    const log: LogEntry[] = [];
    w.swPlaybackLog = log;
    const look = (canvas: Element | null) => canvas === null ? 'none'
      : ['shown', 'pending', 'dimmed'].filter((c) => canvas.classList.contains(c)).join('+') || 'hidden';
    const take = () => {
      const message = root.querySelector('[data-playback-message]');
      const entry: LogEntry = {
        at: performance.now(), kind: root.getAttribute('data-playback') ?? '', pictureUs: root.getAttribute('data-picture-us') ?? '',
        playheadUs: root.getAttribute('data-playhead-us') ?? '', timeline: root.getAttribute('data-timeline') ?? '',
        live: look(root.querySelector('[data-live-canvas]')), recorded: look(root.querySelector('[data-recorded-canvas]')),
        message: message?.getAttribute('data-playback-message') ?? '', text: message?.textContent?.replace(/\s+/g, ' ').trim() ?? '',
      };
      const last = log.at(-1);
      const same = last && (['kind', 'pictureUs', 'timeline', 'live', 'recorded', 'message', 'text'] as const).every((k) => last[k] === entry[k]);
      if (!same) log.push(entry);
    };
    take();
    new MutationObserver(take).observe(root, {
      attributes: true, subtree: true, childList: true, characterData: true,
      attributeFilter: ['data-playback', 'data-picture-us', 'data-timeline', 'class', 'data-playback-message'],
    });
  });
}
const playbackLog = (page: Page) => page.evaluate(() => (window as TestWindow).swPlaybackLog ?? []);

/** No moment with nothing on screen: from the first picture on, the live or the recorded canvas is always shown. */
function neverBlack(log: LogEntry[]) {
  const first = log.findIndex((e) => e.live.includes('shown') || e.recorded.includes('shown'));
  return log.slice(Math.max(0, first)).filter((e) => !e.live.includes('shown') && !e.recorded.includes('shown'));
}

/**
 * A mouse drag on the track that moves the playhead to `targetUs` and lets go there, still (a pointer that stopped
 * more than 80 ms before letting go has no speed, so nothing glides). `hold` runs before letting go.
 */
async function dragTo(page: Page, targetUs: number, options: { steps?: number; hold?: () => Promise<void>; up?: boolean } = {}) {
  const t = await readout(page);
  const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
  const box = (await track(page).boundingBox())!;
  const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
  const y = box.y + box.height / 2;
  const steps = options.steps ?? 12;
  await page.mouse.move(x, y);
  await page.mouse.down();
  for (let i = 1; i <= steps; i++) await page.mouse.move(x + (dx * i) / steps, y);
  await options.hold?.();
  await page.waitForTimeout(150);
  if (options.up !== false) await page.mouse.up();
}

/** The card's box and the boxes of its parts, as in timeline-card.spec's measured check. */
const measureCard = (page: Page) => page.evaluate((parts) => {
  const round = (v: number) => Math.round(v * 100) / 100;
  const layer = document.querySelector('[data-camera-dock] .sw-card-layer');
  const card = layer?.querySelector('.sw-card');
  if (!layer || !card) return null;
  const r = card.getBoundingClientRect();
  const rel = (part: string) => {
    const q = card.querySelector(`[data-part="${part}"]`)!.getBoundingClientRect();
    return `${round(q.x - r.x)},${round(q.y - r.y)},${round(q.width)},${round(q.height)}`;
  };
  return {
    up: layer.getAttribute('data-card-up') === 'true',
    size: `${round(r.width)}×${round(r.height)}`,
    inner: parts.map(rel).join(' | '),
    picture: card.querySelector('[data-card-picture]')?.getAttribute('data-card-picture') ?? '',
    none: card.querySelector('.card-none')?.textContent?.trim() ?? '',
  };
}, CARD_PARTS);

/** The time of day in the server's time zone, as the dock's status writes it. */
async function clock(page: Page, us: number) {
  return page.evaluate(async (at) => {
    const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
    const parts = new Intl.DateTimeFormat('en-GB', { timeZone: info.timezone, hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' }).format(new Date(Math.floor(at / 1000)));
    return parts;
  }, us);
}

test.describe('recorded playback on the camera screen', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];
  let subOff: string;
  /** Camera 3's footage stops at `gap.fromUs` and starts again after `gap.toUs` (the camera was turned off between). */
  const gap = { fromUs: 0, toUs: 0 };

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(3);
    admin = await fixture.sessionCookie();
    ids = fixture.cameras.map((camera) => camera.id);
    // A camera whose sub stream records nothing: the card has no picture for it.
    const { main, sub } = fixture.cameras[0].config.endpoints;
    subOff = (await fixture.addCamera('Yard (main only)', { main: main!, sub: sub! }, 'continuous', 'off')).id;
    // A gap of about 8 s in camera 3's footage, 15 s after it began.
    await new Promise((resolve) => setTimeout(resolve, 15_000));
    gap.fromUs = Date.now() * 1_000;
    await fixture.updateCamera(2, { enabled: false });
    await new Promise((resolve) => setTimeout(resolve, 8_000));
    gap.toUs = Date.now() * 1_000;
    await fixture.updateCamera(2, { enabled: true });
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /** Opens camera `id` with the panel up at 5 min, once its footage is older than `ageUs`. */
  async function open(context: BrowserContext, page: Page, id: string, ageUs = 40 * S) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));
    await footageOlderThan(page, ageUs);
    // Keys go to the screen, not the slider.
    await page.locator('main[data-screen]').focus();
    return policy;
  }

  /** Lets go at `targetUs` and waits for the recorded picture there. */
  async function seekTo(page: Page, targetUs: number) {
    await dragTo(page, targetUs);
    await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
    return picture(page);
  }

  test('a release away from live shows the picture there: its time is the status time and the playhead; the picture before stays, a little dimmed, while the seek is pending', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    await startLog(page);
    const target = (await readout(page)).serverNowUs - 30 * S;
    const shown = await seekTo(page, target);
    expect(shown.kind).toBe('paused');
    // The playhead is on the picture on screen, and stays there.
    expect(shown.playheadUs).toBe(shown.pictureUs);
    await page.waitForTimeout(1_000);
    expect(await picture(page)).toEqual(shown);
    // The status says the picture's time; so does the overlay's chip.
    const text = await clock(page, shown.pictureUs);
    await expect(page.locator('[data-dock-time]')).toHaveText(text);
    await expect(page.locator('[data-state-chip] .words')).toHaveText(text);
    // One picture each way of the time let go at: `.` then `,` measure a picture's length here.
    const log = await playbackLog(page);
    const seeking = log.find((e) => e.kind === 'seeking')!;
    const asked = Number(seeking.playheadUs);
    await page.keyboard.press('.');
    await expect.poll(async () => (await picture(page)).pictureUs).toBeGreaterThan(shown.pictureUs);
    const onePicture = (await picture(page)).pictureUs - shown.pictureUs;
    expect(onePicture).toBeLessThan(S);
    expect(Math.abs(shown.pictureUs - asked)).toBeLessThanOrEqual(onePicture);
    // While the seek was pending the live picture stayed, a little dimmed, and the screen was never black.
    const pending = log.filter((e) => e.kind === 'seeking');
    expect(pending.length).toBeGreaterThan(0);
    for (const e of pending) expect(e.live).toBe('shown+pending');
    expect(neverBlack(log)).toEqual([]);
    // The loading line only for a seek pending past 250 ms.
    const start = log.indexOf(pending[0]);
    const end = log.findIndex((e, i) => i > start && e.kind !== 'seeking');
    const lasted = log[end].at - log[start].at;
    const loading = pending.filter((e) => e.message === 'loading');
    if (lasted < 200) expect(loading).toEqual([]);
    if (lasted > 400) expect(loading.length).toBeGreaterThan(0);
    for (const e of loading) expect(e.text).toMatch(/^Loading the picture at \d\d:\d\d:\d\d…$/);
    // Lanes: one recorded lane of the main stream and the card's sub-stream lane (the drag asked for card pictures);
    // no live lane; a decoder for each.
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[0])).toEqual(['archive main recorded', 'archive sub recorded']);
    expect((await readout(page)).census!.decoders).toBe(2);
    await policy('after a release');
  });

  test('a new drag cancels a pending seek: the picture on screen stays, and the release after it is the one shown', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    const now = (await readout(page)).serverNowUs;
    const first = await seekTo(page, now - 20 * S);
    // A release, and at once a new drag before its answer.
    await dragTo(page, now - 35 * S, { steps: 4 });
    const box = (await track(page).boundingBox())!;
    await page.mouse.move(box.x + box.width * 0.5, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width * 0.5 + 20, box.y + box.height / 2, { steps: 4 });
    const held: { kind: string; mains: number }[] = [];
    for (let i = 0; i < 8; i++) {
      const r = await readout(page);
      // The card's own lane is the main stream's where the sub stream has no footage, or its scrub was refused for
      // want of it: it is not the playback's.
      const cardMain = r.card.lane !== null && r.card.stream === 'main' ? 1 : 0;
      held.push({ kind: r.playback.kind, mains: lanesOf(r.census, ids[0]).filter((l) => l.includes('main')).length - cardMain });
      await page.waitForTimeout(60);
    }
    // While the new drag is held nothing is pending, and there is never more than one playback lane for the main stream.
    expect(held.filter((h) => h.kind === 'seeking')).toEqual([]);
    expect(held.every((h) => h.mains <= 1)).toBe(true);
    // The picture on screen is one the first or the second release found.
    const during = await picture(page);
    expect(during.pictureUs === first.pictureUs || Math.abs(during.pictureUs - (now - 35 * S)) < S).toBe(true);
    await page.waitForTimeout(150);
    await page.mouse.up();
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const last = await picture(page);
    const asked = (await readout(page)).playback;
    expect(last.playheadUs).toBe(last.pictureUs);
    expect(asked.pictureUs).toBe(last.pictureUs);
    expect(Math.abs(last.pictureUs - (now - 35 * S))).toBeGreaterThan(2 * S);
    await policy('after a cancelled seek');
  });

  test('the card shows sub-stream pictures from a lane of its own, one scrub in flight, and keeps its size; for a camera whose sub stream records nothing it shows the main stream’s', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    const now = (await readout(page)).serverNowUs;
    const steps: { size: string; inner: string; picture: string; inFlight: number; open: number; subs: number; decoders: number }[] = [];
    await dragTo(page, now - 40 * S, {
      steps: 6,
      hold: async () => {
        // Slowly on from there, measuring at each step.
        const box = (await track(page).boundingBox())!;
        const y = box.y + box.height / 2;
        for (let i = 0; i < 24; i++) {
          const r = await readout(page);
          const m = await measureCard(page);
          if (m?.up) {
            steps.push({
              size: m.size, inner: m.inner, picture: m.picture, inFlight: r.card.inFlight, open: r.card.asked - r.card.answered,
              subs: lanesOf(r.census, ids[0]).filter((l) => l === 'archive sub recorded').length, decoders: r.census?.decoders ?? 0,
            });
          }
          await page.mouse.move(box.x + box.width * 0.5 + (i % 2 === 0 ? 6 : -6) * (i + 1), y);
          await page.waitForTimeout(80);
        }
      },
    });
    expect(steps.length).toBeGreaterThan(10);
    // One size and one inner layout, the design table's, whatever the slot showed.
    expect([...new Set(steps.map((s) => s.size))]).toEqual([CARD.size]);
    expect([...new Set(steps.map((s) => s.inner))]).toEqual([CARD.inner]);
    // At most one scrub in flight, ever; the sub stream's lane is one lane.
    expect(steps.every((s) => s.inFlight <= 1 && s.open <= 1)).toBe(true);
    expect(steps.every((s) => s.subs <= 1)).toBe(true);
    expect(steps.some((s) => s.picture === 'picture')).toBe(true);
    const card = (await readout(page)).card;
    expect(card.asked).toBeGreaterThan(1);
    expect(card.answered).toBeGreaterThanOrEqual(card.asked - 1);
    // Go live lets the card's lane go.
    await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[0]), { timeout: 10_000 }).toEqual(['live main live']);
    expect((await readout(page)).card.lane).toBeNull();
    await policy('after the card');

    // The camera whose sub stream records nothing: the card's lane is the main stream's, and it shows its key pictures.
    await page.goto(`${fixture.origin}/camera/${subOff}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await footageOlderThan(page, 20 * S);
    await page.locator('main[data-screen]').focus();
    let said: Awaited<ReturnType<typeof measureCard>> = null;
    let lanes: string[] = [];
    await dragTo(page, (await readout(page)).serverNowUs - 15 * S, {
      hold: async () => {
        await expect.poll(async () => (await measureCard(page))?.picture, { timeout: 10_000 }).toBe('picture');
        said = await measureCard(page);
        lanes = lanesOf((await readout(page)).census, subOff);
      },
    });
    expect(said).toMatchObject({ size: CARD.size, inner: CARD.inner, none: '' });
    expect(lanes).toContain('archive main recorded');
    expect(lanes).not.toContain('archive sub recorded');
    await policy('after the card with no sub-stream footage');
  });

  test('play moves the picture time and the playhead together; pause stops them; `.` and `,` step one picture each way', async ({ context, page }) => {
    const policy = await open(context, page, ids[1], 50 * S);
    const start = await seekTo(page, (await readout(page)).serverNowUs - 40 * S);
    // The play button (a click), then Space.
    await page.locator('[data-camera-dock] [data-play="play"]').click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
    await expect(page.locator('[data-camera-dock] [data-play]')).toHaveAttribute('data-play', 'pause');
    await page.locator('main[data-screen]').focus();
    const samples: { pictureUs: number; playheadUs: number }[] = [];
    for (let i = 0; i < 6; i++) {
      await page.waitForTimeout(500);
      samples.push(await picture(page));
    }
    for (const s of samples) expect(s.playheadUs).toBe(s.pictureUs);
    for (let i = 1; i < samples.length; i++) expect(samples[i].pictureUs).toBeGreaterThanOrEqual(samples[i - 1].pictureUs);
    const moved = samples.at(-1)!.pictureUs - start.pictureUs;
    expect(moved).toBeGreaterThan(2 * S);
    expect(moved).toBeLessThan(4.5 * S);
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    // A pause lets the picture already on its way show (the lane pauses after it), then nothing moves.
    await page.waitForTimeout(400);
    const stopped = await picture(page);
    await page.waitForTimeout(1_000);
    expect(await picture(page)).toEqual(stopped);
    expect(stopped.playheadUs).toBe(stopped.pictureUs);
    // Step forward one picture, then back to the same one.
    await page.keyboard.press('.');
    await expect.poll(async () => (await picture(page)).pictureUs).toBeGreaterThan(stopped.pictureUs);
    const next = await picture(page);
    expect(next.pictureUs - stopped.pictureUs).toBeLessThan(S);
    expect(next.playheadUs).toBe(next.pictureUs);
    await page.keyboard.press(',');
    await expect.poll(async () => (await picture(page)).pictureUs).toBe(stopped.pictureUs);
    expect((await picture(page)).playheadUs).toBe(stopped.pictureUs);
    await page.keyboard.press(',');
    await expect.poll(async () => (await picture(page)).pictureUs).toBeLessThan(stopped.pictureUs);
    // Space again plays.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    // One recorded lane for the main stream all along, and no live one.
    expect(lanesOf((await readout(page)).census, ids[1]).filter((l) => l.includes('main'))).toEqual(['archive main recorded']);
    await policy('after play, pause and steps');
  });

  test('play into a gap shows the gap over the dimmed picture with the next footage, then plays on; a release in the gap waits there for play', async ({ context, page }) => {
    const policy = await open(context, page, ids[2], 60 * S);
    await startLog(page);
    await seekTo(page, gap.fromUs - 4 * S);
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    const inGap = (await readout(page)).playback;
    expect(inGap.gap!.playing).toBe(true);
    expect(inGap.gap!.nextUs).toBeGreaterThanOrEqual(gap.toUs - 2 * S);
    await expect(page.locator('[data-playback-message="gap"] .headline')).toHaveText(/^No recording at \d\d:\d\d:\d\d$/);
    await expect(page.locator('[data-playback-message="gap"] .detail')).toHaveText(/^Next footage \d\d:\d\d:\d\d$/);
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 5_000 });
    await expect.poll(async () => (await picture(page)).pictureUs).toBeGreaterThanOrEqual(inGap.gap!.nextUs!);
    const log = await playbackLog(page);
    const shownGap = log.filter((e) => e.kind === 'gap');
    expect(shownGap.length).toBeGreaterThan(0);
    for (const e of shownGap) expect(e.recorded).toBe('shown+dimmed');
    // The gap message showed for about 1.5 s.
    const from = log.indexOf(shownGap[0]);
    const to = log.findIndex((e, i) => i > from && e.kind !== 'gap');
    expect(log[to].at - log[from].at).toBeGreaterThan(1_200);
    expect(log[to].at - log[from].at).toBeLessThan(3_500);
    // A release in the gap: the gap state, paused, the playhead where it was let go, then play goes on from the next
    // footage.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    const at = gap.fromUs + 3 * S;
    await dragTo(page, at);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    const waiting = await readout(page);
    expect(waiting.playback.gap!.playing).toBe(false);
    expect(Math.abs(waiting.view.playheadUs - at)).toBeLessThan(S);
    expect(waiting.playback.playheadUs).toBe(waiting.view.playheadUs);
    await expect(page.locator('[data-playback-message="gap"] .detail')).toHaveText(/ · press play$/);
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
    await expect.poll(async () => (await picture(page)).pictureUs).toBeGreaterThanOrEqual(waiting.playback.gap!.nextUs!);
    await policy('after the gap');
  });

  test('a drag back past the oldest footage is held there, and letting go shows the oldest picture, paused', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    await startLog(page);
    const t = await readout(page);
    const oldest = t.earliestUs!;
    expect(oldest).not.toBeNull();
    // The oldest footage is inside the 5 min view: drag to a minute before it.
    expect(t.view.playheadUs - oldest).toBeLessThan(4 * 60 * S);
    await dragTo(page, oldest - 60 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const shown = await picture(page);
    expect(shown.pictureUs).toBeGreaterThanOrEqual(oldest);
    expect(shown.pictureUs - oldest).toBeLessThan(2 * S);
    expect(shown.playheadUs).toBe(shown.pictureUs);
    expect((await playbackLog(page)).filter((e) => e.kind === 'before-oldest' || e.message === 'before-oldest')).toEqual([]);
    await expect(page.locator('[data-go-oldest]')).toHaveCount(0);
    await policy('after the oldest footage');
  });

  test('play near now follows into live, leaving one main lane and one decoder; Go live turns live at once', async ({ context, page }) => {
    const policy = await open(context, page, ids[1], 20 * S);
    await startLog(page);
    // Space while live pauses on the picture of a moment ago.
    const now = (await readout(page)).serverNowUs;
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const paused = await picture(page);
    expect(now - paused.pictureUs).toBeLessThan(5 * S);
    // Play: it catches up with recording, follows, and the screen turns live on its own.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'live', { timeout: 30_000 });
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    const log = await playbackLog(page);
    expect(log.map((e) => e.kind)).toContain('following');
    // The last recorded picture stayed until the live picture replaced it: nothing black.
    expect(neverBlack(log)).toEqual([]);
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[1]), { timeout: 10_000 }).toEqual(['live main live']);
    expect((await readout(page)).census!.decoders).toBe(1);
    await expect(page.locator('[data-recorded-canvas]')).toHaveCount(0);

    // Go live from a recorded picture: live at once, and the recorded lane goes once live draws.
    await seekTo(page, (await readout(page)).serverNowUs - 15 * S);
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[1]).filter((l) => l.includes('main'))).toEqual(['archive main recorded']);
    await page.locator('[data-camera-dock] [data-go-live]').click();
    expect([await attr(page, 'data-timeline'), await attr(page, 'data-playback')]).toEqual(['live', 'live']);
    await expect(page.locator('[data-recorded-canvas]')).toHaveCount(0, { timeout: 3_500 });
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[1]), { timeout: 10_000 }).toEqual(['live main live']);
    expect((await readout(page)).census!.decoders).toBe(1);
    expect(neverBlack(await playbackLog(page))).toEqual([]);
    await policy('after following and Go live');
  });

  test('a pause past the server’s real 30 s idle close resumes from the same picture, with nothing seen of it', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0]);
    const paused = await seekTo(page, (await readout(page)).serverNowUs - 30 * S);
    await startLog(page);
    await expect.poll(async () => lanesOf((await readout(page)).census, ids[0]).filter((l) => l.includes('main')), { timeout: 45_000, intervals: [1_000] }).toEqual([]);
    expect(await picture(page)).toEqual(paused);
    const log = await playbackLog(page);
    expect(log.map((e) => [e.kind, e.message, e.recorded])).toEqual([['paused', '', 'shown']]);
    await page.keyboard.press(' ');
    await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(paused.pictureUs);
    const first = (await playbackLog(page)).find((e) => e.pictureUs !== String(paused.pictureUs))!;
    expect(Number(first.pictureUs) - paused.pictureUs).toBeLessThan(S);
    await policy('after the real idle close');
  });

  test('leaving the screen in each state leaves no lane, decoder, timer or listener behind', async ({ context, page }) => {
    test.setTimeout(240_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await page.waitForTimeout(1_500);
    const tiles = await page.locator('a.tile').evaluateAll((links) => links.map((a) => a.getAttribute('href')));
    // The media worker's lanes and decoders, on any screen.
    const census = async () => {
      const c = await page.evaluate(() => (window as TestWindow).swMediaCensus?.() ?? null);
      return c && { lanes: c.lanes.map((l) => `${l.camera} ${l.purpose} ${l.stream} ${l.kind}`).sort(), decoders: c.decoders };
    };
    const gridMedia = await census();
    expect(gridMedia?.lanes.length).toBe(4);
    const state = () => page.evaluate(() => {
      const r = (window as TestWindow).swRunning!;
      const counts = { ...r.listeners };
      if (counts['window:__playwright_global_listeners_check__']) {
        for (const type of ['__playwright_global_listeners_check__', 'auxclick', 'click', 'contextmenu', 'dblclick', 'mousedown', 'mousemove', 'mouseup', 'pointerdown', 'pointerup', 'touchcancel', 'touchend', 'touchstart']) counts[`window:${type}`] -= 1;
      }
      return { timers: [...r.timers], listeners: Object.fromEntries(Object.entries(counts).filter(([, n]) => n !== 0)) };
    });
    const before = await state();
    const left: string[] = [];
    const seen: string[] = [];
    const reach: Record<string, (page: Page) => Promise<void>> = {
      live: async () => {},
      seeking: async (p) => { await dragTo(p, (await readout(p)).serverNowUs - 30 * S); },
      paused: async (p) => { await seekTo(p, (await readout(p)).serverNowUs - 30 * S); },
      playing: async (p) => {
        await seekTo(p, (await readout(p)).serverNowUs - 30 * S);
        await p.keyboard.press(' ');
        await expect(screen(p)).toHaveAttribute('data-playback', 'playing');
      },
      gap: async (p) => { await seekTo(p, gap.fromUs + 3 * S); },
      following: async (p) => {
        await p.keyboard.press(' ');
        await expect(screen(p)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
        await p.keyboard.press(' ');
        await expect(screen(p)).toHaveAttribute('data-playback', /^(following|live)$/, { timeout: 15_000 });
      },
    };
    for (const [name, go] of Object.entries(reach)) {
      const camera = name === 'gap' ? ids[2] : ids[0];
      await page.keyboard.press(String(tiles.indexOf(`/camera/${camera}`) + 1));
      await expect(page).toHaveURL(`${fixture.origin}/camera/${camera}`);
      await drawing(page);
      await page.keyboard.press('t');
      await covered(page);
      await page.locator('[data-zoom-slider]').focus();
      await page.keyboard.press('End');
      await page.locator('main[data-screen]').focus();
      await go(page);
      // The census is posted when it changes, at most every 100 ms: the steady states are read once it has settled,
      // the passing ones (seeking, following) at once.
      if (name !== 'seeking' && name !== 'following') await page.waitForTimeout(1_200);
      const kind = await attr(page, 'data-playback');
      const media = (await readout(page)).census;
      left.push(`${name}:${kind}`);
      seen.push(`${name} (left as ${kind}): ${lanesOf(media, camera).join(', ') || 'none'}; decoders ${media?.decoders}`);
      const leaving = await state();
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-panel', /closing|down/);
      await page.keyboard.press('Escape');
      await expect(page).toHaveURL(`${fixture.origin}/`);
      await expect(page.locator('a.tile')).toHaveCount(4);
      await gridDrawing(page);
      await page.waitForTimeout(1_500);
      const after = await state();
      expect(await page.evaluate(() => ({ timeline: typeof (window as TestWindow).swCameraTimeline, screenTimers: (window as TestWindow).swCameraTimelineCounters?.screenTimersAlive })), name)
        .toEqual({ timeline: 'undefined', screenTimers: 0 });
      await expect(page.locator('[data-camera-screen], canvas[data-recorded-canvas], canvas.card-canvas')).toHaveCount(0);
      expect(after.listeners, name).toEqual(before.listeners);
      expect(after.timers.filter((id) => leaving.timers.includes(id) && !before.timers.includes(id)), name).toEqual([]);
      // The media worker's lanes and decoders are the grid's alone, as before the screen opened.
      await expect.poll(census, { message: name }).toEqual(gridMedia);
    }
    expect(left.map((l) => l.split(':')[0])).toEqual(Object.keys(reach));
    // The camera's lanes and the page's decoders in each state, as left (the grid's lanes had been
    // closed on arrival).
    console.log(`${test.info().project.name} lanes by state:\n  ${seen.join('\n  ')}`);
    await policy('after leaving in every state');
  });

  test('the card stays on the sub stream near now: a scrub past its lane’s recording window opens a fresh sub lane', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    // The card's lane is made during this drag; its recording window ends about then.
    await seekTo(page, (await readout(page)).serverNowUs - 40 * S);
    // Footage keeps arriving after the lane was made (less than the server's 30 s idle close of the lane).
    await page.waitForTimeout(20_000);
    // Dragged to 10 s before now, held: past the lane's window, and clear of the live snap (2% of 5 min).
    const target = (await readout(page)).serverNowUs - 10 * S;
    const seen: { stream: string; lane: number | null; pictureUs: number | null; noPicture: boolean; mains: number }[] = [];
    await dragTo(page, target, {
      up: false,
      hold: async () => {
        for (let i = 0; i < 25; i++) {
          const r = await readout(page);
          seen.push({ stream: r.card.stream, lane: r.card.lane, pictureUs: r.card.pictureUs, noPicture: r.card.noPicture,
            mains: lanesOf(r.census, ids[0]).filter((l) => l.includes('main')).length });
          await page.waitForTimeout(100);
        }
      },
    });
    // The card never went to the main stream: one main lane (the playback's), and the card's lane always the sub stream's.
    expect(seen.filter((x) => x.stream !== 'sub' || x.mains > 1), JSON.stringify(seen)).toEqual([]);
    // It ends with a sub-stream picture near the held time.
    const last = seen.at(-1)!;
    expect(last.noPicture).toBe(false);
    expect(last.pictureUs).not.toBeNull();
    expect(Math.abs(last.pictureUs! - target)).toBeLessThan(5 * S);
    await page.mouse.up();
    await policy('after the drag near now');
  });
});

test.describe('a long pause, with the server’s idle close shortened by its test switch', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'mixed', false, false, false, { serverEnv: { SW_TEST_LANE_IDLE_MS: '2000' } });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('a pause longer than the idle close resumes play and steps from exactly the same picture, with nothing seen of it', async ({ context, page }) => {
    test.setTimeout(150_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await footageOlderThan(page, 40 * S);
    await page.locator('main[data-screen]').focus();
    const now = (await readout(page)).serverNowUs;
    await dragTo(page, now - 30 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const paused = await picture(page);
    await startLog(page);
    for (const [action, key] of [['step', '.'], ['back', ','], ['play', ' ']] as const) {
      // The server closes the paused lane (and the card's) after 2 s; nothing changes on screen.
      await expect.poll(async () => lanesOf((await readout(page)).census, id).filter((l) => l.startsWith('archive')), { timeout: 15_000 }).toEqual([]);
      await page.waitForTimeout(1_000);
      const still = await picture(page);
      const log = await playbackLog(page);
      expect(log.filter((e) => e.message !== '' || e.recorded !== 'shown' || e.kind !== 'paused'), action).toEqual([]);
      if (action === 'step') {
        expect(still).toEqual(paused);
        await page.keyboard.press(key);
        await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(paused.pictureUs);
        expect((await picture(page)).pictureUs - paused.pictureUs).toBeLessThan(S);
      } else if (action === 'back') {
        await page.keyboard.press(key);
        await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBe(paused.pictureUs);
      } else {
        expect(still).toEqual(paused);
        await page.keyboard.press(key);
        await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(paused.pictureUs);
        const first = (await playbackLog(page)).find((e) => e.pictureUs !== String(paused.pictureUs))!;
        expect(Number(first.pictureUs) - paused.pictureUs).toBeLessThan(S);
        await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
      }
      await page.evaluate(() => { (window as TestWindow).swPlaybackLog!.length = 0; });
    }
    await policy('after the idle closes');
  });
});

test.describe('recorded playback with the server’s test analysis: boxes on recorded pictures', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true, serverEnv: { SW_TEST_LANE_IDLE_MS: '2000' } });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    // One object that does not move, for the whole run. The server stores its samples about a second apart and sends a
    // recorded picture the samples up to it; a moving box is drawn at most 600 ms past its last measured sample, so a
    // still picture between two samples could rightly have none. A still track is held at its last measured box once it
    // has kept still for 30 s, so from then on every recorded picture has its box (drawn faint).
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([{ from_us: t0, to_us: t0 + 900 * S, from: [0.4, 0.4, 0.15, 0.3], to: [0.4, 0.4, 0.15, 0.3] }]);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  // The stored boxes of a recorded picture come within a millisecond of it here (the store has them in memory), before
  // the picture is decoded, so every picture is painted with its box the first time and none is painted again: this
  // checks that a still picture has its box and that nothing is painted again without new boxes. The repaint for boxes
  // that come after their picture is in archive-client.test.ts.
  test('a still recorded picture has its box at once; seek, scrub, pause, step, the idle close and following into live bring no epoch error', async ({ context, page }) => {
    test.setTimeout(180_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    // Every time sought below is more than 30 s into the object's stillness.
    await footageOlderThan(page, 75 * S);
    await page.locator('main[data-screen]').focus();
    await startLog(page);
    const failed = async () => (await playbackLog(page)).filter((e) => e.kind === 'failed' || e.message === 'failed');
    const settled = async (where: string) => {
      const r = await readout(page);
      expect(r.playback.kind, where).not.toBe('failed');
      expect(r.playback.error, where).toBe('');
      expect(await failed(), where).toEqual([]);
    };
    /** The still picture on screen has the scripted object's box, and is not painted again while nothing comes. */
    const boxed = async (where: string) => {
      await expect.poll(async () => (await readout(page)).playback.boxes, { timeout: 5_000, message: where }).toBe(1);
      const before = (await readout(page)).playback.repaints;
      await page.waitForTimeout(800);
      const after = await readout(page);
      expect([after.playback.boxes, after.playback.repaints], where).toEqual([1, before]);
      await settled(where);
    };

    // Seeks into the object's walk.
    const now = (await readout(page)).serverNowUs;
    for (const back of [30, 22, 26]) {
      await dragTo(page, now - back * S);
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await boxed(`seek ${back} s back`);
    }

    // A scrub with the card (the sub stream's lane, with its own boxes), a little to and fro at its end, then the release.
    {
      const t = await readout(page);
      const dx = ((t.view.playheadUs - (now - 34 * S)) * t.view.widthPx) / t.view.spanUs;
      const box = (await track(page).boundingBox())!;
      const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
      const y = box.y + box.height / 2;
      await page.mouse.move(x, y);
      await page.mouse.down();
      for (let i = 1; i <= 6; i++) await page.mouse.move(x + (dx * i) / 6, y);
      for (let i = 0; i < 10; i++) {
        await page.mouse.move(x + dx + (i % 2 === 0 ? 6 : -6), y);
        await page.waitForTimeout(80);
      }
      await page.mouse.move(x + dx, y);
      await page.waitForTimeout(150);
      await page.mouse.up();
    }
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    await boxed('after a scrub');

    // Play, pause, and a step each way.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    await page.waitForTimeout(1_500);
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await boxed('after a pause');
    const paused = await picture(page);
    await page.keyboard.press('.');
    await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(paused.pictureUs);
    await boxed('after a step forward');
    await page.keyboard.press(',');
    await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBe(paused.pictureUs);
    await boxed('after a step back');

    // The server's idle close (2 s here) of the paused lanes, then play from the same picture.
    await expect.poll(async () => lanesOf((await readout(page)).census, id).filter((l) => l.startsWith('archive')), { timeout: 15_000 }).toEqual([]);
    await page.keyboard.press(' ');
    await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(paused.pictureUs);
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await boxed('after the idle close');

    // Live, Space pauses a moment back; play catches up, follows, and the recorded lane ends as the screen turns live.
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'live');
    await expect.poll(async () => lanesOf((await readout(page)).census, id), { timeout: 10_000 }).toEqual(['live main live']);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'live', { timeout: 30_000 });
    expect((await playbackLog(page)).map((e) => e.kind)).toContain('following');
    await expect.poll(async () => lanesOf((await readout(page)).census, id), { timeout: 10_000 }).toEqual(['live main live']);
    expect(await failed()).toEqual([]);
    await policy('after boxes on recorded pictures');
  });

  // A picture paused within the last few seconds gets its boxes as soon as the store has them. The recorded lane
  // used to read samples only once they were 3 s old, and a pause dropped what it had not sent. The box here moves (so
  // only the samples around the picture can draw it): Space from live (a seek 1.5 s back), a step back, and a pause of
  // play at ½×, which never catches up with live.
  test('a picture paused near live has its box before it is 3 s old: from live, after a step, and after pausing play (the pause’s box comes from records after its Accepted)', async ({ context, page }) => {
    test.setTimeout(120_000);
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const box = (x: number): [number, number, number, number] => [x, 0.4, 0.15, 0.3];
    // From the still box's place, so the tracker carries on with its track (a box starting elsewhere would leave the
    // still track held for up to 10 s beside it); then across and back every 10 s.
    await fixture.scriptAnalysis([
      { from_us: t0, to_us: t0 + 5 * S, from: box(0.4), to: box(0.6) },
      ...Array.from({ length: 30 }, (_, i) => ({
        from_us: t0 + 5 * S + i * 10 * S, to_us: t0 + 5 * S + (i + 1) * 10 * S, from: box(i % 2 ? 0.1 : 0.6), to: box(i % 2 ? 0.6 : 0.1),
      })),
    ]);
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      await page.setViewportSize({ width: 1440, height: 900 });
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await covered(page);
      // The store holds the moving box at the detector's rate: while the tracker still takes the creeping box for the
      // still object it stores a sample only as it moves on (about a second apart here), and a recorded picture between
      // two of those rightly has no box (a moving box is drawn at most 600 ms past its last sample, as far from now).
      type Stored = { tracks: { id: string; samples: number[][] }[] };
      const stored = (from: number, to: number) => fixture.api<Stored>('GET', `/cameras/${id}/tracks?start_us=${from}&end_us=${to}`);
      await expect.poll(async () => {
        const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
        const { value } = await stored(now - 3 * S, now - S);
        return Math.max(0, ...value.tracks.map((t) => t.samples.length));
      }, { timeout: 30_000, intervals: [500], message: 'the moving box stored at the detector’s rate' }).toBeGreaterThanOrEqual(10);
      const liveBoxes = () => page.evaluate(() => (window as Window & {
        swCameraPicture?: () => { stats: { boxes?: { drawn: number; faint: number } } | null };
      }).swCameraPicture?.().stats?.boxes ?? null);
      await expect.poll(async () => { const b = await liveBoxes(); return b && [b.drawn, b.faint]; }, { timeout: 20_000, message: 'the live view draws the moving box' }).toEqual([1, 0]);
      await page.locator('main[data-screen]').focus();
      await startLog(page);
      /**
       * The store has the samples by now: the box comes with the picture or a moment after it (the old rule needed more
       * than a second here, until the picture was 3 s old). Watched for 3 s, so a failure says what came and when.
       */
      const boxedYoung = async (where: string) => {
        await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
        const seen: string[] = [];
        const start = Date.now();
        let first: { afterMs: number; ageUs: number } | undefined;
        while (!first && Date.now() - start < 3_000) {
          const r = await readout(page);
          const ageUs = r.serverNowUs - (r.playback.pictureUs ?? NaN);
          seen.push(`+${Date.now() - start} ms: ${r.playback.kind}, ${r.playback.boxes} boxes, ${Math.round(ageUs / 1000)} ms old`);
          if (r.playback.boxes === 1) first = { afterMs: Date.now() - start, ageUs };
          else await page.waitForTimeout(50);
        }
        let log = `${where}: ${seen.join('; ')}`;
        if (!first || first.afterMs > 1_000) {
          // What the server's store holds around the picture: the samples recorded playback draws.
          const at = (await readout(page)).playback.pictureUs ?? 0;
          const around = await stored(at - 2 * S, at + 2 * S);
          log += ` | stored within 2 s of the picture: ${around.value.tracks.map((t) =>
            `${t.id.slice(-4)} at ${t.samples.map((x) => Math.round((x[0] - at) / 1000)).join(',')} ms`).join('; ') || 'none'}`;
        }
        expect(first, log).toBeDefined();
        expect(first!.afterMs, log).toBeLessThanOrEqual(1_000);
        expect(first!.ageUs, log).toBeLessThan(3 * S);
        const r = await readout(page);
        expect([r.playback.kind, r.playback.error], where).toEqual(['paused', '']);
      };

      await page.keyboard.press(' ');
      await boxedYoung('Space from live');
      const paused = await picture(page);
      await page.keyboard.press(',');
      await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeLessThan(paused.pictureUs);
      await boxedYoung('a step back');

      await page.locator('[data-camera-dock] [data-go-live]').click();
      await expect(screen(page)).toHaveAttribute('data-playback', 'live');
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press(' ');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      // J plays at ½× from the paused picture, near live: a playing lane sends only samples 3 s old, so the pictures it
      // shows after its first ones have no box.
      const from = (await picture(page)).pictureUs;
      await page.keyboard.press('j');
      await expect.poll(async () => {
        const r = await readout(page);
        return r.playback.kind === 'playing' && (r.playback.pictureUs ?? 0) > from && r.playback.boxes === 0;
      }, { timeout: 10_000, intervals: [20], message: 'a new picture played near live with no box yet' }).toBe(true);
      // Space pauses it. The box must come from a Tracks record of the paused epoch that arrived after the pause's
      // Accepted: the picture had no box from everything that came before that record, and is painted
      // again with it. A box whose record came before the reply fails here.
      const before = await readout(page);
      await page.keyboard.press(' ');
      const seen: string[] = [];
      const start = Date.now();
      let accepted: number | undefined;
      let boxed: { afterMs: number; ageUs: number; pictureUs: number | null; repaints: number; afterPause: Readout['playback']['afterPause'] } | undefined;
      while (!boxed && Date.now() - start < 3_000) {
        const r = await readout(page);
        const ageUs = r.serverNowUs - (r.playback.pictureUs ?? NaN);
        seen.push(`+${Date.now() - start} ms: ${r.playback.kind}/${r.playback.phase}, picture ${r.playback.pictureUs}, ${r.playback.boxes} boxes, ` +
          `${r.playback.repaints} repaints, after the reply ${JSON.stringify(r.playback.afterPause)}, ${Math.round(ageUs / 1000)} ms old`);
        if (r.playback.phase === 'paused') accepted ??= Date.now() - start;
        if (r.playback.boxes === 1) {
          boxed = { afterMs: Date.now() - start, ageUs, pictureUs: r.playback.pictureUs, repaints: r.playback.repaints, afterPause: r.playback.afterPause };
        }
        else await page.waitForTimeout(20);
      }
      const log = `a pause of play at ½× (picture ${before.playback.pictureUs}, ${before.playback.repaints} repaints before): ${seen.join('; ')}`;
      expect(boxed, log).toBeDefined();
      expect(accepted, `${log}: a box before the pause's Accepted`).toBeDefined();
      // A box first seen with Accepted in the same look came by a repaint of the paused picture (below), not with a
      // picture painted before it.
      expect(boxed!.afterMs, log).toBeLessThanOrEqual(1_000);
      expect(boxed!.ageUs, log).toBeLessThan(3 * S);
      expect(boxed!.repaints, log).toBeGreaterThan(before.playback.repaints);
      // Records of the paused epoch arrived after the reply, and before the first of them the picture had no box.
      expect(boxed!.afterPause, log).toMatchObject({ boxesBefore: 0 });
      expect(boxed!.afterPause!.records, log).toBeGreaterThanOrEqual(1);
      const after = await readout(page);
      expect([after.playback.kind, after.playback.error], 'a pause of play at ½×').toEqual(['paused', '']);
      // The picture painted again is the one paused: no picture was painted once the box was on screen.
      expect(after.playback.pictureUs, log).toBe(boxed!.pictureUs);

      expect((await playbackLog(page)).filter((e) => e.kind === 'failed' || e.message === 'failed')).toEqual([]);
      await page.locator('[data-camera-dock] [data-go-live]').click();
      await expect(screen(page)).toHaveAttribute('data-playback', 'live');
      await policy('after boxes on pictures paused near live');
    } finally {
      await fixture.scriptAnalysis([{ from_us: t0, to_us: t0 + 900 * S, from: [0.4, 0.4, 0.15, 0.3], to: [0.4, 0.4, 0.15, 0.3] }]);
    }
  });
});

// Its own server, so the incident of the car that drives off reaches no other test's events list.
test.describe('recorded playback with the server’s test analysis: parked cars whose tracks have ended', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
  });

  test.afterAll(async () => { await fixture?.close(); });

  // Parked replay: two cars parked for 50 s, played back once their
  // tracks have ended, so the page's mirror knows neither. The store keeps a parked car's samples only every 5 s, and a
  // seek's seed gives each track one sample before the key: by those alone a paused picture had no box and play drew
  // the cars bright around each sample and nothing for about 4 s of every 5. The server now marks each sample stored
  // while its track was still and the recorded lane sends operation 6 after it, seed included. One car drives off in
  // view, the other leaves the picture where it stands; a third crosses to and fro the whole time, and is never faint.
  // The boxes are the scripted detector's, written by the test; nothing here looks at a picture.
  test('a parked car whose track has ended is drawn faint from the first picture after a seek and does not blink while playing; a moving car never faint (parked replay)', async ({ context, page }) => {
    test.setTimeout(240_000);
    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us + S;
    const left: [number, number, number, number] = [0.1, 0.55, 0.15, 0.3];
    const right: [number, number, number, number] = [0.65, 0.1, 0.15, 0.25];
    const lane = (x: number): [number, number, number, number] => [x, 0.38, 0.1, 0.12];
    await fixture.scriptAnalysis([
      { from_us: t0, to_us: t0 + 50 * S, from: left, to: left },
      // It pulls away as a car does, slowly at first: one that jumps off its place is taken for another car (the still gate).
      { from_us: t0 + 50 * S + 1, to_us: t0 + 52 * S, from: left, to: [0.14, 0.55, 0.15, 0.3] },
      { from_us: t0 + 52 * S + 1, to_us: t0 + 54 * S, from: [0.14, 0.55, 0.15, 0.3], to: [0.27, 0.55, 0.15, 0.3] },
      { from_us: t0 + 54 * S + 1, to_us: t0 + 58 * S, from: [0.27, 0.55, 0.15, 0.3], to: [0.75, 0.55, 0.15, 0.3] },
      { from_us: t0, to_us: t0 + 50 * S, from: right, to: right },
      // The moving car, across and back every 8 s until 48 s: in the parked stretch, out of the way of both.
      ...Array.from({ length: 6 }, (_, i) => ({
        from_us: t0 + i * 8 * S + (i ? 1 : 0), to_us: t0 + (i + 1) * 8 * S, from: lane(i % 2 ? 0.8 : 0.05), to: lane(i % 2 ? 0.05 : 0.8),
      })),
    ]);
    try {
      // All three tracks ended and stored; the parked ones with samples about 5 s apart while parked.
      type StoredTrack = { id: string; end_us: number | null; samples: number[][] };
      let parked: StoredTrack[] = [];
      let moving: StoredTrack[] = [];
      await expect.poll(async () => {
        const { value } = await fixture.api<{ tracks: StoredTrack[] }>('GET', `/cameras/${id}/tracks?start_us=${t0}&end_us=${t0 + 80 * S}`);
        const inStretch = value.tracks.filter((t) => t.samples.some(([at]) => at >= t0 + 20 * S && at <= t0 + 45 * S));
        const xs = (t: StoredTrack) => t.samples.filter(([at]) => at >= t0 + 20 * S && at <= t0 + 45 * S).map(([, x]) => x);
        parked = inStretch.filter((t) => Math.max(...xs(t)) - Math.min(...xs(t)) < 0.01 * 65535);
        // Every other track the fixture made in the span: the car crossing to and fro, whatever IDs it had.
        moving = value.tracks.filter((t) => !parked.includes(t));
        return parked.length === 2 && moving.length >= 1 && [...parked, ...moving].every((t) => t.end_us !== null);
      }, { timeout: 120_000, intervals: [1_000], message: 'two parked tracks and a moving one, ended and stored' }).toBe(true);
      const [goes, stays] = [...parked].sort((a, b) => a.samples[0][1] - b.samples[0][1]);
      const gaps = (t: StoredTrack) => t.samples.filter(([at]) => at >= t0 + 32 * S && at <= t0 + 49 * S).map(([at], i, all) => i ? at - all[i - 1][0] : 0).slice(1);
      const story = `left ${JSON.stringify({ end: goes.end_us! - t0, gaps: gaps(goes) })}, right ${JSON.stringify({ end: stays.end_us! - t0, gaps: gaps(stays) })} (µs after t0)`;
      // Stored about 5 s apart while parked: what made the cars blink.
      expect(Math.min(...gaps(goes), ...gaps(stays)), story).toBeGreaterThanOrEqual(4 * S);
      const ended = Math.max(goes.end_us!, stays.end_us!, ...moving.map((t) => t.end_us!));

      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      await page.setViewportSize({ width: 1440, height: 900 });
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await covered(page);
      await page.locator('[data-zoom-slider]').focus();
      await page.keyboard.press('End');
      await page.locator('main[data-screen]').focus();

      // Every paint of a recorded picture, as the media worker made it (test build only): the picture's time and each
      // box drawn, by track ID and faint or bright. Taken from before the seek, so a picture's first entry is its first
      // paint, and a repaint shows as a later entry for the same picture.
      type Paint = { ptsUs: number; boxes: { id: string; faint: boolean }[] };
      // The log is bounded; a paint it let go would leave the evidence incomplete, so none may be.
      const paints = async () => {
        const { taken, dropped } = await page.evaluate(() => {
          const w = window as unknown as { swRecordedPaints?: { paints: Paint[]; entries: number; dropped: number } };
          const log = w.swRecordedPaints;
          if (!log) return { taken: [], dropped: 0 };
          const kept = { taken: log.paints.splice(0), dropped: log.dropped };
          log.entries = 0;
          log.dropped = 0;
          return kept;
        });
        expect(dropped, 'paints the log let go').toBe(0);
        return taken;
      };
      await paints();
      const parkedIds = new Set([goes.id, stays.id]);
      const faintOf = (p: Paint, id: string) => p.boxes.find((box) => box.id === id)?.faint;
      const brightElse = (p: Paint) => p.boxes.every((box) => parkedIds.has(box.id) || !box.faint);
      // The moving track the store has at a picture's time (between its first and last samples), and the pictures up to
      // the last moving sample on which it is not drawn, or not bright.
      const movingAt = (at: number) => moving.filter((t) => t.samples[0][0] < at && at <= t.samples.at(-1)![0]);
      const movingEnd = Math.max(...moving.map((t) => t.samples.at(-1)![0]));
      const movingMissed = (list: Paint[]) => list.filter((p) => p.ptsUs <= movingEnd).filter((p) => {
        const expected = movingAt(p.ptsUs);
        return expected.length !== 1 || faintOf(p, expected[0].id) !== false;
      }).map((p) => `${show([p])} (moving ${movingAt(p.ptsUs).map((t) => t.id).join(', ') || 'none'})`);
      const show = (list: Paint[]) => list.map((p) => `${((p.ptsUs - t0) / S).toFixed(2)} s: ${p.boxes.map((box) =>
        `${box.id === goes.id ? 'L' : box.id === stays.id ? 'R' : 'M'}${box.faint ? '·' : ''}`).join('')}`).join(', ');

      // A seek 34.5 s into the stretch, in the 5 s after the store began keeping a sample only every 5 s: the sought
      // picture, as first painted, has both parked cars faint and anything else bright, and is never painted again.
      await dragTo(page, t0 + 34.5 * S);
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      const first = await picture(page);
      expect(first.pictureUs - t0, 'the sought picture is in the parked stretch').toBeGreaterThanOrEqual(32 * S);
      expect(first.pictureUs - t0, 'the sought picture is in the parked stretch').toBeLessThanOrEqual(37 * S);
      await page.waitForTimeout(1_000);
      const sought = (await paints()).filter((p) => p.ptsUs === first.pictureUs);
      expect(sought.length, `never painted again: ${show(sought)}`).toBe(1);
      expect([faintOf(sought[0], goes.id), faintOf(sought[0], stays.id)], `as first painted: ${show(sought)}`).toEqual([true, true]);
      expect(brightElse(sought[0]), `as first painted: ${show(sought)}`).toBe(true);
      expect(movingMissed(sought), `as first painted: ${show(sought)}`).toEqual([]);

      // Played on.
      await page.keyboard.press(' ');
      await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
      await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 40_000, intervals: [250], message: 'played past both ends' })
        .toBeGreaterThan(ended + 2 * S);
      await page.keyboard.press(' ');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
      await page.waitForTimeout(500);
      const log = await paints();
      const line = show(log);
      // Parked, from the first picture played to the last one before the left car sets off or the right car's track
      // ends (it leaves unseen, so its stored end is its last measurement, which a parked car's sparse schedule can put
      // a few seconds before 50 s): both parked cars faint in every picture painted, and every other box bright.
      const parkedEnd = Math.min(t0 + 49.5 * S, stays.end_us!);
      const parkedPictures = log.filter((p) => p.ptsUs > first.pictureUs && p.ptsUs < parkedEnd);
      expect(parkedPictures.at(-1)!.ptsUs - parkedPictures[0].ptsUs, `${story}; ${line}`).toBeGreaterThanOrEqual(10 * S);
      expect(parkedPictures.filter((p) => faintOf(p, goes.id) !== true || faintOf(p, stays.id) !== true || !brightElse(p)).map((p) => show([p])), `${story}; ${line}`).toEqual([]);
      // The moving car, by the ID it has in the store at the time, is drawn and bright in every one up to its last
      // sample.
      expect(parkedPictures.filter((p) => p.ptsUs <= movingEnd).length, line).toBeGreaterThan(0);
      expect(movingMissed(parkedPictures), line).toEqual([]);
      // The left car drives off: its box is bright on the way, and once every track has ended no box is left.
      expect(log.some((p) => p.ptsUs > t0 + 51 * S && p.ptsUs < goes.end_us! && faintOf(p, goes.id) === false), line).toBe(true);
      expect(log.filter((p) => p.ptsUs > ended + S).every((p) => p.boxes.length === 0), line).toBe(true);

      const r = await readout(page);
      expect([r.playback.kind, r.playback.error]).toEqual(['paused', '']);
      await page.locator('[data-camera-dock] [data-go-live]').click();
      await expect(screen(page)).toHaveAttribute('data-playback', 'live');
      await policy('after parked cars on recorded pictures');
    } finally {
      await fixture.scriptAnalysis([]);
    }
  });
});
