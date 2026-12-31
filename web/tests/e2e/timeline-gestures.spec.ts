import { expect, test, type CDPSession, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { prepareCoverageHistory } from '../../src/ui/timeline/coverage';
import { flingFromPointerVelocity, releaseVelocityPxPerMs, type PointerSample } from '../../src/ui/timeline/fling';
import { liveSnapDistanceUs } from '../../src/ui/timeline/snap';
import { timelineSizes } from '../../src/ui/timeline/sizes';
import { formatTime } from '../../src/ui/timeline/timezone';
import { HOUR_US, MIN_US } from '../../src/ui/timeline/units';
import { playheadX, xToTime, type TimelineView } from '../../src/ui/timeline/view';
import { WHEEL_PAN_COMMIT_DELAY_MS, zoomSpanByWheel } from '../../src/ui/timeline/zoom';
import {
  DEFAULT_LAB_SETTINGS,
  formatLabHashWith,
  labCase,
  type LabExtras,
  type LabSettings,
} from '../../src/ui/timeline/lab/cases';

// Gestures on the timeline track, on the lab page at /#timeline-lab served by the fixture recorder under
// the real content policy. Mouse and wheel input is real browser input (Playwright's mouse) in both browsers. Touch is
// real in Chrome (the DevTools protocol's touch events and scroll gesture, which go through the browser's own input and
// scrolling); WebKit has no way to drive a touch screen from a test, so there the tests dispatch pointer events of type
// touch on the track, and the swipe test checks the touch-action that lets the browser take a vertical swipe.

let fixture: RecorderFixture;
const problems: string[] = [];

test.beforeAll(async () => {
  fixture = await RecorderFixture.start(0);
});

test.afterAll(async () => {
  await fixture?.close();
});

test.beforeEach(async ({ context, page }) => {
  await useLoopbackApp(context, fixture.origin);
  problems.length = 0;
  page.on('console', (msg) => {
    if (msg.type() === 'error') problems.push(`console: ${msg.text()}`);
  });
  page.on('pageerror', (err) => problems.push(`page: ${err.message}`));
  page.on('request', (req) => {
    const url = new URL(req.url());
    if (url.pathname !== '/' && !url.pathname.startsWith('/assets/')) problems.push(`request: ${url.pathname}`);
  });
  await page.addInitScript(() => {
    document.addEventListener('securitypolicyviolation', (event) => {
      console.error(`CSP violation: ${event.violatedDirective} ${event.blockedURI}`);
    });
    // Counts what is left running: animation frames asked for, timers pending, and listeners on the window and the
    // document by type, so a test can tell nothing outlives the track.
    const w = window as Window & { swRunning?: { frames: number; timers: Set<number>; listeners: Map<string, number> } };
    const running = { frames: 0, timers: new Set<number>(), listeners: new Map<string, number>() };
    w.swRunning = running;
    const raf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) => {
      running.frames += 1;
      return raf(cb);
    };
    const set = window.setTimeout.bind(window);
    const clear = window.clearTimeout.bind(window);
    window.setTimeout = ((cb: TimerHandler, ms?: number, ...rest: unknown[]) => {
      const id: number = set(
        (...a: unknown[]) => {
          running.timers.delete(id);
          if (typeof cb === 'function') (cb as (...x: unknown[]) => void)(...a);
        },
        ms,
        ...rest,
      );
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
        const key = `${name}:${type}`;
        running.listeners.set(key, (running.listeners.get(key) ?? 0) + 1);
        add(type, fn, opts);
      };
      target.removeEventListener = (type: string, fn: EventListenerOrEventListenerObject | null, opts?: boolean | EventListenerOptions) => {
        const key = `${name}:${type}`;
        running.listeners.set(key, (running.listeners.get(key) ?? 0) - 1);
        remove(type, fn, opts);
      };
    }
  });
});

test.afterEach(async ({ page }) => {
  const policy = await page.evaluate(() => ({
    styleElements: document.querySelectorAll('style').length,
    inlineStyles: [...document.querySelectorAll('[style]')].map((e) => e.outerHTML.slice(0, 80)),
    badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
  }));
  expect(policy).toEqual({ styleElements: 0, inlineStyles: [], badImages: 0 });
  expect(problems).toEqual([]);
});

type Report =
  | { kind: 'scrub'; timeUs: number; snapped: boolean; at: number }
  | { kind: 'scrub-end' | 'live'; at: number }
  | { kind: 'commit'; timeUs: number; at: number };

interface Lab {
  view: TimelineView;
  live: boolean;
  busy: boolean;
  reports: Report[];
  commits: number;
  lives: number;
  draws: number;
  width: number;
}

interface Geo {
  left: number;
  top: number;
  width: number;
  height: number;
  dpr: number;
  /** A row in the middle of the hit band, in page coordinates. */
  y: number;
}

type LabWindow = Window & {
  swTrackLab?: Lab & { setMounted(on: boolean): void; cancel(): void };
  swRec?: { samples: PointerSample[]; upT: number | null; upAt: number; fromUs: number | null; wheels: Array<{ t: number; dx: number; dy: number; ctrl: boolean }> };
  swRunning?: { frames: number; timers: Set<number>; listeners: Map<string, number> };
};

async function open(page: Page, settings: Partial<LabSettings> = {}, extras: Partial<LabExtras> = {}, viewportWidth = 1440): Promise<Geo> {
  await page.setViewportSize({ width: viewportWidth, height: 700 });
  const s = { ...DEFAULT_LAB_SETTINGS, ...settings };
  await page.goto('about:blank');
  await page.goto(fixture.origin + '/' + formatLabHashWith(s, { gestures: true, tall: false, wide: false, ...extras }));
  await page.waitForFunction(() => {
    const lab = (window as LabWindow).swTrackLab;
    return !!lab && lab.draws > 0 && lab.width > 0;
  });
  return geo(page, extras.gestures === false ? '.sw-track' : '.sw-gestures');
}

async function geo(page: Page, selector = '.sw-gestures'): Promise<Geo> {
  const g = await page.evaluate((sel) => {
    const r = document.querySelector(sel)!.getBoundingClientRect();
    return { left: r.left, top: r.top, width: r.width, height: r.height, dpr: window.devicePixelRatio };
  }, selector);
  return { ...g, y: g.top + g.height / 2 };
}

