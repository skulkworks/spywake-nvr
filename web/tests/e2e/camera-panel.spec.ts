import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The camera screen's panel and its timeline dock, against a server with simulated cameras. Every
// context goes through useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts),
// so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture of a camera: every
// assertion is on numbers and words read in the page (the screen's data attributes, its timeline readout and
// counters, element geometry and text).
//
// Input: mouse moves, presses, drags and the wheel, key presses and touchscreen taps are real browser input
// (Playwright's mouse, keyboard and touchscreen) in both browsers. Only the reduced-motion preference is emulated.

type TimelineReadout = {
  loader: boolean; requests: number; inFlight: number; status: string; failedDays: string[]; daysLoaded: number;
  earliestUs: number | null; noFootage: boolean; runsInView: number; lastRunEndUs: number | null; serverNowUs: number; live: boolean;
  view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number }; nowUs: number;
};
type Counters = {
  loadersMade: number; loadersDisposed: number; requestsStarted: number; requestsSettled: number; requestsAborted: number; timersAlive: number;
  screenTimersAlive: number;
};
type Running = { frames: Set<number>; timers: Set<number>; listeners: Record<string, number>; observers: number };
type TestWindow = Window & {
  swCameraTimeline?: () => TimelineReadout;
  swCameraTimelineCounters?: Counters;
  swCameraPicture?: () => { stats: { drawn: number } | null };
  swRunning?: Running;
  swPanelLog?: { phase: string; at: number; animations: number }[];
  __cspViolations?: string[];
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const dock = (page: Page) => page.locator('[data-camera-dock]');
const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');

const timeline = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null);
const counters = (page: Page) => page.evaluate(() => ({ ...(window as TestWindow).swCameraTimelineCounters! }));
const attr = async (page: Page, name: string) => (await screen(page).getAttribute(name)) ?? '';

/** Waits until the screen's picture is drawing. */
async function drawing(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
}

/**
 * Waits until every grid tile is drawing: the grid's media socket is open before the grid is left (WebKit says so in
 * the console when a socket still connecting is closed, as camera.spec notes).
 */
async function gridDrawing(page: Page) {
  await expect.poll(() => page.evaluate(() => {
    const tiles = (window as Window & { swGridPictures?: () => { cameras: Record<string, { stats: { drawn: number } | null }> } }).swGridPictures?.().cameras ?? {};
    const all = Object.values(tiles);
    return all.length > 0 && all.every((tile) => (tile.stats?.drawn ?? 0) >= 3);
  }), { timeout: 30_000, message: 'grid tiles not drawing' }).toBe(true);
}

/** Waits until the dock's track shows coverage from the server: a day loaded and runs in view. */
async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await timeline(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
}

/** Waits until the camera's oldest footage is at least `ageUs` old, so a drag back can leave the snap to live. */
async function footageOlderThan(page: Page, ageUs: number) {
  await expect.poll(async () => {
    const t = await timeline(page);
    return t?.earliestUs == null ? 0 : t.nowUs - t.earliestUs;
  }, { timeout: 60_000, message: 'the footage is not getting older' }).toBeGreaterThan(ageUs);
}

/**
 * Collects content-policy violations, page errors and console errors from before the first page load, as camera.spec
 * does; and counts, from before the first page load, the animation frames asked for and not yet run, the timers
 * pending, the listeners on the window and the document by type, and the resize observers watching anything, so a
 * test can tell nothing outlives the camera screen.
 */
async function watch(page: Page, refusedCoverage: readonly number[] = [], signedOut = false) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() !== 'error') return;
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    if (failed && refusedCoverage.includes(Number(failed[1])) && message.location().url.includes('/v0/coverage?')) return;
    // A session ended on purpose: the server's 401s.
    if (failed && signedOut && failed[1] === '401' && message.location().url.includes('/v0/')) return;
    errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    const running: Running = { frames: new Set(), timers: new Set(), listeners: {}, observers: 0 };
    w.swRunning = running;
    const raf = window.requestAnimationFrame.bind(window);
    const caf = window.cancelAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) => {
      const id = raf((t) => { running.frames.delete(id); cb(t); });
      running.frames.add(id);
      return id;
    };
    window.cancelAnimationFrame = (id) => { running.frames.delete(id); caf(id); };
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
    const Observer = window.ResizeObserver;
    window.ResizeObserver = class extends Observer {
      private watching = 0;
      observe(target: Element, options?: ResizeObserverOptions) {
        if (this.watching++ === 0) running.observers++;
        super.observe(target, options);
      }
      unobserve(target: Element) {
        if (this.watching > 0 && --this.watching === 0) running.observers--;
        super.unobserve(target);
      }
      disconnect() {
        if (this.watching > 0) running.observers--;
        this.watching = 0;
        super.disconnect();
      }
    };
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

/** Records each `data-panel` the screen takes, with the page's time. */
async function logPanel(page: Page) {
  await page.evaluate(() => {
    const w = window as TestWindow;
    const root = document.querySelector('[data-camera-screen]')!;
    const log: { phase: string; at: number; animations: number }[] = [];
    w.swPanelLog = log;
    new MutationObserver(() => {
      const phase = root.getAttribute('data-panel') ?? '';
      // With each phase, the animations running on the dock as it begins.
      const animations = document.querySelector('[data-dock]')?.getAnimations().length ?? 0;
      if (log.at(-1)?.phase !== phase) log.push({ phase, at: performance.now(), animations });
    }).observe(root, { attributes: true, attributeFilter: ['data-panel'] });
  });
}
const panelLog = (page: Page) => page.evaluate(() => (window as TestWindow).swPanelLog ?? []);