const lab = (page: Page): Promise<Lab> =>
  page.evaluate(() => {
    const l = (window as LabWindow).swTrackLab!;
    return {
      view: { ...l.view },
      live: l.live,
      busy: l.busy,
      reports: l.reports.map((r) => ({ ...r })),
      commits: l.commits,
      lives: l.lives,
      draws: l.draws,
      width: l.width,
    };
  });

const commits = (l: Lab) => l.reports.flatMap((r) => (r.kind === 'commit' ? [r.timeUs] : []));
const scrubs = (l: Lab) => l.reports.flatMap((r) => (r.kind === 'scrub' ? [r] : []));

/** Records, in the page, the pointer positions of the press under way and its release, as the track measures them. */
async function record(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as LabWindow;
    const root = document.querySelector('.sw-gestures')!;
    const rec = (w.swRec = {
      samples: [] as PointerSample[],
      upT: null as number | null,
      upAt: 0,
      fromUs: null as number | null,
      wheels: [] as Array<{ t: number; dx: number; dy: number; ctrl: boolean }>,
    });
    const x = (e: PointerEvent) => e.clientX - root.getBoundingClientRect().left;
    window.addEventListener('pointerdown', (e) => (rec.samples = [{ x: x(e), t: e.timeStamp }]), true);
    window.addEventListener('pointermove', (e) => e.buttons && rec.samples.push({ x: x(e), t: e.timeStamp }), true);
    window.addEventListener(
      'pointerup',
      (e) => {
        rec.upT = e.timeStamp;
        rec.upAt = performance.now();
        rec.fromUs = w.swTrackLab!.view.playheadUs;
      },
      true,
    );
    window.addEventListener('wheel', (e) => rec.wheels.push({ t: e.timeStamp, dx: e.deltaX, dy: e.deltaY, ctrl: e.ctrlKey }), true);
  });
}

const recorded = (page: Page) => page.evaluate(() => (window as LabWindow).swRec!);

/** One device row of the track's canvas. */
async function canvasRow(page: Page, y: number): Promise<number[][]> {
  return page.evaluate((y) => {
    const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
    const d = canvas.getContext('2d')!.getImageData(0, y, canvas.width, 1).data;
    const out: number[][] = [];
    for (let i = 0; i < canvas.width; i++) out.push([d[i * 4], d[i * 4 + 1], d[i * 4 + 2], d[i * 4 + 3]]);
    return out;
  }, y);
}

const white = (p: number[]) => p[0] >= 235 && p[1] >= 235 && p[2] >= 235 && p[3] >= 250;

/** The playhead's column, in CSS pixels, read from a row through the well below the knob. */
async function playheadColumn(page: Page, g: Geo): Promise<number> {
  const cols = (await canvasRow(page, Math.round(46 * g.dpr))).flatMap((p, i) => (white(p) ? [i] : []));
  expect(cols.length, 'white playhead columns in the well').toBeGreaterThan(0);
  return (cols.reduce((a, b) => a + b, 0) / cols.length + 0.5) / g.dpr;
}

/** The knob's width in CSS pixels: the widest run of its white fill in the rows of the head, near column `x`. */
async function knobWidth(page: Page, g: Geo, x: number): Promise<number> {
  const rows = await page.evaluate(
    ([x0, w, h]) => {
      const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
      const d = canvas.getContext('2d')!.getImageData(x0, 0, w, h).data;
      return { d: [...d], w, h };
    },
    [Math.max(0, Math.round((x - 16) * g.dpr)), Math.round(32 * g.dpr), Math.round(24 * g.dpr)] as const,
  );
  let widest = 0;
  for (let y = 0; y < rows.h; y++) {
    let run = 0;
    for (let i = 0; i < rows.w; i++) {
      const k = (y * rows.w + i) * 4;
      run = white([rows.d[k], rows.d[k + 1], rows.d[k + 2], rows.d[k + 3]]) ? run + 1 : 0;
      widest = Math.max(widest, run);
    }
  }
  return widest / g.dpr;
}

/** Fingers on the track: real touch input in Chrome, dispatched pointer events of type touch in WebKit. */
class Fingers {
  private cdp: CDPSession | null = null;
  private down = new Map<number, { x: number; y: number }>();

  constructor(
    private page: Page,
    private real: boolean,
  ) {}

  private async send(type: 'touchStart' | 'touchMove' | 'touchEnd' | 'touchCancel', points?: Array<{ id: number; x: number; y: number }>): Promise<void> {
    this.cdp ??= await this.page.context().newCDPSession(this.page);
    const touchPoints = points ?? (type === 'touchEnd' || type === 'touchCancel' ? [] : [...this.down].map(([id, p]) => ({ id, x: p.x, y: p.y })));
    await this.cdp.send('Input.dispatchTouchEvent', { type, touchPoints });
  }

  private async dispatch(type: string, id: number, x: number, y: number): Promise<void> {
    await this.page.evaluate(
      ({ type, id, x, y, primary }) => {
        const target = document.elementFromPoint(x, y) ?? document.querySelector('.sw-gestures')!;
        target.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            cancelable: true,
            composed: true,
            pointerId: id,
            pointerType: 'touch',
            isPrimary: primary,
            clientX: x,
            clientY: y,
            button: type === 'pointermove' ? -1 : 0,
            buttons: type === 'pointerup' || type === 'pointercancel' ? 0 : 1,
          }),
        );
      },
      { type, id, x, y, primary: id === [...this.down.keys()][0] || this.down.size === 0 },
    );
  }

  async start(id: number, x: number, y: number): Promise<void> {
    if (this.real) {
      this.down.set(id, { x, y });
      await this.send('touchStart');
    } else {
      await this.dispatch('pointerdown', id + 100, x, y);
      this.down.set(id, { x, y });
    }
  }

  async move(id: number, x: number, y: number): Promise<void> {
    this.down.set(id, { x, y });
    if (this.real) await this.send('touchMove');
    else await this.dispatch('pointermove', id + 100, x, y);
  }

  /** Lifts one finger and leaves the others down. */
  async lift(id: number): Promise<void> {
    const p = this.down.get(id)!;
    this.down.delete(id);
    // The protocol's touchEnd with one point listed releases that point alone.
    if (this.real) await this.send('touchEnd', [{ id, x: p.x, y: p.y }]);
    else await this.dispatch('pointerup', id + 100, p.x, p.y);
  }

  async end(): Promise<void> {
    if (this.real) await this.send('touchEnd');
    else for (const [id, p] of this.down) await this.dispatch('pointerup', id + 100, p.x, p.y);
    this.down.clear();
  }

  async cancel(): Promise<void> {
    if (this.real) await this.send('touchCancel');
    else for (const [id, p] of this.down) await this.dispatch('pointercancel', id + 100, p.x, p.y);
    this.down.clear();
  }
}

/** Notes the pointer type of every press from now on, to check that fingers arrive as touch. */
async function notePointerTypes(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as Window & { swTypes?: string[] };
    w.swTypes = [];
    window.addEventListener('pointerdown', (e) => w.swTypes!.push(e.pointerType), true);
  });
}

const pointerTypes = (page: Page) => page.evaluate(() => (window as Window & { swTypes?: string[] }).swTypes ?? []);

/** A mouse drag from x0 by dx in `steps` moves, held still for 150 ms before the release so it does not glide. */
async function mouseDrag(page: Page, g: Geo, x0: number, dx: number, steps = 6): Promise<void> {
  await page.mouse.move(g.left + x0, g.y);
  await page.mouse.down();
  for (let i = 1; i <= steps; i++) await page.mouse.move(g.left + x0 + (dx * i) / steps, g.y);
  await page.waitForTimeout(150);
}

/** Rightward moves of 25 px, 8 ms apart, released at once: about 2 px/ms. */
async function flick(page: Page, g: Geo, x0: number): Promise<void> {
  await page.mouse.move(g.left + x0, g.y);
  await page.mouse.down();
  for (let i = 1; i <= 8; i++) {
    await page.mouse.move(g.left + x0 + 25 * i, g.y);
    await page.waitForTimeout(8);
  }
  await page.mouse.up();
}

const normal = labCase('normal');
const normalEarliest = prepareCoverageHistory({ ...normal.coverage, nowUs: normal.nowUs, loadedDays: normal.loadedDays, timeZone: normal.timeZone }).earliestUs;
/** The footage start 5 min after the normal case's playhead (12:05). */
const START_1205 = normal.coverage.items[0].runs.map((r) => r.start_us).find((s) => s > normal.playheadUs)!;