type Rect = { x: number; y: number; w: number; h: number };
async function boxes(page: Page) {
  return page.evaluate(() => {
    const rect = (e: Element | null): Rect | null => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: r.x, y: r.y, w: r.width, h: r.height };
    };
    const q = (s: string) => document.querySelector(`[data-camera-screen] ${s}`);
    return {
      window: { w: window.innerWidth, h: window.innerHeight },
      stage: rect(q('.stage'))!,
      dock: rect(q('[data-dock]'))!,
      // The dock's rows as laid out, in CSS pixels: a row of no height is a dead row, with a gap for nothing.
      rows: getComputedStyle(q('[data-camera-dock]')!).gridTemplateRows.split(' ').map(parseFloat),
      events: rect(q('[data-events]'))!,
      canvas: rect(q('canvas')),
      controls: [...document.querySelectorAll('[data-camera-dock] button, [data-camera-dock] input, [data-timeline-button]')]
        .filter((e) => getComputedStyle(e).display !== 'none')
        .map((e) => {
          const r = e.getBoundingClientRect();
          return { name: e.getAttribute('aria-label') ?? e.textContent?.trim() ?? '', w: r.width, h: r.height };
        }),
    };
  });
}

/** A mouse drag on the track from the playhead by `dx` CSS pixels (right is back in time), released at the end. */
async function dragTrack(page: Page, dx: number, during?: () => Promise<void>) {
  const box = (await track(page).boundingBox())!;
  const x = box.x + box.width * 0.75;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx / 2, y, { steps: 6 });
  await page.mouse.move(x + dx, y, { steps: 6 });
  await during?.();
  await page.mouse.up();
}