test.describe('with a mouse', () => {
  test('fixed model: a drag moves the time by its distance times the span over the width, the playhead stays put, one commit', async ({ page }) => {
    const g = await open(page);
    const before = await lab(page);
    const w = before.width;
    expect(playheadX(before.view)).toBeCloseTo(0.75 * w, 6);
    const dx = 160;
    await mouseDrag(page, g, 0.4 * w, dx);
    const during = await lab(page);
    // Dragging right puts the playhead earlier: 160 px at 1 h over the track's width.
    const want = normal.playheadUs - (dx / w) * HOUR_US;
    const last = scrubs(during).at(-1)!;
    expect(Math.abs(last.timeUs - want)).toBeLessThanOrEqual(HOUR_US / w);
    expect(last.snapped).toBe(false);
    expect(during.busy).toBe(true);
    expect(commits(during)).toEqual([]);
    // The playhead's column on the canvas has not moved.
    expect(Math.abs((await playheadColumn(page, g)) - 0.75 * w)).toBeLessThanOrEqual(1);
    await page.mouse.up();
    const after = await lab(page);
    expect(commits(after)).toEqual([last.timeUs]);
    expect(after.reports.at(-1)?.kind).toBe('commit');
    expect(after.reports.at(-2)?.kind).toBe('scrub-end');
    expect(after.view.playheadUs).toBe(last.timeUs);
    expect(after.live).toBe(false);
    await expect(page.locator('[data-gestures]')).toHaveAttribute('data-committed-us', String(last.timeUs));
    await expect(page.locator('[data-gestures]')).toHaveAttribute('data-commits', '1');
    expect(Math.abs((await playheadColumn(page, g)) - 0.75 * w)).toBeLessThanOrEqual(1);
  });

  test('the whole 84 px band answers, the tick labels included', async ({ page }) => {
    const g = await open(page);
    expect(g.height).toBe(timelineSizes('mouse')['--sw-track-hit']);
    const before = await lab(page);
    // 4 px above the band's bottom edge: the row of tick labels under the well.
    const y = g.top + g.height - 4;
    await page.mouse.move(g.left + 0.4 * before.width, y);
    await page.mouse.down();
    for (let i = 1; i <= 4; i++) await page.mouse.move(g.left + 0.4 * before.width + 25 * i, y);
    await page.waitForTimeout(150);
    await page.mouse.up();
    const after = await lab(page);
    expect(commits(after)).toHaveLength(1);
    expect(Math.abs(commits(after)[0] - (before.view.playheadUs - (100 / before.width) * HOUR_US))).toBeLessThanOrEqual(HOUR_US / before.width);
  });

  test('a press and release 3 px apart is a tap that commits the time under the pointer', async ({ page }) => {
    const g = await open(page);
    const before = await lab(page);
    const x = Math.round(0.3 * before.width);
    await page.mouse.move(g.left + x, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + x + 3, g.y);
    await page.mouse.up();
    const after = await lab(page);
    expect(scrubs(after)).toEqual([]);
    expect(commits(after)).toEqual([xToTime(before.view, x + 3)]);
  });

  test('another mouse button pressed or let go during a drag neither ends it nor commits', async ({ page }) => {
    // Left down, drag, right down, right up, drag on, left up: one commit, at the last position.
    let g = await open(page);
    const { width: w } = await lab(page);
    const x0 = 0.4 * w;
    await page.mouse.move(g.left + x0, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + x0 + 40, g.y, { steps: 4 });
    await page.mouse.down({ button: 'right' });
    await page.mouse.up({ button: 'right' });
    let l = await lab(page);
    expect(l.busy).toBe(true);
    expect(l.commits).toBe(0);
    await page.mouse.move(g.left + x0 + 100, g.y, { steps: 4 });
    await page.waitForTimeout(150);
    const last = scrubs(await lab(page)).at(-1)!;
    await page.mouse.up();
    l = await lab(page);
    expect(commits(l)).toEqual([last.timeUs]);
    expect(Math.abs(last.timeUs - (normal.playheadUs - (100 / w) * HOUR_US))).toBeLessThanOrEqual(HOUR_US / w);

    // Left down, drag, right down, left up, right up: one commit, where the left button was let go.
    g = await open(page);
    await page.mouse.move(g.left + x0, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + x0 + 60, g.y, { steps: 4 });
    await page.waitForTimeout(150);
    await page.mouse.down({ button: 'right' });
    const held = scrubs(await lab(page)).at(-1)!;
    await page.mouse.up();
    l = await lab(page);
    expect(commits(l)).toEqual([held.timeUs]);
    expect(l.busy).toBe(false);
    await page.mouse.move(g.left + x0 + 120, g.y, { steps: 4 });
    await page.mouse.up({ button: 'right' });
    l = await lab(page);
    expect(commits(l)).toEqual([held.timeUs]);
    expect(l.view.playheadUs).toBe(held.timeUs);
  });

  test('no browser menu opens while the track is held, and a right click at rest still gets one', async ({ page }) => {
    const g = await open(page);
    const { width: w } = await lab(page);
    const menu = () =>
      page.evaluate(() => {
        const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 });
        document.querySelector('.sw-gestures')!.dispatchEvent(e);
        return e.defaultPrevented;
      });
    expect(await menu()).toBe(false);
    await page.mouse.move(g.left + 0.4 * w, g.y);
    await page.mouse.down();
    expect(await menu()).toBe(true);
    await page.mouse.move(g.left + 0.4 * w + 60, g.y, { steps: 4 });
    expect(await menu()).toBe(true);
    await page.waitForTimeout(150);
    await page.mouse.up();
    expect(await menu()).toBe(false);
  });

  test('moving model: the playhead follows the pointer, and held 20 px from the right end the view keeps panning', async ({ page }) => {
    const g = await open(page, { model: 'moving' });
    const before = await lab(page);
    const w = before.width;
    await page.mouse.move(g.left + 0.5 * w, g.y);
    await page.mouse.down();
    for (const f of [0.45, 0.4, 0.35, 0.3]) await page.mouse.move(g.left + f * w, g.y);
    await page.waitForTimeout(100);
    expect(Math.abs((await playheadColumn(page, g)) - 0.3 * w)).toBeLessThanOrEqual(1);
    expect((await lab(page)).view.startUs).toBe(before.view.startUs);
    await page.mouse.move(g.left + w - 20, g.y);
    await page.waitForTimeout(200);
    const a = await lab(page);
    await page.waitForTimeout(300);
    const b = await lab(page);
    await page.waitForTimeout(300);
    const c = await lab(page);
    expect(a.view.startUs).toBeGreaterThan(before.view.startUs);
    expect(b.view.startUs).toBeGreaterThan(a.view.startUs);
    expect(c.view.startUs).toBeGreaterThan(b.view.startUs);
    // The playhead stays under the pointer while the view pans under both.
    expect(Math.abs((await playheadColumn(page, g)) - (w - 20))).toBeLessThanOrEqual(1);
    await page.mouse.up();
    const done = await lab(page);
    expect(commits(done)).toHaveLength(1);
    const settled = done.view.startUs;
    await page.waitForTimeout(300);
    expect((await lab(page)).view.startUs).toBe(settled);
  });

  test('snaps to a footage start, growing the knob, and not with Alt held', async ({ page }) => {
    const g = await open(page);
    const { width: w } = await lab(page);
    const px = (us: number) => (us / HOUR_US) * w;
    const x0 = 0.6 * w;
    const rest = await knobWidth(page, g, 0.75 * w);
    // Pressed and dragged a little, nowhere near a footage start.
    await page.mouse.move(g.left + x0, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + x0 - 6, g.y);
    await page.waitForTimeout(100);
    const pressed = await knobWidth(page, g, 0.75 * w);
    // Leftward by the distance to 12:05 less 4 px: within the 10 px snap distance.
    const toStart = px(START_1205 - normal.playheadUs);
    await page.mouse.move(g.left + x0 - toStart + 4, g.y);
    await page.waitForTimeout(100);
    const snapped = await knobWidth(page, g, 0.75 * w);
    let l = await lab(page);
    expect(scrubs(l).at(-1)).toMatchObject({ timeUs: START_1205, snapped: true });
    await expect(page.locator('[data-gestures]')).toHaveAttribute('data-snapped', 'true');
    expect(pressed).toBeGreaterThan(rest);
    expect(snapped).toBeGreaterThan(pressed);
    await page.waitForTimeout(100);
    await page.mouse.up();
    l = await lab(page);
    expect(commits(l)).toEqual([START_1205]);

    // The same with Alt held: the time under the pointer.
    await open(page);
    await page.keyboard.down('Alt');
    await page.mouse.move(g.left + x0, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + x0 - 6, g.y);
    await page.mouse.move(g.left + x0 - toStart + 4, g.y);
    await page.waitForTimeout(100);
    l = await lab(page);
    const last = scrubs(l).at(-1)!;
    expect(last.snapped).toBe(false);
    expect(Math.abs(last.timeUs - (START_1205 - (4 / w) * HOUR_US))).toBeLessThanOrEqual(HOUR_US / w);
    expect(await knobWidth(page, g, 0.75 * w)).toBeLessThan(snapped);
    await page.mouse.up();
    await page.keyboard.up('Alt');
    expect(commits(await lab(page))).toEqual([last.timeUs]);
  });

  test('released within the live snap distance of now, it goes live and commits nothing', async ({ page }) => {
    const c = labCase('live');
    const g = await open(page, { caseId: c.id });
    const { width: w } = await lab(page);
    // 15 px back from now is well inside max(2% of 1 h, 16 px, 1.5 s).
    expect((15 / w) * HOUR_US).toBeLessThan(liveSnapDistanceUs(HOUR_US, w));
    await mouseDrag(page, g, 0.5 * w, 15, 3);
    const during = await lab(page);
    expect(during.live).toBe(true);
    expect(scrubs(during).length).toBeGreaterThan(0);
    await page.mouse.up();
    const after = await lab(page);
    expect(after.lives).toBe(1);
    expect(after.commits).toBe(0);
    expect(after.live).toBe(true);
    expect(after.view.playheadUs).toBe(c.nowUs);
    await expect(page.locator('[data-gestures]')).toHaveAttribute('data-live', 'true');
    await expect(page.locator('[data-gestures]')).toHaveAttribute('data-lives', '1');

    // Dragged far back from now and let go there, it commits instead.
    await mouseDrag(page, g, 0.5 * w, 200, 4);
    await page.mouse.up();
    const back = await lab(page);
    expect(back.commits).toBe(1);
    expect(back.live).toBe(false);
  });

  test('a fast release glides, stops, and commits once at the model rest time for the release speed', async ({ page }) => {
    const g = await open(page);
    await record(page);
    const { width: w, view } = await lab(page);
    await flick(page, g, 0.3 * w);
    const rec = await recorded(page);
    await page.waitForTimeout(60);
    const gliding = await lab(page);
    expect(gliding.commits).toBe(0);
    await page.waitForFunction(() => (window as LabWindow).swTrackLab!.commits > 0, undefined, { timeout: 5_000 });
    const done = await lab(page);
    // The speed the track measured is the model's, over the same positions it saw.
    const v = releaseVelocityPxPerMs(rec.samples, rec.upT!);
    expect(v).toBeGreaterThan(0.5);
    const fling = flingFromPointerVelocity(rec.fromUs!, v, view.spanUs, w, { earliestUs: normalEarliest, nowUs: normal.nowUs });
    expect(fling.active).toBe(true);
    // The track and this test work it out from the same pointer positions with the same functions, so only rounding
    // can tell them apart: a microsecond.
    expect(commits(done)).toHaveLength(1);
    expect(Math.abs(commits(done)[0] - fling.restTimeUs)).toBeLessThanOrEqual(1);
    // And against the design written out here: friction 0.994 per ms, stopping at 0.02 px/ms. The speed falls as
    // v·0.994^t, so it stops after T = ln(0.02/v)/ln(0.994) ms, having gone ∫v·0.994^t dt = (v - 0.02)/-ln(0.994) px;
    // rightward is into the past.
    const travelledPx = (v - 0.02) / -Math.log(0.994);
    const designRestUs = rec.fromUs! - (travelledPx / w) * view.spanUs;
    expect(Math.abs(commits(done)[0] - designRestUs)).toBeLessThanOrEqual(2);
    // The time kept changing after the release, and was never snapped while gliding.
    const after = scrubs(done).filter((r) => r.at > rec.upAt && r.timeUs !== rec.fromUs);
    expect(after.length).toBeGreaterThan(3);
    expect(after.every((r) => !r.snapped)).toBe(true);
    expect(new Set(after.map((r) => r.timeUs)).size).toBe(after.length);
    // Rightward is into the past, and it went on past where the pointer let go.
    expect(fling.restTimeUs).toBeLessThan(rec.fromUs!);
    await page.waitForTimeout(500);
    expect((await lab(page)).commits).toBe(1);
  });

  test('a press during the glide stops it there', async ({ page }) => {
    const g = await open(page);
    const { width: w } = await lab(page);
    await flick(page, g, 0.3 * w);
    await page.waitForTimeout(70);
    await page.mouse.down();
    await page.waitForTimeout(50);
    const held = await lab(page);
    expect(held.commits).toBe(0);
    await page.waitForTimeout(250);
    const still = await lab(page);
    expect(still.view.playheadUs).toBe(held.view.playheadUs);
    await page.mouse.up();
    const done = await lab(page);
    expect(commits(done)).toEqual([held.view.playheadUs]);
    await page.waitForTimeout(1_000);
    expect((await lab(page)).commits).toBe(1);
  });

  test('under reduced motion a fast release commits at once, without a glide', async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    const g = await open(page);
    await record(page);
    const { width: w } = await lab(page);
    await flick(page, g, 0.3 * w);
    const rec = await recorded(page);
    const done = await lab(page);
    expect(commits(done)).toEqual([rec.fromUs]);
    await page.waitForTimeout(300);
    const later = await lab(page);
    expect(later.reports.length).toBe(done.reports.length);
  });

  test('a vertical wheel zooms and the page does not scroll; a Ctrl wheel zooms with the pinch sensitivity', async ({ page }) => {
    const g = await open(page, {}, { tall: true });
    await record(page);
    const before = await lab(page);
    expect(await page.evaluate(() => document.scrollingElement!.scrollHeight > innerHeight)).toBe(true);
    await page.mouse.move(g.left + 0.5 * before.width, g.y);
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(150);
    const zoomed = await lab(page);
    const wheels = (await recorded(page)).wheels;
    expect(wheels.length).toBeGreaterThan(0);
    const spanAfter = wheels.reduce((s, e) => zoomSpanByWheel(s, e.dy, e.ctrl), before.view.spanUs);
    expect(zoomed.view.spanUs).toBe(spanAfter);
    expect(zoomed.view.spanUs).toBeGreaterThan(before.view.spanUs);
    expect(zoomed.view.playheadUs).toBe(before.view.playheadUs);
    expect(await page.evaluate(() => scrollY)).toBe(0);
    expect(zoomed.reports).toEqual([]);

    await page.keyboard.down('Control');
    await page.mouse.wheel(0, -40);
    await page.keyboard.up('Control');
    await page.waitForTimeout(150);
    const pinched = await lab(page);
    const ctrl = (await recorded(page)).wheels.slice(wheels.length);
    expect(ctrl.length).toBeGreaterThan(0);
    expect(ctrl.every((e) => e.ctrl)).toBe(true);
    expect(pinched.view.spanUs).toBe(ctrl.reduce((s, e) => zoomSpanByWheel(s, e.dy, true), zoomed.view.spanUs));
    expect(pinched.view.spanUs).toBeLessThan(zoomed.view.spanUs);
    expect(await page.evaluate(() => scrollY)).toBe(0);
    expect(await page.evaluate(() => visualViewport?.scale ?? 1)).toBe(1);
  });

  test('a trackpad pinch reported as gesture events (Safari) zooms the track and not the page', async ({ page }) => {
    // Dispatched in both browsers: Safari sends gesturestart, gesturechange and gestureend with a scale for a trackpad
    // pinch, and no test can make a real one.
    await open(page);
    const before = await lab(page);
    const prevented = await page.evaluate(() => {
      const el = document.querySelector('.sw-gestures')!;
      const send = (type: string, scale: number) => {
        const e = new Event(type, { bubbles: true, cancelable: true });
        Object.defineProperty(e, 'scale', { value: scale });
        el.dispatchEvent(e);
        return e.defaultPrevented;
      };
      return [send('gesturestart', 1), send('gesturechange', 1.5), send('gesturechange', 2), send('gestureend', 2)];
    });
    expect(prevented).toEqual([true, true, true, true]);
    const after = await lab(page);
    expect(after.view.spanUs).toBe(before.view.spanUs / 2);
    expect(after.view.playheadUs).toBe(before.view.playheadUs);
    expect(after.reports).toEqual([]);
    expect(after.busy).toBe(false);
  });

  test('a horizontal wheel pans and commits once, 350 ms after its last movement', async ({ page }) => {
    const g = await open(page, {}, { tall: true });
    await record(page);
    const before = await lab(page);
    await page.mouse.move(g.left + 0.5 * before.width, g.y);
    await page.mouse.wheel(40, 0);
    await page.waitForTimeout(200);
    await page.mouse.wheel(40, 0);
    const lastWheel = (await recorded(page)).wheels.at(-1)!.t;
    const mid = await lab(page);
    expect(scrubs(mid).length).toBeGreaterThan(0);
    expect(mid.view.playheadUs).toBeGreaterThan(before.view.playheadUs);
    expect(mid.commits).toBe(0);
    await page.waitForFunction(() => (window as LabWindow).swTrackLab!.commits > 0, undefined, { timeout: 2_000 });
    const done = await lab(page);
    const commit = done.reports.find((r) => r.kind === 'commit')!;
    // Not before the 350 ms are up, and not long after.
    expect(commit.at - lastWheel).toBeGreaterThanOrEqual(WHEEL_PAN_COMMIT_DELAY_MS);
    expect(commit.at - lastWheel).toBeLessThan(WHEEL_PAN_COMMIT_DELAY_MS + 250);
    expect(commits(done)).toEqual([mid.view.playheadUs]);
    expect(await page.evaluate(() => [scrollX, scrollY])).toEqual([0, 0]);
    await page.waitForTimeout(500);
    expect((await lab(page)).commits).toBe(1);
  });

  test('a drag of N moves draws no more than N times, nothing two seconds after, and nothing is left after removal', async ({ page }) => {
    const g = await open(page);
    const { width: w } = await lab(page);
    await page.mouse.move(g.left + 0.4 * w, g.y);
    await page.mouse.down();
    await page.waitForTimeout(100);
    const d0 = (await lab(page)).draws;
    const n = 20;
    for (let i = 1; i <= n; i++) {
      await page.mouse.move(g.left + 0.4 * w + 6 * i, g.y);
      await page.waitForTimeout(20);
    }
    await page.waitForTimeout(100);
    const d1 = (await lab(page)).draws;
    expect(d1 - d0).toBeGreaterThan(0);
    expect(d1 - d0).toBeLessThanOrEqual(n);
    expect(await page.evaluate(() => (window as LabWindow).swRunning!.listeners.get('window:blur'))).toBe(1);
    await page.mouse.up();
    // The window is watched only while a gesture is under way.
    const after = await page.evaluate(() => Object.fromEntries((window as LabWindow).swRunning!.listeners));
    expect(after['window:blur']).toBe(0);
    await page.waitForTimeout(200);
    const d2 = (await lab(page)).draws;
    await page.waitForTimeout(2_000);
    expect((await lab(page)).draws).toBe(d2);

    // Removed during a glide, and again during a wheel pan: nothing runs on, nothing is reported.
    for (const start of ['glide', 'wheel'] as const) {
      await open(page);
      await page.evaluate(() => (window as LabWindow).swRunning!.timers.clear());
      if (start === 'glide') await flick(page, g, 0.3 * w);
      else {
        await page.mouse.move(g.left + 0.5 * w, g.y);
        await page.mouse.wheel(40, 0);
        await page.waitForTimeout(50);
      }
      // What was reported is counted in the same page task as the removal, so no frame can report in between.
      const removed = await page.evaluate(() => {
        const l = (window as LabWindow).swTrackLab!;
        const seen = { busy: l.busy, reports: l.reports.length, blur: (window as LabWindow).swRunning!.listeners.get('window:blur') };
        l.setMounted(false);
        return seen;
      });
      expect(removed.busy, start).toBe(true);
      expect(removed.blur, start).toBe(1);
      await expect(page.locator('.sw-gestures')).toHaveCount(0);
      await page.waitForTimeout(100);
      const frames = await page.evaluate(() => (window as LabWindow).swRunning!.frames);
      await page.waitForTimeout(600);
      const left = await page.evaluate(() => {
        const r = (window as LabWindow).swRunning!;
        return { frames: r.frames, timers: r.timers.size, listeners: Object.fromEntries(r.listeners) };
      });
      expect(left.frames, `${start}: frames asked for after removal`).toBe(frames);
      expect(left.timers, `${start}: timers pending after removal`).toBe(0);
      expect(left.listeners['window:blur'] ?? 0, start).toBe(0);
      expect(left.listeners['document:visibilitychange'] ?? 0, start).toBe(0);
      const after = await lab(page);
      expect(after.reports.length, start).toBe(removed.reports);
      expect(after.commits, start).toBe(0);
      // The lab's bound busy flag does not stay set after the track is gone.
      expect(after.busy, start).toBe(false);
    }
  });

  test('the parent can take the view back: a new case, a narrower track, cancel()', async ({ page }) => {
    // A new case chosen during a glide: its view stands, and nothing is committed.
    let g = await open(page);
    const { width: w } = await lab(page);
    await flick(page, g, 0.3 * w);
    await page.waitForTimeout(40);
    expect((await lab(page)).busy).toBe(true);
    await page.selectOption('select[name="case"]', 'sub-only');
    await page.waitForTimeout(50);
    const switched = await lab(page);
    expect(switched.busy).toBe(false);
    expect(switched.view.playheadUs).toBe(labCase('sub-only').playheadUs);
    await page.waitForTimeout(600);
    const later = await lab(page);
    expect(later.view).toEqual(switched.view);
    expect(later.commits).toBe(0);
    expect(later.lives).toBe(0);

    // The track narrowed during a wheel pan: the pan commits at the new width.
    g = await open(page);
    await page.mouse.move(g.left + 0.5 * w, g.y);
    await page.mouse.wheel(40, 0);
    await page.waitForTimeout(30);
    await page.setViewportSize({ width: 1000, height: 700 });
    await page.waitForFunction(() => (window as LabWindow).swTrackLab!.commits > 0, undefined, { timeout: 2_000 });
    const narrowed = await lab(page);
    expect(narrowed.width).toBeLessThan(w);
    expect(narrowed.view.widthPx).toBe(narrowed.width);
    expect(commits(narrowed)).toHaveLength(1);
    await page.setViewportSize({ width: 1440, height: 700 });

    // cancel() during a drag: the view goes back, and nothing is committed.
    g = await open(page);
    const before = await lab(page);
    await mouseDrag(page, g, 0.4 * w, 120);
    expect((await lab(page)).view.playheadUs).not.toBe(before.view.playheadUs);
    await page.evaluate(() => (window as LabWindow).swTrackLab!.cancel());
    const cancelled = await lab(page);
    expect(cancelled.view).toEqual(before.view);
    expect(cancelled.reports.at(-1)?.kind).toBe('scrub-end');
    expect(cancelled.busy).toBe(false);
    await page.mouse.move(g.left + 100, g.y);
    await page.mouse.up();
    const after = await lab(page);
    expect(after.commits).toBe(0);
    expect(after.view).toEqual(before.view);
  });

  test('a mouse drag taken away by lost capture, the window losing focus or the tab being hidden puts the view back', async ({ page }) => {
    for (const how of ['capture', 'blur', 'hidden'] as const) {
      const g = await open(page);
      const before = await lab(page);
      await page.evaluate(() => {
        const w = window as Window & { swPointerId?: number };
        window.addEventListener('pointerdown', (e) => (w.swPointerId = e.pointerId), true);
      });
      await mouseDrag(page, g, 0.4 * before.width, 120);
      expect(scrubs(await lab(page)).length).toBeGreaterThan(0);
      await page.evaluate((how) => {
        const el = document.querySelector('.sw-gestures')!;
        // The browser's own lostpointercapture, by taking the capture away while the button is still down.
        if (how === 'capture') el.releasePointerCapture((window as Window & { swPointerId?: number }).swPointerId!);
        else if (how === 'blur') window.dispatchEvent(new Event('blur'));
        else {
          Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
          document.dispatchEvent(new Event('visibilitychange'));
          Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
        }
      }, how);
      // Lost capture is delivered before the pointer's next event, so the pointer moves once more first.
      if (how === 'capture') await page.mouse.move(g.left + 0.4 * before.width + 140, g.y);
      const taken = await lab(page);
      expect(taken.view, how).toEqual(before.view);
      expect(taken.reports.at(-1)?.kind, how).toBe('scrub-end');
      await page.mouse.move(g.left + 100, g.y);
      await page.mouse.up();
      const after = await lab(page);
      expect(after.commits, how).toBe(0);
      expect(after.view, how).toEqual(before.view);
    }
  });

  test('the track without gestures answers to nothing', async ({ page }) => {
    const g = await open(page, {}, { gestures: false });
    const before = await lab(page);
    expect(await page.locator('.sw-gestures').count()).toBe(0);
    expect(await page.locator('[data-gestures]').count()).toBe(0);
    await mouseDrag(page, g, 0.4 * before.width, 150);
    await page.mouse.up();
    await page.mouse.wheel(0, 200);
    await page.waitForTimeout(100);
    const after = await lab(page);
    expect(after.view).toEqual(before.view);
    expect(after.reports).toEqual([]);
    expect(await page.evaluate(() => getComputedStyle(document.querySelector('.sw-track')!).touchAction)).toBe('auto');
  });
});

test.describe('with fingers', () => {
  test('touch sizes: 7 px is still a tap, 9 px is a drag', async ({ page, browserName }) => {
    for (const [dx, tap] of [[7, true], [9, false]] as const) {
      const g = await open(page, { pointer: 'touch' });
      expect(g.height).toBe(timelineSizes('touch')['--sw-track-hit']);
      const before = await lab(page);
      const fingers = new Fingers(page, browserName === 'chromium');
      await notePointerTypes(page);
      const x = Math.round(0.3 * before.width);
      await fingers.start(1, g.left + x, g.y);
      await fingers.move(1, g.left + x + dx / 2, g.y);
      await fingers.move(1, g.left + x + dx, g.y);
      await page.waitForTimeout(150);
      await fingers.end();
      const after = await lab(page);
      expect(await pointerTypes(page)).toEqual(['touch']);
      if (tap) {
        expect(scrubs(after), `${dx} px`).toEqual([]);
        expect(commits(after), `${dx} px`).toEqual([xToTime(before.view, x + dx)]);
      } else {
        expect(scrubs(after).length, `${dx} px`).toBeGreaterThan(0);
        expect(commits(after), `${dx} px`).toEqual([scrubs(after).at(-1)!.timeUs]);
        expect(Math.abs(commits(after)[0] - (before.view.playheadUs - (dx / before.width) * HOUR_US))).toBeLessThanOrEqual(HOUR_US / before.width);
      }
    }
  });

  test('a horizontal finger drag scrubs and never scrolls the page sideways', async ({ page, browserName }) => {
    const g = await open(page, { pointer: 'touch' }, { tall: true, wide: true }, 1440);
    const before = await lab(page);
    // The page can scroll sideways, so a scroll that stays at 0 means the track kept the drag.
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth > innerWidth)).toBe(true);
    const fingers = new Fingers(page, browserName === 'chromium');
    const x = 0.6 * before.width;
    await fingers.start(1, g.left + x, g.y);
    for (let i = 1; i <= 8; i++) await fingers.move(1, g.left + x - 20 * i, g.y);
    await page.waitForTimeout(150);
    await fingers.end();
    const after = await lab(page);
    expect(commits(after)).toHaveLength(1);
    expect(commits(after)[0]).toBeGreaterThan(before.view.playheadUs);
    expect(await page.evaluate(() => [scrollX, scrollY])).toEqual([0, 0]);
    if (browserName === 'chromium') {
      // The same swipe below the track does scroll the page sideways.
      const cdp = await page.context().newCDPSession(page);
      await cdp.send('Input.synthesizeScrollGesture', { x: g.left + x, y: g.top + g.height + 60, xDistance: -300, gestureSourceType: 'touch', speed: 1200 });
      await page.waitForTimeout(200);
      expect(await page.evaluate(() => scrollX)).toBeGreaterThan(100);
    }
  });

  test('a pinch zooms: the playhead time holds in the fixed model, the time between the fingers in the moving model', async ({ page, browserName }) => {
    for (const model of ['fixed', 'moving'] as const) {
      const g = await open(page, { pointer: 'touch', model });
      const before = await lab(page);
      const w = before.width;
      const fingers = new Fingers(page, browserName === 'chromium');
      await notePointerTypes(page);
      const mid = 0.5 * w;
      await fingers.start(1, g.left + mid - 100, g.y);
      await fingers.start(2, g.left + mid + 100, g.y);
      for (let i = 1; i <= 5; i++) {
        await fingers.move(1, g.left + mid - 100 - 20 * i, g.y);
        await fingers.move(2, g.left + mid + 100 + 20 * i, g.y);
      }
      await page.waitForTimeout(100);
      expect(await pointerTypes(page)).toEqual(['touch', 'touch']);
      const pinched = await lab(page);
      expect(pinched.view.spanUs, model).toBeLessThan(before.view.spanUs);
      // Twice the distance between the fingers: half the span.
      expect(pinched.view.spanUs, model).toBeCloseTo(before.view.spanUs / 2, -3);
      if (model === 'fixed') {
        expect(pinched.view.playheadUs).toBe(before.view.playheadUs);
        expect(playheadX(pinched.view)).toBeCloseTo(0.75 * w, 6);
      } else {
        expect(Math.abs(xToTime(pinched.view, mid) - xToTime(before.view, mid))).toBeLessThanOrEqual(1);
        expect(pinched.view.playheadUs).toBe(before.view.playheadUs);
      }
      await fingers.end();
      const after = await lab(page);
      expect(after.reports, model).toEqual([]);
      expect(after.view.spanUs, model).toBe(pinched.view.spanUs);
      expect(await page.evaluate(() => visualViewport?.scale ?? 1)).toBe(1);
    }
  });

  test('a pinch let go one finger at a time keeps the window watched until the last finger is up', async ({ page, browserName }) => {
    const g = await open(page, { pointer: 'touch' });
    const before = await lab(page);
    const fingers = new Fingers(page, browserName === 'chromium');
    const blur = () => page.evaluate(() => (window as LabWindow).swRunning!.listeners.get('window:blur') ?? 0);
    const mid = 0.5 * before.width;
    await fingers.start(1, g.left + mid - 100, g.y);
    await fingers.start(2, g.left + mid + 100, g.y);
    for (let i = 1; i <= 3; i++) await fingers.move(2, g.left + mid + 100 + 30 * i, g.y);
    await page.waitForTimeout(50);
    expect((await lab(page)).view.spanUs).toBeLessThan(before.view.spanUs);
    expect(await blur()).toBe(1);
    await fingers.lift(2);
    await page.waitForTimeout(50);
    // The pinch is over (the lab is no longer busy), and one finger is still down.
    expect((await lab(page)).busy).toBe(false);
    expect(await blur()).toBe(1);
    await fingers.end();
    await page.waitForTimeout(50);
    expect(await blur()).toBe(0);
    expect((await lab(page)).reports).toEqual([]);
  });

  test('a vertical swipe that starts on the track scrolls the page and reports nothing', async ({ page, browserName }) => {
    const g = await open(page, { pointer: 'touch' }, { tall: true });
    const before = await lab(page);
    expect(await page.evaluate(() => getComputedStyle(document.querySelector('.sw-gestures')!).touchAction)).toBe('pan-y');
    if (browserName === 'chromium') {
      const cdp = await page.context().newCDPSession(page);
      await cdp.send('Input.synthesizeScrollGesture', {
        x: g.left + 0.5 * before.width,
        y: g.y,
        yDistance: -300,
        gestureSourceType: 'touch',
        speed: 1200,
      });
      await page.waitForTimeout(200);
      expect(await page.evaluate(() => scrollY)).toBeGreaterThan(100);
    } else {
      // No real touch in WebKit: what the browser does with a vertical swipe on pan-y is cancel the pointer, so that is
      // what is dispatched here, after a short vertical move.
      const fingers = new Fingers(page, false);
      await fingers.start(1, g.left + 0.5 * before.width, g.y);
      await fingers.move(1, g.left + 0.5 * before.width + 2, g.y - 30);
      await fingers.cancel();
    }
    const after = await lab(page);
    expect(after.reports).toEqual([]);
    expect(after.view).toEqual(before.view);
  });

  test('a drag ended by a cancelled pointer leaves the view where it began and commits nothing', async ({ page, browserName }) => {
    const g = await open(page, { pointer: 'touch' });
    const before = await lab(page);
    const fingers = new Fingers(page, browserName === 'chromium');
    const x = 0.5 * before.width;
    await fingers.start(1, g.left + x, g.y);
    for (let i = 1; i <= 6; i++) await fingers.move(1, g.left + x + 20 * i, g.y);
    await page.waitForTimeout(50);
    const during = await lab(page);
    expect(scrubs(during).length).toBeGreaterThan(0);
    expect(during.view.playheadUs).not.toBe(before.view.playheadUs);
    await fingers.cancel();
    const after = await lab(page);
    expect(after.view).toEqual(before.view);
    expect(after.commits).toBe(0);
    expect(after.lives).toBe(0);
    expect(after.reports.at(-1)?.kind).toBe('scrub-end');
    expect(after.busy).toBe(false);
  });
});