test.describe('the camera screen’s panel and timeline dock', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];
  let offId: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(3);
    admin = await fixture.sessionCookie();
    ids = fixture.cameras.map((camera) => camera.id);
    // A camera with recording off: the first camera's endpoints, live only.
    const { main, sub } = fixture.cameras[0].config.endpoints;
    offId = (await fixture.addCamera('Porch (live only)', { main: main!, sub: sub! }, 'off')).id;
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  test('comes up and goes down by T and the timeline button, never by a click on the picture; the address says so, written in place', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await page.locator(`a.tile[href="/camera/${ids[0]}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    const steps = await page.evaluate(() => history.length);
    expect(await attr(page, 'data-panel')).toBe('down');
    expect(await dock(page).count()).toBe(0);
    // Focus is on the screen's main element on arrival.
    expect(await page.evaluate(() => document.activeElement?.matches('main[data-screen]'))).toBe(true);

    // A click on the picture does nothing (a finger's tap does: "phone portrait" below).
    const stage = (await page.locator('[data-camera-screen] .stage').boundingBox())!;
    await page.mouse.click(stage.x + stage.width / 2, stage.y + stage.height / 2);
    await page.waitForTimeout(600);
    expect(await attr(page, 'data-panel')).toBe('down');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await expect(dock(page)).toHaveCount(1);
    await expect(page.locator('[data-timeline-button]')).toHaveAttribute('aria-label', 'Hide timeline');
    // The overlay stays with the panel up on a desktop.
    await page.waitForTimeout(4_500);
    expect(await attr(page, 'data-overlay')).toBe('shown');

    // Neither a click nor a drag on the picture takes it down.
    await page.mouse.click(stage.x + 200, stage.y + 200);
    await page.waitForTimeout(400);
    await page.mouse.move(stage.x + 200, stage.y + 200);
    await page.mouse.down();
    await page.mouse.move(stage.x + 300, stage.y + 220, { steps: 5 });
    await page.mouse.up();
    await page.waitForTimeout(400);
    expect(await attr(page, 'data-panel')).toBe('up');

    // T takes it down; focus stays where it was.
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    expect(await page.evaluate(() => document.activeElement?.matches('main[data-screen]'))).toBe(true);
    await page.keyboard.press('T');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');

    // The timeline button takes it down and brings it up; focus stays on the button.
    await page.locator('[data-timeline-button]').click();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page.locator('[data-timeline-button]')).toHaveAttribute('aria-label', 'Show timeline');
    await page.locator('[data-timeline-button]').click();
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    // Focus does not move with the panel: Chrome focuses a button on a click, WebKit does not, and the panel coming
    // up moves it nowhere either way.
    const focused = await page.evaluate(() => ({ button: document.activeElement?.hasAttribute('data-timeline-button'), inDock: document.activeElement?.closest('[data-dock]') != null }));
    expect(focused).toEqual({ button: browserName !== 'webkit', inDock: false });

    // Every change was written in place: no new history entries, and one step back reaches the grid.
    expect(await page.evaluate(() => history.length)).toBe(steps);
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await policy('after the panel');
  });

  test('a camera opened with panel=1 opens with it up; Esc takes the panel down first, then goes to the grid; focus in the dock moves to the timeline button', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[1]}?panel=1`);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await logPanel(page);
    expect(await panelLog(page)).toEqual([]);
    await drawing(page);
    // Focus in the dock (the zoom slider), then Esc: the panel goes down and focus moves to the timeline button.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    expect(await page.evaluate(() => document.activeElement?.hasAttribute('data-timeline-button'))).toBe(true);
    // Esc again goes to the grid.
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await policy('after Esc');
  });

  test('takes 260 ms to come up and 180 ms to go down, and changes at once under reduced motion', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    await logPanel(page);
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    expect(await page.locator('[data-dock]').evaluate((e) => e.getAnimations().length)).toBe(0);
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    const log = await panelLog(page);
    // The dock moves while it comes up and goes down: one animation running as each begins, none once it is still.
    expect(log.map((l) => [l.phase, l.animations])).toEqual([['opening', 1], ['up', 0], ['closing', 1], ['down', 0]]);
    const opening = log[1].at - log[0].at;
    const closing = log[3].at - log[2].at;
    expect(opening).toBeGreaterThanOrEqual(240);
    expect(opening).toBeLessThan(1_500);
    expect(closing).toBeGreaterThanOrEqual(165);
    expect(closing).toBeLessThan(1_500);

    await page.emulateMedia({ reducedMotion: 'reduce' });
    await expect(page.locator('[data-camera-screen] .overlay')).toHaveAttribute('data-motion', 'none');
    await page.evaluate(() => { (window as TestWindow).swPanelLog!.length = 0; });
    await page.keyboard.press('t');
    // Up in the same moment, with nothing animating.
    expect(await page.evaluate(() => [document.querySelector('[data-camera-screen]')!.getAttribute('data-panel'), document.querySelector('[data-dock]')!.getAnimations().length])).toEqual(['up', 0]);
    await page.keyboard.press('t');
    expect(await attr(page, 'data-panel')).toBe('down');
    expect((await panelLog(page)).map((l) => l.phase)).toEqual(['up', 'down']);
    await policy('after the motion');
  });

  test('paints the dock’s track on the canvas: the screen passes no draw callback, and the track draws without one', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await covered(page);
    // Pixels of the track's own canvas only (drawn data, never the picture): something is painted, and the screen
    // reader text that every full draw writes is there.
    await expect.poll(() => page.locator('[data-dock] .sw-track canvas').evaluate((canvas: HTMLCanvasElement) => {
      const data = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;
      let painted = 0;
      for (let i = 3; i < data.length; i += 4) if (data[i] !== 0) painted++;
      return painted;
    })).toBeGreaterThan(1000);
    await expect(page.locator('[data-dock] .sw-track-text')).not.toHaveText(/^\s*$/);
  });

  test('draws the camera’s coverage from the server through one loader, kept while the panel goes down and up', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/v0/coverage')) asked.push(request.url()); });
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    // No loader and no request until the panel first comes up.
    expect(await timeline(page)).toMatchObject({ loader: false, requests: 0 });
    expect(asked).toEqual([]);
    await page.keyboard.press('t');
    await covered(page);
    const first = await timeline(page);
    expect(first).toMatchObject({ loader: true, failedDays: [], noFootage: false, live: true });
    expect(first!.requests).toBeGreaterThanOrEqual(1);
    expect(asked.every((url) => new URL(url).searchParams.get('cameras') === ids[0])).toBe(true);
    // The oldest footage is the fixture's start: before it the track draws the darkened well.
    expect(first!.earliestUs).not.toBeNull();
    expect(first!.earliestUs!).toBeLessThan(first!.nowUs);
    // The recording only just began, and the dock says so.
    await expect(page.locator('[data-dock-note="just-started"]')).toHaveText(/^Recording started (just now|\d+ min ago)\s*$/);
    const made = (await counters(page)).loadersMade;

    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await covered(page);
    expect((await counters(page)).loadersMade).toBe(made);
    expect((await timeline(page))!.daysLoaded).toBe(first!.daysLoaded);
    // While live the view follows now, the playhead on now.
    const a = (await timeline(page))!;
    await page.waitForTimeout(1_500);
    const b = (await timeline(page))!;
    expect(b.view.playheadUs).toBeGreaterThan(a.view.playheadUs);
    expect(Math.abs(b.view.playheadUs - b.nowUs)).toBeLessThan(2_000_000);
    await policy('after coverage');
  });

  for (const shiftMs of [-120_000, 120_000]) {
    test(`with this device's clock ${shiftMs < 0 ? 'behind' : 'ahead of'} the server's by 2 min, the live run still ends at the server's now`, async ({ context, page }) => {
      await open(context, page);
      const policy = await watch(page);
      await page.addInitScript((shift) => {
        const real = Date.now.bind(Date);
        Date.now = () => real() + shift;
      }, shiftMs);
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      expect(await page.evaluate(() => Date.now()) - Date.now()).toBeCloseTo(shiftMs, -3);
      await drawing(page);
      await covered(page);
      // The server is on this machine: its clock is the test's.
      const t = (await timeline(page))!;
      const serverNow = Date.now() * 1_000;
      expect(Math.abs(t.serverNowUs - serverNow)).toBeLessThan(2_000_000);
      expect(t.live).toBe(true);
      expect(Math.abs(t.view.playheadUs - serverNow)).toBeLessThan(2_000_000);
      // The newest footage is drawn up to now, not cut short as the future, nor drawn on past it.
      expect(t.lastRunEndUs).not.toBeNull();
      expect(Math.abs(t.lastRunEndUs! - serverNow)).toBeLessThan(3_000_000);
      expect(t.earliestUs!).toBeLessThan(t.serverNowUs);
      // The fixture's recordings began minutes ago at most: the dock says so, as it should on any device clock.
      if (serverNow - t.earliestUs! < 9 * 60_000_000) {
        await expect(page.locator('[data-dock-note="just-started"]')).toHaveText(/^Recording started (just now|\d+ min ago)\s*$/);
      }
      await policy('with the clock moved');
    });
  }

  test('Go live after the panel has been closed for a while lands at the server’s now and stays there', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60_000_000));
    await footageOlderThan(page, 20_000_000);
    await dragTrack(page, 150);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    // Closed, and the clock with it, for a few seconds.
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.waitForTimeout(4_000);
    // The play bar, and Go live in it, shows while the mouse is over the picture.
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await page.locator('[data-picture-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    const landed = (await timeline(page))!;
    expect(landed.live).toBe(true);
    expect(Math.abs(landed.view.playheadUs - landed.serverNowUs)).toBeLessThan(1_000_000);
    // It stays: nothing moves it back to the time the clock stopped at.
    await page.waitForTimeout(1_000);
    const later = (await timeline(page))!;
    expect(later.live).toBe(true);
    expect(later.view.playheadUs).toBeGreaterThanOrEqual(landed.view.playheadUs);
    // Opened again, it follows now.
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await expect.poll(async () => { const t = (await timeline(page))!; return t.live && Math.abs(t.view.playheadUs - t.serverNowUs) < 1_000_000; }).toBe(true);
    await policy('after going live with the panel closed');
  });

  test('closing the panel takes back a gesture under way: a drag held through T, a fling or a wheel pan followed by Esc; none leaves live', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60_000_000));
    await footageOlderThan(page, 20_000_000);
    const reopen = async () => {
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await covered(page);
    };
    const stillLive = async (step: string) => {
      // Longer than any glide or wheel settle, then the panel opened again: still live, at now.
      await page.waitForTimeout(1_500);
      expect(await attr(page, 'data-timeline'), step).toBe('live');
      await reopen();
      const t = (await timeline(page))!;
      expect(t.live, step).toBe(true);
      expect(Math.abs(t.view.playheadUs - t.serverNowUs), step).toBeLessThan(2_000_000);
    };

    // A drag held while T is pressed, then let go.
    const box = (await track(page).boundingBox())!;
    const x = box.x + box.width * 0.75, y = box.y + box.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + 150, y, { steps: 10 });
    expect(await attr(page, 'data-busy')).toBe('true');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', /closing|down/);
    await page.mouse.move(x + 200, y, { steps: 4 });
    await page.mouse.up();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(await attr(page, 'data-busy')).toBe('false');
    await stillLive('a drag held through T');

    // A fling, and Esc at once.
    const flung = (await track(page).boundingBox())!;
    await page.mouse.move(flung.x + flung.width * 0.5, y);
    await page.mouse.down();
    await page.mouse.move(flung.x + flung.width * 0.5 + 240, y, { steps: 3 });
    await page.mouse.up();
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await stillLive('a fling and Esc');

    // A horizontal wheel pan, and Esc at once.
    await page.mouse.move(x, y);
    await page.mouse.wheel(-400, 0);
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await stillLive('a wheel pan and Esc');
    await policy('after gestures cut short by closing the panel');
  });

  test('with the mouse resting over the dock, closing the panel with T lets the overlay fade on time', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 1_000; });
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    await covered(page);
    // The pointer comes to rest over the dock's status, away from the track; the panel up holds the overlay.
    const d = (await dock(page).boundingBox())!;
    await page.mouse.move(d.x + 40, d.y + 16, { steps: 4 });
    await page.waitForTimeout(1_500);
    expect(await attr(page, 'data-overlay')).toBe('shown');
    await page.keyboard.press('t');
    const pressed = Date.now();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    // The key brings the overlay back for the idle time; the pointer that rested over the dock no longer holds it.
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden', { timeout: 6_000 });
    expect(Date.now() - pressed).toBeLessThan(4_000);
    await policy('after closing the panel under a resting pointer');
  });

  test('a drag shows the card; letting go away from live puts the playhead on the recorded picture there, with Go live; Go live and a release at the edge return to live', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    await covered(page);
    // Zoom to 5 min (the slider's End, its closest view), so the footage the fixture has kept is wider than the snap to live.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60_000_000));
    await footageOlderThan(page, 20_000_000);
    expect(await page.locator('[data-camera-dock] [data-edge-chip]').textContent()).toContain('Live');
    await expect(page.locator('[data-dock-time]')).toHaveClass(/\blive\b/);

    // Drag back in time: the card is up while dragging; the status shows the time under the playhead.
    let cardUp = '';
    await dragTrack(page, 150, async () => {
      cardUp = (await page.locator('[data-camera-dock] .sw-card-layer').getAttribute('data-card-up')) ?? '';
      expect(await attr(page, 'data-busy')).toBe('true');
    });
    expect(cardUp).toBe('true');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    const after = (await timeline(page))!;
    expect(after.live).toBe(false);
    expect(after.nowUs - after.view.playheadUs).toBeGreaterThan(6_000_000);
    // Never before the oldest footage: the drag resists there.
    expect(after.view.playheadUs).toBeGreaterThanOrEqual(after.earliestUs!);
    // The playhead moves to the recorded picture found there and stays; the status in recorded blue; Go live at
    // the edge; the overlay's chip shows the recorded time; the recorded picture is on screen.
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    const shown = Number(await attr(page, 'data-picture-us'));
    await expect(screen(page)).toHaveAttribute('data-playhead-us', String(shown));
    await page.waitForTimeout(1_200);
    expect((await timeline(page))!.view.playheadUs).toBe(shown);
    await expect(dock(page)).toHaveAttribute('data-status-tone', 'recorded');
    const time = (await page.locator('[data-dock-time]').textContent())!.trim();
    expect(time).toMatch(/^\d\d:\d\d:\d\d$/);
    await expect(page.locator('[data-state-chip] .words')).toHaveText(time);
    expect(await page.locator('[data-state-chip]').evaluate((e) => e.classList.contains('tone-recorded'))).toBe(true);
    await expect(page.locator('[data-camera-dock] [data-go-live]')).toBeVisible();
    expect(await page.locator('[data-recorded-canvas]').evaluate((e) => [e.classList.contains('shown'), e.classList.contains('dimmed')])).toEqual([true, false]);
    expect(await page.locator('[data-live-canvas]').evaluate((e) => e.classList.contains('shown'))).toBe(false);

    // Go live in the dock.
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(screen(page)).toHaveAttribute('data-playback', 'live');
    await expect(page.locator('[data-state-chip] .words')).toHaveText('Live');

    // Away again, then Go live on the picture with the panel down.
    await dragTrack(page, 150);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    // The play bar, and Go live in it, shows while the mouse is over the picture.
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await page.locator('[data-picture-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');

    // Dragged back and then past now before letting go: it snaps to live.
    const box = (await track(page).boundingBox())!;
    const x = box.x + box.width * 0.75, y = box.y + box.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + 120, y, { steps: 8 });
    await page.mouse.move(x - 200, y, { steps: 8 });
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(await attr(page, 'data-timeline')).toBe('live');
    const live = (await timeline(page))!;
    expect(Math.abs(live.view.playheadUs - live.nowUs)).toBeLessThan(2_000_000);
    await policy('after dragging');
  });

  test('zooms by the slider, − and + and the wheel, the slider and the track in step', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await drawing(page);
    const span = async () => Number(await attr(page, 'data-view-span-us'));
    const slider = page.locator('[data-zoom-slider]');
    const label = page.locator('[data-span-label]');
    expect(await span()).toBe(3_600_000_000);
    const start = Number(await slider.inputValue());
    await expect(label).toHaveText('1 h');

    await page.locator('[data-zoom-in]').click();
    expect(await span()).toBeLessThan(3_600_000_000);
    // + moves the slider toward the + button, on its right.
    expect(Number(await slider.inputValue())).toBeGreaterThan(start);
    await page.locator('[data-zoom-out]').click();
    expect(await span()).toBe(3_600_000_000);
    expect(Number(await slider.inputValue())).toBe(start);

    await slider.focus();
    await page.keyboard.press('Home');
    expect(await span()).toBe(24 * 3_600_000_000);
    await expect(label).toHaveText('24 h');
    for (let i = 0; i < 50; i++) await page.keyboard.press('ArrowRight');
    const bySlider = await span();
    expect(bySlider).toBeLessThan(24 * 3_600_000_000);

    // The wheel over the track zooms the track; the slider follows.
    const box = (await track(page).boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    const before = Number(await slider.inputValue());
    await page.mouse.wheel(0, -240);
    await expect.poll(span).toBeLessThan(bySlider);
    await expect.poll(async () => Number(await slider.inputValue())).toBeGreaterThan(before);
    // Still live through every zoom, the playhead on now.
    expect(await attr(page, 'data-timeline')).toBe('live');
    await policy('after zooming');
  });

  test.describe('layouts', () => {
    test('desktop: the picture above the dock across the width, no events column yet, the overlay pinned, controls at their size', async ({ context, page }) => {
      await open(context, page, { width: 1440, height: 900 });
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      await expect(screen(page)).toHaveAttribute('data-layout', 'side');
      await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'wide');
      const b = await boxes(page);
      expect(b.stage).toEqual({ x: 0, y: 0, w: 1440, h: b.dock.y });
      expect(b.dock.x).toBe(0);
      expect(b.dock.w).toBe(1440);
      expect(b.dock.y + b.dock.h).toBeCloseTo(900, 0);
      expect(b.dock.h).toBeGreaterThan(40);
      // Two rows (status, track and edge; zoom), and the note's only when there is one: none of no height.
      expect(b.rows).toHaveLength(2 + (await page.locator('[data-dock-note]').count()));
      for (const row of b.rows) expect(row).toBeGreaterThan(0);
      expect(b.events.w * b.events.h).toBe(0);
      // Nothing overlaps the picture: its area ends where the dock starts, and cuts off what Fill leaves outside it.
      expect(b.stage.y + b.stage.h).toBeLessThanOrEqual(b.dock.y + 0.5);
      expect(await page.locator('[data-camera-screen] .stage').evaluate((e) => getComputedStyle(e).overflow)).toMatch(/hidden|clip/);
      // With a mouse, every control is at least 32 px each way (var(--sw-hit-pointer)): the slider and a note's button too.
      for (const control of b.controls) expect({ name: control.name, ok: control.w >= 32 && control.h >= 32 }).toEqual({ name: control.name, ok: true });
      // The track starts just after the time (the zoom row under them does not widen the time's column) and play is
      // centred under the track, at this width and at the narrowest wide dock, where the zoom and play must not touch.
      const placement = () => page.evaluate(() => {
        const r = (s: string) => document.querySelector(s)!.getBoundingClientRect();
        const track = r('[data-dock] .track'), play = r('[data-dock-transport]'), zoom = r('[data-dock-zoom]');
        // The right edge of the time's and the day's text itself (their boxes stretch to the column's width), and of
        // the day control's buttons.
        const status = document.querySelector('[data-dock-status]')!;
        const walker = document.createTreeWalker(status, NodeFilter.SHOW_TEXT);
        let textRight = Math.max(...[...status.querySelectorAll('button')].map((b) => b.getBoundingClientRect().right));
        for (let n = walker.nextNode(); n; n = walker.nextNode()) {
          if (!n.textContent?.trim()) continue;
          const range = document.createRange();
          range.selectNodeContents(n);
          textRight = Math.max(textRight, range.getBoundingClientRect().right);
        }
        const statusLeft = r('[data-dock-status]').left;
        // The time's column is the larger of its minimum (its CSS min-width) and its contents, then the 12 px gap.
        const minimum = parseFloat(getComputedStyle(status).minWidth);
        return { trackGap: track.left - Math.max(statusLeft + minimum, textRight), playOffset: (play.left + play.width / 2) - (track.left + track.width / 2), zoomToPlay: play.left - zoom.right };
      });
      for (const width of [null, '760px']) {
        if (width) await page.locator('[data-dock]').evaluate((e, w) => { (e as HTMLElement).style.maxWidth = w; }, width);
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'wide');
        const at = await placement();
        expect({ width, trackGap: Math.round(at.trackGap) }).toEqual({ width, trackGap: 12 });
        expect(Math.abs(at.playOffset)).toBeLessThanOrEqual(1);
        expect(at.zoomToPlay).toBeGreaterThan(8);
      }
      await page.locator('[data-dock]').evaluate((e) => { (e as HTMLElement).style.removeProperty('max-width'); });
      // The arrangement goes by the dock's own width, not the screen's (an events column will take some of it): held
      // under 760 px (through the CSSOM, which the content policy allows), it is narrow; let go, wide again.
      await page.locator('[data-dock]').evaluate((e) => { (e as HTMLElement).style.maxWidth = '700px'; });
      await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'narrow');
      await page.locator('[data-dock]').evaluate((e) => { (e as HTMLElement).style.removeProperty('max-width'); });
      await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'wide');
      await policy('desktop');
    });

    test('phone portrait: the picture on top, the narrow dock under it', async ({ browser }) => {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: false, viewport: { width: 390, height: 844 } });
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watch(page);
        await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-layout', 'stacked');
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'narrow');
        const b = await boxes(page);
        expect(b.stage.x).toBe(0);
        expect(b.stage.y).toBe(0);
        expect(b.stage.w).toBe(390);
        expect(b.dock.y).toBeCloseTo(b.stage.h, 0);
        expect(b.dock.y + b.dock.h).toBeCloseTo(844, 0);
        // Three rows on phone portrait (status and edge with span button; track; transport with actions and ⋯),
        // and the note's only when there is one: none of no height.
        expect(b.rows).toHaveLength(3 + (await page.locator('[data-dock-note]').count()));
        for (const row of b.rows) expect(row).toBeGreaterThan(0);
        expect(b.events.h).toBe(0);
        expect(b.canvas!.y + b.canvas!.h).toBeLessThanOrEqual(b.dock.y + 0.5);
        for (const control of b.controls) expect({ name: control.name, ok: control.w >= 44 && control.h >= 44 }).toEqual({ name: control.name, ok: true });
        // A tap on the picture takes the panel down.
        await page.touchscreen.tap(195, b.stage.h / 2);
        await expect(screen(page)).toHaveAttribute('data-panel', 'down');
        await policy('phone portrait');
      } finally {
        await context.close();
      }
    });

    test('phone landscape: the dock floats over the picture’s lower edge, hides with the overlay and comes back on a tap', async ({ browser }) => {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 844, height: 390 } });
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watch(page);
        await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 1_000; });
        await page.goto(`${fixture.origin}/camera/${ids[0]}`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-layout', 'floating');
        // With the buttons faded a first tap only brings them back.
        await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
        await page.touchscreen.tap(420, 120);
        await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');
        expect(await attr(page, 'data-panel')).toBe('down');
        await page.touchscreen.tap(420, 120);
        await expect(screen(page)).toHaveAttribute('data-panel', 'up');
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'overlay');
        const b = await boxes(page);
        // The picture keeps the whole screen; the dock floats inset 12 px from the sides and 10 px from the bottom.
        expect(b.stage).toEqual({ x: 0, y: 0, w: 844, h: 390 });
        expect(b.dock.x).toBe(12);
        expect(b.dock.w).toBe(844 - 24);
        expect(b.dock.y + b.dock.h).toBeCloseTo(380, 0);
        expect(b.rows).toHaveLength(2 + (await page.locator('[data-dock-note]').count()));
        for (const row of b.rows) expect(row).toBeGreaterThan(0);
        for (const control of b.controls) expect({ name: control.name, ok: control.w >= 44 && control.h >= 44 }).toEqual({ name: control.name, ok: true });
        // Idle: the dock and the overlay fade together, and the faded dock takes no touches.
        await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
        await expect(screen(page)).toHaveAttribute('data-dock-shown', 'hidden');
        expect(await page.locator('[data-dock]').evaluate((e) => getComputedStyle(e).pointerEvents)).toBe('none');
        // Faded, the dock's clock stops: now stays where it was.
        const fadedAt = (await timeline(page))!.nowUs;
        await page.waitForTimeout(1_500);
        expect((await timeline(page))!.nowUs).toBe(fadedAt);
        // A tap brings both back and leaves the panel up, and the clock goes again from now.
        await page.touchscreen.tap(420, 120);
        await expect(screen(page)).toHaveAttribute('data-dock-shown', 'shown');
        const shown = (await timeline(page))!;
        expect(Math.abs(shown.nowUs - shown.serverNowUs)).toBeLessThan(1_100_000);
        expect(await attr(page, 'data-overlay')).toBe('shown');
        expect(await attr(page, 'data-panel')).toBe('up');
        // Shown, a tap takes the panel down. It comes once the last tap has acted: a second tap there inside its 250 ms
        // would be a double-tap, which zooms the picture.
        await expect.poll(() => page.evaluate(() => (window as Window & { swCameraZoom?: () => { pendingTap: boolean } }).swCameraZoom?.().pendingTap)).toBe(false);
        await page.touchscreen.tap(420, 120);
        await expect(screen(page)).toHaveAttribute('data-panel', 'down');
        await policy('phone landscape');
      } finally {
        await context.close();
      }
    });
  });

  test('number keys with the panel up open the other camera with the panel up and its own coverage; back reaches the grid in one step', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/v0/coverage')) asked.push(new URL(request.url()).searchParams.get('cameras') ?? ''); });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    const tiles = await page.locator('a.tile').evaluateAll((links) => links.map((a) => a.getAttribute('href')!.replace('/camera/', '')));
    // The first two tiles are recorded cameras (the live-only one is not among them).
    const [first, second] = tiles.filter((id) => id !== offId);
    const keyOf = (id: string) => String((tiles.indexOf(id) + 1) % 10);
    await page.keyboard.press(keyOf(first));
    await expect(page).toHaveURL(`${fixture.origin}/camera/${first}`);
    await drawing(page);
    await page.keyboard.press('t');
    await covered(page);
    const made = (await counters(page)).loadersMade;
    await page.keyboard.press(keyOf(second));
    await expect(page).toHaveURL(`${fixture.origin}/camera/${second}?panel=1`);
    await expect(screen(page)).toHaveAttribute('data-camera', second);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    await covered(page);
    // Its own live view is drawing before leaving (a socket closed while it connects is a console error in WebKit).
    await drawing(page);
    const now = await counters(page);
    expect(now.loadersMade).toBe(made + 1);
    expect(now.loadersDisposed).toBe(made);
    expect(asked).toContain(second);
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await policy('after number keys');
  });

  test('leaving leaves no loader, timer, observer, listener, frame callback or view behind', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await page.waitForTimeout(1_500);
    // Playwright's own hit-target check adds one listener of each of these types to the window, once, with a marker
    // listener of its own; they are not the page's and are taken off the count.
    const running = () => page.evaluate(() => {
      const r = (window as TestWindow).swRunning!;
      const counts = { ...r.listeners };
      if (counts['window:__playwright_global_listeners_check__']) {
        for (const type of ['__playwright_global_listeners_check__', 'auxclick', 'click', 'contextmenu', 'dblclick', 'mousedown', 'mousemove', 'mouseup', 'pointerdown', 'pointerup', 'touchcancel', 'touchend', 'touchstart']) counts[`window:${type}`] -= 1;
      }
      const listeners = Object.fromEntries(Object.entries(counts).filter(([, n]) => n !== 0));
      return { frames: r.frames.size, timers: [...r.timers], listeners, observers: r.observers };
    });
    const press = async (selector: string) => {
      const box = (await page.locator(selector).boundingBox())!;
      await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
    };
    const before = await running();
    const tiles = await page.locator('a.tile').evaluateAll((links) => links.map((a) => a.getAttribute('href')));
    await page.keyboard.press(String(tiles.indexOf(`/camera/${ids[0]}`) + 1));
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    await page.keyboard.press('t');
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await footageOlderThan(page, 20_000_000);
    // Some of everything: a drag away and Go live, a zoom.
    await dragTrack(page, 120);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await press('[data-camera-dock] [data-go-live]');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await press('[data-zoom-in]');
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', /closing|down/);
    // Timers pending on the camera screen as it is left: none of them may still be pending afterwards.
    const leaving = await running();
    expect((await counters(page)).screenTimersAlive).toBeGreaterThan(0);
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect(page.locator('a.tile')).toHaveCount(4);
    await gridDrawing(page);
    await page.waitForTimeout(1_500);
    const after = await running();
    const c = await counters(page);
    expect(c.loadersMade).toBeGreaterThanOrEqual(1);
    expect({ loaders: c.loadersMade - c.loadersDisposed, timers: c.timersAlive, screenTimers: c.screenTimersAlive, inFlight: c.requestsStarted - c.requestsSettled - c.requestsAborted })
      .toEqual({ loaders: 0, timers: 0, screenTimers: 0, inFlight: 0 });
    expect(await page.evaluate(() => ({ timeline: typeof (window as TestWindow).swCameraTimeline, picture: typeof (window as TestWindow).swCameraPicture }))).toEqual({ timeline: 'undefined', picture: 'undefined' });
    await expect(page.locator('[data-camera-screen], [data-camera-dock]')).toHaveCount(0);
    expect(after.listeners).toEqual(before.listeners);
    expect(after.observers).toBe(before.observers);
    expect(after.frames).toBeLessThanOrEqual(before.frames);
    // And across the window: of the timers pending as the camera screen was left, none is pending now, unless it was
    // pending before the screen opened.
    expect(after.timers.filter((id) => leaving.timers.includes(id) && !before.timers.includes(id))).toEqual([]);
    await policy('after leaving');
  });

  /** Ends this page's session at the server, waits for the sheet, and signs in again from it with a new invitation. */
  async function signOutAndIn(page: Page, between?: () => Promise<void>) {
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    await expect(sheet).toBeVisible({ timeout: 10_000 });
    await between?.();
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
  }

  // One test, as the server takes five redemptions a minute from one address: the fixture's, beforeAll's, this
  // test's cookie and its two sign-ins at the sheet.
  test('signing in again: away from live, no recorded picture behind the sheet and the same one after; with the panel up, one loader that asks once with the footage entry; with it down, no loader and nothing asked until it opens', async ({ context, page }) => {
    test.setTimeout(150_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, [], true);
    await page.goto(`${fixture.origin}/camera/${ids[1]}?panel=1`);
    await drawing(page);
    await covered(page);

    // Away from live, so a recorded picture is on screen.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60_000_000));
    await footageOlderThan(page, 20_000_000);
    await dragTrack(page, 150);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    const picturedAt = await attr(page, 'data-picture-us');

    // The panel up.
    let before!: Counters;
    await signOutAndIn(page, async () => {
      // No recorded picture behind the sheet.
      await expect(page.locator('[data-recorded-canvas]')).toHaveCount(0);
      // Behind the sheet: the loader is gone, and nothing is asked.
      await expect.poll(async () => { const c = await counters(page); return c.loadersMade - c.loadersDisposed; }).toBe(0);
      before = await counters(page);
      await page.waitForTimeout(1_000);
      expect((await counters(page)).requestsStarted).toBe(before.requestsStarted);
    });
    // Away from live the live view is not asked for pictures: the recorded one is waited for instead.
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    // The same recorded picture again, sought where the playhead was left.
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 30_000 });
    await expect(screen(page)).toHaveAttribute('data-picture-us', picturedAt!);
    await expect(page.locator('[data-recorded-canvas]')).toHaveCount(1);
    await covered(page);
    let after = await counters(page);
    expect(after.loadersMade).toBe(before.loadersMade + 1);
    // The new loader started from the new sign-in's footage entry: no first request was abandoned for a second.
    expect(after.requestsAborted).toBe(before.requestsAborted);
    const t = (await timeline(page))!;
    expect(t.earliestUs).not.toBeNull();
    expect(after.requestsStarted - before.requestsStarted).toBe(t.daysLoaded);
    await policy('after signing in again with the panel up');

    // The panel down.
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await signOutAndIn(page);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 30_000 });
    await expect(page.locator('[data-recorded-canvas]')).toHaveClass(/\bshown\b/);
    before = await counters(page);
    expect(before.loadersMade).toBe(before.loadersDisposed);
    await page.waitForTimeout(2_000);
    expect(await counters(page)).toEqual(before);
    expect((await timeline(page))!.loader).toBe(false);
    await page.keyboard.press('t');
    await covered(page);
    after = await counters(page);
    expect(after.loadersMade).toBe(before.loadersMade + 1);
    expect(after.requestsAborted).toBe(before.requestsAborted);
    await policy('after signing in again with the panel down and opening it');
  });

  test('a day the server refuses, or a camera it says is not there, is said plainly and tried again on request', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page, [404, 422]);
    // The server's own refusals, for this page's coverage requests only, while the test says so.
    let refuse: 404 | 422 | null = 422;
    await page.route('**/v0/coverage?**', async (route) => {
      if (refuse === null) return route.fallback();
      await route.fulfill({ status: refuse, contentType: 'application/json', body: JSON.stringify({ code: refuse === 404 ? 'not_found' : 'invalid_value', message: 'refused', field: null, current_version: null }) });
    });
    await page.goto(`${fixture.origin}/camera/${ids[2]}?panel=1`);
    await drawing(page);
    // Today, or near midnight two days.
    await expect(page.locator('[data-dock-note="failed-days"]')).toContainText(/^The server refused the recordings for (Today|2 days)\./);
    expect((await timeline(page))!.failedDays.length).toBeGreaterThanOrEqual(1);
    refuse = null;
    // The note's button, with a mouse, at least 32 px each way.
    const action = (await page.locator('[data-note-action="reload-days"]').boundingBox())!;
    expect([action.width >= 32, action.height >= 32]).toEqual([true, true]);
    await page.locator('[data-note-action="reload-days"]').click();
    await covered(page);
    await expect(page.locator('[data-dock-note="failed-days"]')).toHaveCount(0);

    // A camera the server says is not there for this device: the loader stops, and Try again makes a new one.
    refuse = 404;
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.reload();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await drawing(page);
    await page.keyboard.press('t');
    await expect(page.locator('[data-dock-note="not-found"]')).toContainText('The server has no recordings of this camera for this device.');
    expect((await timeline(page))!.status).toBe('stopped:not_found');
    const made = (await counters(page)).loadersMade;
    refuse = null;
    await page.locator('[data-note-action="retry"]').click();
    await covered(page);
    expect((await counters(page)).loadersMade).toBe(made + 1);
    await expect(page.locator('[data-dock-note="not-found"]')).toHaveCount(0);
    await page.unrouteAll({ behavior: 'wait' });
    await policy('after refusals');
  });

  test('a camera with recording off: live only, says so, and asks the server for no coverage', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/v0/coverage')) asked.push(request.url()); });
    // Each note the dock shows, with the pictures drawn by then, from the page's first moment. The server fetches this
    // camera only while it is watched, so it connects as the screen opens: no note while it connects, then, from its
    // health, recording is off, before any picture is drawn here (and it is never called unrecorded on the way).
    await page.addInitScript(() => {
      const notes: { kind: string | null; drawn: number }[] = [];
      (window as Window & { swNotes?: typeof notes }).swNotes = notes;
      const look = () => {
        const kind = document.querySelector('[data-dock-note]')?.getAttribute('data-dock-note') ?? null;
        if (kind !== null && kind !== notes.at(-1)?.kind) {
          const picture = (window as Window & { swCameraPicture?: () => { stats: { drawn: number } | null } }).swCameraPicture;
          notes.push({ kind, drawn: picture?.()?.stats?.drawn ?? 0 });
        }
      };
      new MutationObserver(look).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-dock-note'] });
    });
    await page.goto(`${fixture.origin}/camera/${offId}?panel=1`);
    await drawing(page);
    const notes = await page.evaluate(() => (window as Window & { swNotes?: { kind: string | null; drawn: number }[] }).swNotes ?? []);
    expect(notes).toEqual([{ kind: 'recording-off', drawn: 0 }]);
    await expect(page.locator('[data-dock-note="recording-off"]')).toHaveText('Recording is off for this camera · live only');
    const t = (await timeline(page))!;
    expect(t).toMatchObject({ loader: false, requests: 0, noFootage: true, live: true });
    // The track without gestures, drawn as "Nothing recorded" (no footage in its coverage), and a drag does nothing.
    await expect(page.locator('[data-camera-dock] .sw-gestures')).toHaveCount(0);
    await expect(page.locator('[data-camera-dock] .sw-track')).toHaveCount(1);
    await expect(page.locator('[data-camera-dock] [data-edge-chip]')).toContainText('Live');
    // Only live: the zoom slider and its buttons are off, and each is described by the note that says why.
    for (const control of [page.getByRole('button', { name: 'Zoom out' }), page.getByRole('slider', { name: 'Zoom' }), page.getByRole('button', { name: 'Zoom in' })]) {
      await expect(control).toBeDisabled();
      await expect(control).toHaveAccessibleDescription('Recording is off for this camera · live only');
    }
    const box = (await page.locator('[data-camera-dock] .sw-track').boundingBox())!;
    await page.mouse.move(box.x + box.width * 0.75, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width * 0.4, box.y + box.height / 2, { steps: 6 });
    await page.mouse.up();
    expect(await attr(page, 'data-timeline')).toBe('live');
    await page.waitForTimeout(1_000);
    expect(asked).toEqual([]);
    await policy('recording off');
  });
});