test('the lab shows what the track reports, as text and as data attributes', async ({ page }) => {
  const g = await open(page);
  const status = page.locator('[data-gestures]');
  await expect(status).toHaveAttribute('data-live', 'false');
  await expect(status).toHaveAttribute('data-commits', '0');
  await expect(status).toContainText('Under the playhead –');
  const { width: w } = await lab(page);
  await mouseDrag(page, g, 0.4 * w, (10 * MIN_US * w) / HOUR_US);
  // About ten minutes back from 12:00 London; the text gives the time with seconds, as the attribute does.
  const scrubUs = Number(await status.getAttribute('data-scrub-us'));
  expect(Math.abs(scrubUs - (normal.playheadUs - 10 * MIN_US))).toBeLessThanOrEqual(HOUR_US / w);
  const text = formatTime(scrubUs, normal.timeZone, true);
  expect(text).toMatch(/^11:(49|50):\d\d$/);
  await expect(status).toHaveAttribute('data-snapped', 'false');
  await expect(status).toContainText(`Under the playhead ${text} ·`);
  await page.mouse.up();
  await expect(status).toContainText(`last commit ${text}`);
  await expect(status).toHaveAttribute('data-committed-us', String(scrubUs));
  await expect(status).toContainText('commits 1');
  await expect(status).toHaveAttribute('data-commits', '1');
});
