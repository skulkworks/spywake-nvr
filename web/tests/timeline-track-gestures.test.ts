import { describe, expect, it, vi } from 'vitest';
import { prepareCoverageHistory, type CoverageHistory, type CoverageSummaryRun } from '../src/ui/timeline/coverage';
import { buildTrackItems, trackItemsBuilds, type PlainMotionSetting, type TimelineEvent, type TrackItemsLayout } from '../src/ui/timeline/events';
import { flingFromPointerVelocity, flingPositionAt, releaseVelocityPxPerMs } from '../src/ui/timeline/fling';
import type { PointerKind } from '../src/ui/timeline/sizes';
import { liveSnapDistanceUs, snapDragTime } from '../src/ui/timeline/snap';
import {
  GESTURE_FRAME_MAX_MS,
  TrackGestures,
  type GestureContext,
  type GesturePointer,
  type GestureReport,
  type GestureStep,
  type GestureWheel,
} from '../src/ui/timeline/track-gestures';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView, panMovingView, playheadX, timeToX, xToTime, type TimelineView } from '../src/ui/timeline/view';
import { SPAN_MAX_US, SPAN_MIN_US, zoomSpanByPinch, zoomSpanByWheel } from '../src/ui/timeline/zoom';

// Invented coverage in UTC: footage from 1 December, now 13 December 15:00, the playhead at 12:00. A 1 h view 1200 px
// wide puts 3 s in each pixel, so the arithmetic below can be written out.
const us = (iso: string) => Date.parse(iso) * 1_000;
const NOW = us('2026-12-13T15:00:00Z');
const P = us('2026-12-13T12:00:00Z');
const EARLIEST = us('2026-12-01T00:00:00Z');
const W = 1200;
const PX = HOUR_US / W; // 3 s

function runs(...pairs: Array<[string, string]>): CoverageSummaryRun[] {
  return pairs.map(([a, b]) => ({ start_us: us(a), end_us: us(b), recorded_us: us(b) - us(a) }));
}

const list = runs(
  ['2026-12-12T00:00:00Z', '2026-12-13T06:00:00Z'],
  ['2026-12-13T08:14:00Z', '2026-12-13T11:50:00Z'],
  ['2026-12-13T12:05:00Z', '2026-12-13T12:09:00Z'],
  ['2026-12-13T12:11:00Z', '2026-12-13T14:58:00Z'],
);
const coverage = prepareCoverageHistory({
  items: [
    { stream: 'main', earliest_us: EARLIEST, runs: list },
    { stream: 'sub', earliest_us: EARLIEST, runs: list },
  ],
  nowUs: NOW,
  loadedDays: new Set(['2026-12-12', '2026-12-13']),
  timeZone: 'UTC',
});

// The snap is watched (and still does its work) so a test can count what one move hands it.
vi.mock('../src/ui/timeline/snap', async (importOriginal) => {
  const real = await importOriginal<typeof import('../src/ui/timeline/snap')>();
  return { ...real, snapDragTime: vi.fn(real.snapDragTime) };
});

function coverageOf(list: CoverageSummaryRun[], earliestUs = EARLIEST): CoverageHistory {
  return prepareCoverageHistory({
    items: [{ stream: 'main', earliest_us: earliestUs, runs: list }],
    nowUs: NOW,
    loadedDays: new Set(['2026-12-12', '2026-12-13']),
    timeZone: 'UTC',
  });
}

const fixed = (playheadUs = P, spanUs = HOUR_US) => createTimelineView({ model: 'fixed', playheadUs, spanUs, widthPx: W });
/** Moving model: 11:15 to 12:15 with the playhead at 12:00 (x 900). */
const moving = (spanUs = HOUR_US) => createTimelineView({ model: 'moving', playheadUs: P, spanUs, widthPx: W, viewEndUs: P + spanUs / 4 });

/** Plays the parent: applies each step's view, keeps the reports, and builds the context for the next input. */
class Rig {
  readonly m = new TrackGestures();
  reports: GestureReport[] = [];
  readonly start: TimelineView;

  constructor(
    public view: TimelineView,
    /** `pointer` is the kind of pointer each input has unless it says otherwise. */
    public opts: {
      pointer?: PointerKind;
      reducedMotion?: boolean;
      nowUs?: number;
      coverage?: CoverageHistory;
      live?: boolean;
      events?: readonly TimelineEvent[];
      plainMotion?: PlainMotionSetting;
      layout?: TrackItemsLayout;
    } = {},
  ) {
    this.start = view;
  }

  ctx(): GestureContext {
    return {
      view: this.view,
      nowUs: this.opts.nowUs ?? NOW,
      coverage: this.opts.coverage ?? coverage,
      reducedMotion: this.opts.reducedMotion ?? false,
      live: this.opts.live ?? false,
      ...(this.opts.events ? { events: this.opts.events } : {}),
      ...(this.opts.pointer ? { pointer: this.opts.pointer } : {}),
      ...(this.opts.plainMotion ? { plainMotion: this.opts.plainMotion } : {}),
      ...(this.opts.layout ? { layout: this.opts.layout } : {}),
    };
  }

  private apply(s: GestureStep): GestureStep {
    if (s.view) this.view = s.view;
    this.reports.push(...s.reports);
    return s;
  }

  ptr(x: number, t: number, o: Partial<GesturePointer> = {}): GesturePointer {
    return { id: 1, kind: this.opts.pointer === 'touch' ? 'touch' : 'mouse', button: 0, buttons: 1, x, y: 40, t, altKey: false, ...o };
  }

  down(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.down(this.ptr(x, t, o), this.ctx()));
  }
  move(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.move(this.ptr(x, t, o), this.ctx()));
  }
  up(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.up(this.ptr(x, t, o), this.ctx()));
  }
  cancel(id: number | null) {
    return this.apply(this.m.cancel(id, this.ctx()));
  }
  wheel(w: Partial<GestureWheel> & { t: number }) {
    return this.apply(this.m.wheel({ x: 600, deltaX: 0, deltaY: 0, deltaMode: 0, ctrlKey: false, shiftKey: false, ...w }, this.ctx()));
  }
  frame(t: number) {
    return this.apply(this.m.frame(t, this.ctx()));
  }
  timer(t: number) {
    return this.apply(this.m.timer(t, this.ctx()));
  }

  /** A press at x0 dragged by dx in `steps` moves 16 ms apart from t0, then held still for 200 ms. Returns the release time. */
  drag(x0: number, dx: number, t0 = 0, steps = 1, o: Partial<GesturePointer> = {}): number {
    this.down(x0, t0, o);
    let t = t0;
    for (let i = 1; i <= steps; i++) this.move(x0 + (dx * i) / steps, (t += 16), o);
    return t + 200;
  }

  kinds(): string[] {
    return this.reports.map((r) => r.kind);
  }
  commits(): number[] {
    return this.reports.flatMap((r) => (r.kind === 'commit' ? [r.timeUs] : []));
  }
  lastScrub() {
    return this.reports.filter((r) => r.kind === 'scrub').at(-1);
  }
}

describe('tap and drag', () => {
  it.each([
    { pointer: 'mouse' as const, dx: 3, tap: true },
    { pointer: 'mouse' as const, dx: -4, tap: true },
    { pointer: 'mouse' as const, dx: 5, tap: false },
    { pointer: 'touch' as const, dx: 7, tap: true },
    { pointer: 'touch' as const, dx: 8, tap: true },
    { pointer: 'touch' as const, dx: -9, tap: false },
  ])('a $pointer press moved $dx px is a tap: $tap', ({ pointer, dx, tap }) => {
    const r = new Rig(fixed(), { pointer });
    const end = r.drag(600, dx);
    r.up(600 + dx, end);
    // The view runs 11:15 to 12:15. A tap commits the time under the pointer where it was let go; a drag commits the
    // time under the playhead, moved by dx at 3 s a pixel (rightward is earlier).
    const want = tap ? us('2026-12-13T11:15:00Z') + (600 + dx) * PX : P - dx * PX;
    expect(r.commits()).toEqual([want]);
    expect(r.kinds()).toEqual(tap ? ['commit'] : ['scrub', 'scrub-end', 'commit']);
    expect(r.view.playheadUs).toBe(want);
  });

  it('keeps the fixed playhead three quarters along while the track slides under the pointer', () => {
    const r = new Rig(fixed());
    r.down(400, 0);
    for (const [x, t] of [[420, 16], [380, 32], [300, 48], [260, 64]]) {
      r.move(x, t);
      expect(playheadX(r.view)).toBeCloseTo(900, 9);
      expect(r.view.playheadUs).toBe(P - (x - 400) * PX);
      expect(r.view.spanUs).toBe(HOUR_US);
    }
    r.up(260, 300);
    expect(r.commits()).toEqual([P + 140 * PX]);
  });

  it('moves the playhead with the pointer in the moving model and leaves the view where it is', () => {
    const r = new Rig(moving());
    r.down(300, 0);
    r.move(400, 16);
    // x 400 on 11:15–12:15 is 11:35.
    expect(r.view.playheadUs).toBe(us('2026-12-13T11:35:00Z'));
    expect(r.view.startUs).toBe(r.start.startUs);
    expect(playheadX(r.view)).toBeCloseTo(400, 9);
    r.move(-50, 32);
    // Past the left end the playhead stays at the end.
    expect(r.view.playheadUs).toBe(xToTime(r.view, 0));
    r.move(500, 48);
    r.up(500, 300);
    expect(r.commits()).toEqual([us('2026-12-13T11:40:00Z')]);
    expect(r.view.startUs).toBe(r.start.startUs);
  });

  it('answers to the primary button only', () => {
    const r = new Rig(fixed());
    for (const button of [1, 2, 3]) {
      r.down(600, 0, { button });
      r.move(700, 16, { button });
      r.up(700, 200, { button });
    }
    expect(r.reports).toEqual([]);
    expect(r.view).toBe(r.start);
    expect(r.m.busy).toBe(false);
  });

  it('says when a pointer is held on the track', () => {
    const r = new Rig(fixed());
    expect(r.m.holding).toBe(false);
    r.down(600, 0);
    expect(r.m.holding).toBe(true);
    r.move(760, 10);
    r.up(760, 20);
    // Gliding, nothing is held.
    expect(r.m.busy).toBe(true);
    expect(r.m.holding).toBe(false);
  });

  it('ends a primary-button drag only when the primary button is let go', () => {
    // Left down, drag, right down, right up, drag on, left up: one commit, at the last position.
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(640, 16);
    r.move(640, 30, { button: 2, buttons: 3 });
    r.move(640, 60, { button: 2, buttons: 1 });
    expect(r.commits()).toEqual([]);
    expect(r.m.busy).toBe(true);
    r.move(680, 80);
    r.up(680, 300, { buttons: 0 });
    expect(r.commits()).toEqual([P - 80 * PX]);

    // Left down, drag, right down, left up (a move without the primary), right up: one commit, where left was let go.
    const s = new Rig(fixed());
    s.down(600, 0);
    s.move(640, 16);
    s.move(640, 30, { button: 2, buttons: 3 });
    s.move(640, 250, { button: 0, buttons: 2 });
    expect(s.commits()).toEqual([P - 40 * PX]);
    expect(s.m.busy).toBe(false);
    s.move(700, 260, { buttons: 2 });
    s.up(700, 300, { button: 2, buttons: 0 });
    expect(s.commits()).toEqual([P - 40 * PX]);
  });

  it('lets a pen drag carry on when a finger or another pen lands', () => {
    for (const second of ['touch', 'pen'] as const) {
      const r = new Rig(fixed());
      r.down(600, 0, { kind: 'pen' });
      r.move(640, 16, { kind: 'pen' });
      r.down(200, 20, { id: 2, kind: second });
      r.move(100, 30, { id: 2, kind: second });
      expect(r.view.spanUs, second).toBe(HOUR_US);
      r.move(660, 40, { kind: 'pen' });
      r.up(660, 300, { kind: 'pen', buttons: 0 });
      expect(r.commits(), second).toEqual([P - 60 * PX]);
    }
    // A finger drag carries on when a pen lands.
    const f = new Rig(fixed());
    f.down(600, 0, { kind: 'touch' });
    f.move(640, 16, { kind: 'touch' });
    f.down(200, 20, { id: 2, kind: 'pen' });
    f.move(660, 40, { kind: 'touch' });
    f.up(660, 300, { kind: 'touch' });
    expect(f.commits()).toEqual([P - 60 * PX]);
  });

  it('ignores a second mouse press and a stray pointer during a drag', () => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(650, 16);
    r.down(100, 20, { id: 2 });
    r.move(110, 24, { id: 9 });
    r.up(110, 28, { id: 9 });
    r.up(650, 300);
    expect(r.commits()).toEqual([P - 50 * PX]);
  });

  it('holds a drag between the oldest footage and now', () => {
    const r = new Rig(fixed(P, DAY_US));
    r.down(600, 0, { altKey: true });
    r.move(600 + 100_000, 16, { altKey: true });
    expect(r.view.playheadUs).toBe(EARLIEST);
    r.move(600 - 100_000, 32, { altKey: true });
    expect(r.view.playheadUs).toBe(NOW);
  });

  it('draws the knob pressed while held and snapped while snapped', () => {
    const r = new Rig(fixed());
    expect(r.m.knob).toBe('rest');
    r.down(600, 0);
    expect(r.m.knob).toBe('pressed');
    r.move(503, 16); // 12:04:51, 9 s from the footage start at 12:05
    expect(r.m.knob).toBe('snapped');
    r.move(450, 32); // 12:07:30
    expect(r.m.knob).toBe('pressed');
    r.up(450, 300);
    expect(r.m.knob).toBe('rest');
  });
});

describe('the dragging pointer chooses the slop and the snap distance', () => {
  // The footage start at 12:05 is 100 px left of the fixed playhead's time; 86 px left is 14 px (42 s) short of it.
  it('gives a finger the touch sizes on a track drawn for a mouse', () => {
    const finger = { kind: 'touch' as const };
    for (const [dx, tap] of [[6, true], [9, false]] as const) {
      const r = new Rig(fixed(), { pointer: 'mouse' });
      r.up(600 + dx, r.drag(600, dx, 0, 1, finger), finger);
      expect(r.kinds().includes('scrub'), `${dx} px`).toBe(!tap);
    }
    const r = new Rig(fixed(), { pointer: 'mouse' });
    r.drag(600, -86, 0, 1, finger);
    expect(r.lastScrub()).toEqual({ kind: 'scrub', timeUs: us('2026-12-13T12:05:00Z'), snapped: true });
  });

  it('gives a mouse the mouse sizes on a track drawn for touch', () => {
    const mouse = { kind: 'mouse' as const };
    const r = new Rig(fixed(), { pointer: 'touch' });
    r.drag(600, 5, 0, 1, mouse);
    expect(r.kinds()).toEqual(['scrub']);
    const s = new Rig(fixed(), { pointer: 'touch' });
    s.drag(600, -86, 0, 1, mouse);
    expect(s.lastScrub()).toEqual({ kind: 'scrub', timeUs: us('2026-12-13T12:04:18Z'), snapped: false });
  });

  it('gives a pen the mouse sizes', () => {
    const pen = { kind: 'pen' as const };
    const r = new Rig(fixed(), { pointer: 'touch' });
    r.drag(600, 5, 0, 1, pen);
    expect(r.kinds()).toEqual(['scrub']);
  });
});

describe('edge panning in the moving model', () => {
  it('pans at the model rate for as long as the pointer stays near an end', () => {
    const r = new Rig(moving());
    r.down(800, 0, { altKey: true });
    r.move(1180, 16, { altKey: true }); // 20 px from the right end
    expect(r.m.wantsFrame).toBe(true);
    let want = r.view;
    for (let t = 32; t <= 516; t += 16) {
      r.frame(t);
      want = panMovingView(want, 1180, 16, NOW);
      expect(r.view.startUs).toBeCloseTo(want.startUs, 3);
      expect(r.view.playheadUs).toBe(xToTime(r.view, 1180));
    }
    // 16/36 of the way into the margin, for 31 frames of 16 ms: 16/36 × 1 h × 0.0009 per ms × 496 ms = 714.24 s.
    expect(r.view.startUs - r.start.startUs).toBeCloseTo(714_240_000, -1);
    // A late frame steps no further than GESTURE_FRAME_MAX_MS.
    const before = r.view;
    r.frame(516 + 1_000);
    expect(r.view.startUs).toBeCloseTo(panMovingView(before, 1180, GESTURE_FRAME_MAX_MS, NOW).startUs, 3);
    // Back in the middle the pan stops.
    r.move(600, 1_600, { altKey: true });
    expect(r.m.wantsFrame).toBe(false);
    const held = r.view.startUs;
    r.frame(1_700);
    expect(r.view.startUs).toBe(held);
    r.up(600, 1_900, { altKey: true });
    expect(r.commits()).toEqual([xToTime(r.view, 600)]);
  });

  it('pans back toward the past near the left end', () => {
    const r = new Rig(moving());
    r.down(300, 0, { altKey: true });
    r.move(10, 16, { altKey: true });
    r.frame(32);
    r.frame(48);
    expect(r.view.startUs).toBeLessThan(r.start.startUs);
  });
});

describe('the moving model stops at the oldest footage', () => {
  // Footage from 10:50; the view runs 11:15 to 12:15 with the playhead at 12:00.
  const EARLY = us('2026-12-13T10:50:00Z');
  const recent = coverageOf(runs(['2026-12-13T10:50:00Z', '2026-12-13T14:58:00Z']), EARLY);

  it('ends an edge pan held at the left end with the playhead on the track and the view still', () => {
    const r = new Rig(moving(), { coverage: recent });
    r.down(300, 0, { altKey: true });
    r.move(10, 16, { altKey: true });
    for (let t = 32; t <= 60_000; t += 16) r.frame(t);
    expect(r.view.startUs).toBe(EARLY);
    expect(r.view.playheadUs).toBe(xToTime(r.view, 10));
    expect(playheadX(r.view)).toBeGreaterThanOrEqual(0);
    expect(playheadX(r.view)).toBeLessThanOrEqual(W);
    const held = r.view;
    r.frame(60_016);
    r.frame(60_032);
    expect(r.view.startUs).toBe(held.startUs);
    expect(r.view.playheadUs).toBe(held.playheadUs);
    r.up(10, 60_100, { altKey: true });
    expect(r.commits()).toEqual([xToTime(held, 10)]);
  });

  it('ends a long leftward wheel with the playhead on the track and the view still', () => {
    // Footage from 11:10, so the view can go back 5 min; the playhead keeps its time, 12:00, and so stays on the track.
    const from1110 = us('2026-12-13T11:10:00Z');
    const r = new Rig(moving(), { coverage: coverageOf(runs(['2026-12-13T11:10:00Z', '2026-12-13T14:58:00Z']), from1110) });
    for (let i = 0; i < 50; i++) r.wheel({ t: i * 10, deltaX: -100 });
    expect(r.view.startUs).toBe(from1110);
    expect(r.view.playheadUs).toBe(P);
    expect(playheadX(r.view)).toBeCloseTo(1000, 9);
    const held = r.view;
    r.wheel({ t: 600, deltaX: -100 });
    expect(r.view).toEqual(held);
    expect(r.reports).toEqual([]);
  });

  it('pans freely back when the oldest footage is not known', () => {
    const r = new Rig(moving(), { coverage: { ...recent, earliestUs: null } });
    for (let i = 0; i < 50; i++) r.wheel({ t: i * 10, deltaX: -100 });
    expect(r.view.startUs).toBe(r.start.startUs - 50 * 100 * PX);
  });
});

describe('snapping', () => {
  // The footage start at 12:05 is 100 px to the right of the fixed playhead's time: dragging left by d px puts the
  // playhead at 12:00 + 3d s. Snap distance: 10 px (30 s) with a mouse, 16 px (48 s) on touch.
  it.each([
    { pointer: 'mouse' as const, dx: -100, alt: false, want: '12:05:00', snapped: true },
    { pointer: 'mouse' as const, dx: -97, alt: false, want: '12:05:00', snapped: true },
    { pointer: 'mouse' as const, dx: -110, alt: false, want: '12:05:00', snapped: true },
    { pointer: 'mouse' as const, dx: -89, alt: false, want: '12:04:27', snapped: false },
    { pointer: 'mouse' as const, dx: -97, alt: true, want: '12:04:51', snapped: false },
    { pointer: 'touch' as const, dx: -89, alt: false, want: '12:05:00', snapped: true },
    { pointer: 'touch' as const, dx: -84, alt: false, want: '12:05:00', snapped: true },
    { pointer: 'touch' as const, dx: -83, alt: false, want: '12:04:09', snapped: false },
  ])('$pointer, $dx px, Alt $alt: $want', ({ pointer, dx, alt, want, snapped }) => {
    const r = new Rig(fixed(), { pointer });
    const end = r.drag(600, dx, 0, 1, { altKey: alt });
    expect(r.lastScrub()).toEqual({ kind: 'scrub', timeUs: us(`2026-12-13T${want}Z`), snapped });
    expect(r.m.knob).toBe(snapped ? 'snapped' : 'pressed');
    r.up(600 + dx, end, { altKey: alt });
    expect(r.commits()).toEqual([us(`2026-12-13T${want}Z`)]);
  });

  it('snaps in the moving model too', () => {
    const r = new Rig(moving());
    r.down(600, 0);
    // 12:05 is x 1000 on 11:15–12:15; x 995 is 15 s before it.
    r.move(995, 16);
    expect(r.view.playheadUs).toBe(us('2026-12-13T12:05:00Z'));
    expect(r.m.scrub).toEqual({ timeUs: us('2026-12-13T12:05:00Z'), snapped: true });
  });
});

describe('snapping looks around the held time', () => {
  // Footage starts at 10:00, 11:14:40 (a 5 s run), 12:15:10 and 12:20:10. The 1 h view runs 11:15 to 12:15, 3 s a
  // pixel, so a mouse snaps from 30 s away.
  const near = coverageOf(
    runs(
      ['2026-12-13T10:00:00Z', '2026-12-13T11:14:20Z'],
      ['2026-12-13T11:14:40Z', '2026-12-13T11:14:45Z'],
      ['2026-12-13T12:15:10Z', '2026-12-13T12:18:00Z'],
      ['2026-12-13T12:20:10Z', '2026-12-13T14:00:00Z'],
    ),
  );

  it('snaps after one fast move far past the end of the old view (fixed model)', () => {
    const r = new Rig(fixed(), { coverage: near });
    // 400 px left in one move: 12:00 + 1200 s = 12:20:00, 10 s before the start at 12:20:10.
    r.down(600, 0);
    r.move(200, 16);
    expect(r.lastScrub()).toEqual({ kind: 'scrub', timeUs: us('2026-12-13T12:20:10Z'), snapped: true });
  });

  it('snaps to a start just past the right end (moving model)', () => {
    const r = new Rig(moving(), { coverage: near });
    // x 1200 is 12:15:00, 10 s before the start at 12:15:10.
    r.down(900, 0);
    r.move(1200, 16);
    expect(r.lastScrub()).toEqual({ kind: 'scrub', timeUs: us('2026-12-13T12:15:10Z'), snapped: true });
  });

  it('snaps to a short run just before the start of the old view (fixed model)', () => {
    const r = new Rig(fixed(), { coverage: near });
    // 903 px right: 12:00 - 2709 s = 11:14:51, 11 s after the 5 s run that starts at 11:14:40.
    r.down(600, 0);
    r.move(1503, 16);
    expect(r.lastScrub()).toEqual({ kind: 'scrub', timeUs: us('2026-12-13T11:14:40Z'), snapped: true });
  });

  it('hands the snap only the runs that reach the tolerance on a busy day', () => {
    // 800 runs of 60 s, one every 108 s, through the 24 hours before now.
    const busy = Array.from({ length: 800 }, (_, i) => {
      const start = NOW - DAY_US + i * 108 * SEC_US;
      return { start_us: start, end_us: start + 60 * SEC_US, recorded_us: 60 * SEC_US };
    });
    const r = new Rig(fixed(P, DAY_US), { coverage: coverageOf(busy) });
    const snap = vi.mocked(snapDragTime);
    snap.mockClear();
    r.down(600, 0);
    r.move(637, 16);
    // 24 h over 1200 px is 72 s a pixel: the playhead moved 37 px into the past, and a mouse snaps from 720 s away.
    const held = P - 37 * 72 * SEC_US;
    const tol = 720 * SEC_US;
    const reaching = busy.filter((x) => x.end_us >= held - tol && x.start_us <= held + tol).length;
    const within = busy.filter((x) => Math.abs(x.start_us - held) <= tol).length;
    const handed = snap.mock.calls.at(-1)![0].footageStartsUs!;
    expect(within).toBeGreaterThan(0);
    expect(handed.length).toBeLessThanOrEqual(reaching);
    expect(handed.length).toBeGreaterThanOrEqual(within);
    expect(reaching).toBeLessThan(20);
    // The snap still found the nearest start.
    const nearest = busy.map((x) => x.start_us).reduce((a, b) => (Math.abs(b - held) < Math.abs(a - held) ? b : a));
    expect(r.view.playheadUs).toBe(nearest);
  });
});

describe('the live snap on release', () => {
  // A 1 h view 1200 px wide: max(2% of 1 h = 72 s, 16 px = 48 s, 1.5 s) = 72 s.
  it('is 72 s here', () => expect(liveSnapDistanceUs(HOUR_US, W)).toBe(72 * SEC_US));

  it.each([
    { name: 'released 60 s before now', start: NOW - 30 * SEC_US, dx: 10, live: true },
    { name: 'released 72 s before now', start: NOW - 30 * SEC_US, dx: 14, live: true },
    { name: 'released 75 s before now', start: NOW - 30 * SEC_US, dx: 15, live: false },
    { name: 'dragged into the future, held at now', start: NOW - 30 * SEC_US, dx: -200, live: true },
  ])('$name: live $live', ({ start, dx, live }) => {
    const r = new Rig(fixed(start));
    const end = r.drag(600, dx, 0, 1, { altKey: true });
    r.up(600 + dx, end, { altKey: true });
    if (live) {
      expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'live']);
      expect(r.view).toEqual(createTimelineView({ model: 'fixed', playheadUs: NOW, spanUs: HOUR_US, widthPx: W, live: true }));
    } else {
      expect(r.commits()).toEqual([start - dx * PX]);
    }
  });

  it('applies to a tap', () => {
    const r = new Rig(fixed(NOW - 30 * SEC_US));
    r.down(890, 0);
    r.up(890, 50);
    expect(r.kinds()).toEqual(['live']);
  });

  it('puts the moving model live at its own place', () => {
    // The view ends at now: x 1180 is 60 s before it.
    const r = new Rig(createTimelineView({ model: 'moving', playheadUs: NOW - 10 * MIN_US, spanUs: HOUR_US, widthPx: W, viewEndUs: NOW }));
    r.down(1_100, 0, { altKey: true });
    r.move(1_180, 16, { altKey: true });
    r.up(1_180, 300, { altKey: true });
    expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'live']);
    expect(r.view).toEqual(createTimelineView({ model: 'moving', playheadUs: NOW, spanUs: HOUR_US, widthPx: W, live: true }));
  });
});

describe('two things at now', () => {
  // A 5 min view 1200 px wide: 0.25 s a pixel, and the live snap distance is max(6 s, 4 s, 1.5 s) = 6 s.
  it('goes live on releasing a drag held against now, though the clock ran on 7 s', () => {
    expect(liveSnapDistanceUs(5 * MIN_US, W)).toBe(6 * SEC_US);
    const r = new Rig(fixed(NOW - 2 * MIN_US, 5 * MIN_US));
    r.down(600, 0, { altKey: true });
    r.move(-100, 16, { altKey: true }); // 700 px left: 175 s later than the playhead, past now
    expect(r.view.playheadUs).toBe(NOW);
    r.opts.nowUs = NOW + 7 * SEC_US;
    r.up(-100, 7_016, { altKey: true });
    expect(r.kinds().at(-1)).toBe('live');
    expect(r.view).toEqual(createTimelineView({ model: 'fixed', playheadUs: NOW + 7 * SEC_US, spanUs: 5 * MIN_US, widthPx: W, live: true }));
  });

  it('commits a drag let go 7 s before now that never reached it', () => {
    const r = new Rig(fixed(NOW - 2 * MIN_US, 5 * MIN_US));
    r.down(600, 0, { altKey: true });
    r.move(600 - 452, 16, { altKey: true }); // 113 s later: 7 s before now
    r.up(600 - 452, 300, { altKey: true });
    expect(r.commits()).toEqual([NOW - 7 * SEC_US]);
  });

  it('does nothing at all with a wheel towards the future while live', () => {
    for (const view of [
      createTimelineView({ model: 'fixed', playheadUs: NOW, spanUs: HOUR_US, widthPx: W, live: true }),
      createTimelineView({ model: 'moving', playheadUs: NOW, spanUs: HOUR_US, widthPx: W, live: true }),
    ]) {
      const r = new Rig(view, { live: true });
      const s = r.wheel({ t: 0, deltaX: 30 });
      expect(s, view.model).toEqual({ view: null, reports: [] });
      expect(r.m.busy).toBe(false);
      expect(r.m.watching).toBe(false);
      expect(r.m.timerDueAtMs).toBeNull();
      expect(r.m.knob).toBe('rest');
    }
    // Towards the past it pans as ever.
    const r = new Rig(createTimelineView({ model: 'fixed', playheadUs: NOW, spanUs: HOUR_US, widthPx: W, live: true }), { live: true });
    r.wheel({ t: 0, deltaX: -30 });
    expect(r.view.playheadUs).toBe(NOW - 90 * SEC_US);
    expect(r.m.busy).toBe(true);
  });
});

describe('fling', () => {
  /** Eight moves of 20 px, 10 ms apart, rightward from x 600 (2 px/ms); returns the release time and the samples. */
  function flick(r: Rig) {
    r.down(600, 0, { altKey: true });
    const samples = [{ x: 600, t: 0 }];
    for (let i = 1; i <= 8; i++) {
      r.move(600 + 20 * i, 10 * i, { altKey: true });
      samples.push({ x: 600 + 20 * i, t: 10 * i });
    }
    return { release: 80, samples };
  }

  it('glides with the model friction and commits once where it stops', () => {
    const r = new Rig(fixed());
    const { release, samples } = flick(r);
    const from = P - 160 * PX; // 11:52
    r.up(760, release, { altKey: true });
    expect(r.commits()).toEqual([]);
    const v = releaseVelocityPxPerMs(samples, release);
    expect(v).toBeCloseTo(2, 9);
    const want = flingFromPointerVelocity(from, v, HOUR_US, W, { earliestUs: EARLIEST, nowUs: NOW });
    expect(r.m.glide?.fling).toEqual(want);
    expect(r.m.wantsFrame).toBe(true);
    // Dragging right glides into the past.
    r.frame(release + 100);
    expect(r.view.playheadUs).toBe(flingPositionAt(from, want.velocityUsPerMs, 100));
    expect(r.view.playheadUs).toBeLessThan(from);
    expect(r.m.knob).toBe('pressed');
    r.frame(release + want.durationMs - 1);
    expect(r.commits()).toEqual([]);
    r.frame(release + want.durationMs);
    expect(r.commits()).toEqual([want.restTimeUs]);
    expect(r.kinds().filter((k) => k !== 'scrub')).toEqual(['scrub-end', 'commit']);
    expect(r.m.busy).toBe(false);
    expect(r.m.wantsFrame).toBe(false);
  });

  it('is never snapped while gliding, even across a footage start without Alt', () => {
    const r = new Rig(fixed());
    // Leftward from 12:00 without Alt: the release is at 12:08 and the glide runs on into later times, past the
    // footage start at 12:11.
    r.down(600, 0);
    for (let i = 1; i <= 8; i++) r.move(600 - 20 * i, 10 * i);
    const released = r.reports.length;
    r.up(440, 80);
    expect(r.view.playheadUs).toBe(us('2026-12-13T12:08:00Z'));
    // A frame every millisecond, so the glide is seen passing within the 30 s snap distance of 12:11.
    for (let t = 81; r.m.busy && t < 5_000; t++) r.frame(t);
    const gliding = r.reports.slice(released).flatMap((x) => (x.kind === 'scrub' ? [x] : []));
    const start = us('2026-12-13T12:11:00Z');
    expect(gliding.some((x) => Math.abs(x.timeUs - start) <= 30 * SEC_US)).toBe(true);
    expect(gliding.every((x) => !x.snapped)).toBe(true);
    expect(r.commits()).toHaveLength(1);
    expect(r.commits()[0]).toBeGreaterThan(start + 30 * SEC_US);
  });

  it('stops where a press lands during the glide, and a tap there commits that time', () => {
    const r = new Rig(fixed());
    const { release } = flick(r);
    r.up(760, release, { altKey: true });
    r.frame(release + 100);
    const stoppedAt = r.view.playheadUs;
    r.down(200, release + 120);
    expect(r.m.wantsFrame).toBe(false);
    r.frame(release + 200);
    expect(r.view.playheadUs).toBe(stoppedAt);
    r.up(201, release + 250);
    expect(r.commits()).toEqual([stoppedAt]);
  });

  it('lets a press during the glide drag on from where it stopped', () => {
    const r = new Rig(fixed());
    const { release } = flick(r);
    r.up(760, release, { altKey: true });
    r.frame(release + 100);
    const stoppedAt = r.view.playheadUs;
    r.down(200, release + 120, { altKey: true });
    r.move(150, release + 140, { altKey: true });
    r.up(150, release + 400, { altKey: true });
    expect(r.commits()).toEqual([stoppedAt + 50 * PX]);
  });

  it('commits at once under reduced motion', () => {
    const r = new Rig(fixed(), { reducedMotion: true });
    const { release } = flick(r);
    r.up(760, release, { altKey: true });
    expect(r.commits()).toEqual([P - 160 * PX]);
    expect(r.m.wantsFrame).toBe(false);
  });

  it('does not glide after the pointer stopped, nor in the moving model', () => {
    const r = new Rig(fixed());
    flick(r);
    r.up(760, 80 + 81, { altKey: true });
    expect(r.commits()).toEqual([P - 160 * PX]);

    const m = new Rig(moving());
    flick(m);
    m.up(760, 80, { altKey: true });
    expect(m.commits()).toEqual([xToTime(m.start, 760)]);
  });

  it('stops at now when it glides into the future, and goes live', () => {
    const r = new Rig(fixed(NOW - 5 * MIN_US));
    r.down(600, 0, { altKey: true });
    for (let i = 1; i <= 8; i++) r.move(600 - 20 * i, 10 * i, { altKey: true });
    r.up(440, 80, { altKey: true });
    let t = 80;
    while (r.m.busy && t < 5_000) r.frame((t += 16));
    expect(r.kinds().at(-1)).toBe('live');
    expect(r.commits()).toEqual([]);
  });
});

describe('pinch', () => {
  /** Two fingers at 500 and 700, the second moved to `to`; then both let go. */
  function pinch(r: Rig, to: number, first = 500, second = 700) {
    r.down(first, 0, { id: 11 });
    r.down(second, 5, { id: 12 });
    r.move(to, 20, { id: 12 });
  }

  it.each([
    { name: 'apart, twice the distance', span: HOUR_US, to: 900, want: 30 * MIN_US },
    { name: 'together, half the distance', span: HOUR_US, to: 600, want: 2 * HOUR_US },
    { name: 'far apart, held at 5 min', span: HOUR_US, to: 4_000, want: SPAN_MIN_US },
    { name: 'right together, held at 24 h', span: 12 * HOUR_US, to: 505, want: SPAN_MAX_US },
  ])('zooms around the playhead in the fixed model: $name', ({ span, to, want }) => {
    const r = new Rig(fixed(P, span), { pointer: 'touch' });
    pinch(r, to);
    expect(r.view.spanUs).toBe(want);
    expect(r.view.spanUs).toBe(zoomSpanByPinch(span, 200, Math.abs(to - 500)));
    expect(r.view.playheadUs).toBe(P);
    expect(playheadX(r.view)).toBeCloseTo(900, 9);
    r.up(to, 40, { id: 12 });
    r.up(500, 50, { id: 11 });
    expect(r.reports).toEqual([]);
    expect(r.m.busy).toBe(false);
  });

  it.each([
    { name: '2 px apart across and 60 px down', dx: 2 },
    { name: 'one straight above the other', dx: 0 },
  ])('measures the distance in two dimensions, with fingers $name', ({ dx }) => {
    const r = new Rig(fixed(), { pointer: 'touch' });
    const a = { x: 500, y: 10 };
    r.down(a.x, 0, { id: 11, y: a.y });
    r.down(a.x + dx, 5, { id: 12, y: 70 });
    const d0 = Math.hypot(dx, 60);
    // The first move with the distance unchanged leaves the span exactly as it was.
    r.move(a.x + dx, 10, { id: 12, y: 70 });
    expect(r.view.spanUs).toBe(HOUR_US);
    // Apart zooms in and together zooms out, each by the ratio of the distances.
    r.move(a.x + dx, 20, { id: 12, y: 130 });
    expect(r.view.spanUs).toBe(Math.round(HOUR_US * (d0 / Math.hypot(dx, 120))));
    expect(r.view.spanUs).toBeLessThan(HOUR_US);
    r.move(a.x + dx, 30, { id: 12, y: 40 });
    expect(r.view.spanUs).toBe(Math.round(HOUR_US * (d0 / Math.hypot(dx, 30))));
    expect(r.view.spanUs).toBeGreaterThan(HOUR_US);
    expect(r.view.playheadUs).toBe(P);
  });

  it('zooms the moving model around the horizontal midpoint when the fingers are one above the other', () => {
    const r = new Rig(moving(), { pointer: 'touch' });
    const mid = xToTime(r.view, 501);
    r.down(500, 0, { id: 11, y: 10 });
    r.down(502, 5, { id: 12, y: 70 });
    r.move(502, 20, { id: 12, y: 130 });
    expect(r.view.spanUs).toBeLessThan(HOUR_US);
    expect(Math.abs(xToTime(r.view, 501) - mid)).toBeLessThanOrEqual(1);
  });

  it('does not jump when both distances are below the floor', () => {
    expect(zoomSpanByPinch(HOUR_US, 2, 2)).toBe(HOUR_US);
    expect(zoomSpanByPinch(HOUR_US, 0, 0)).toBe(HOUR_US);
    expect(zoomSpanByPinch(HOUR_US, 2, 15)).toBe(HOUR_US);
  });

  it('keeps the time between the fingers in the moving model', () => {
    const r = new Rig(moving(), { pointer: 'touch' });
    const mid = xToTime(r.view, 600);
    r.down(500, 0, { id: 11 });
    r.down(700, 5, { id: 12 });
    r.move(400, 20, { id: 11 });
    r.move(800, 20, { id: 12 });
    expect(r.view.spanUs).toBe(30 * MIN_US);
    expect(Math.abs(xToTime(r.view, 600) - mid)).toBeLessThanOrEqual(1);
    expect(r.view.playheadUs).toBe(P);
  });

  it('abandons a drag when a second finger lands, then pinches', () => {
    const r = new Rig(fixed(), { pointer: 'touch' });
    r.down(500, 0, { id: 11 });
    r.move(560, 16, { id: 11 });
    expect(r.kinds()).toEqual(['scrub']);
    r.down(800, 20, { id: 12 });
    expect(r.view.playheadUs).toBe(P);
    expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'cancel']);
    r.move(1_100, 40, { id: 12 }); // 240 px apart become 540
    expect(r.view.spanUs).toBe(zoomSpanByPinch(HOUR_US, 240, 540));
    expect(r.view.playheadUs).toBe(P);
    // One finger up: the other does nothing more until it too is up.
    r.up(1_100, 60, { id: 12 });
    r.move(300, 80, { id: 11 });
    r.up(300, 100, { id: 11 });
    expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'cancel']);
  });

  it('does not pinch a mouse with a finger', () => {
    const r = new Rig(fixed());
    r.down(500, 0, { id: 1, kind: 'mouse' });
    r.down(700, 5, { id: 12, kind: 'touch' });
    r.move(900, 20, { id: 12, kind: 'touch' });
    expect(r.view.spanUs).toBe(HOUR_US);
  });

  it('zooms with a trackpad scale gesture the same way', () => {
    const r = new Rig(fixed());
    const ctx = () => r.ctx();
    const step = (s: GestureStep) => {
      if (s.view) r.view = s.view;
      r.reports.push(...s.reports);
    };
    step(r.m.scaleStart(300, ctx()));
    step(r.m.scale(2, ctx()));
    expect(r.view.spanUs).toBe(30 * MIN_US);
    expect(r.view.playheadUs).toBe(P);
    step(r.m.scaleEnd());
    expect(r.m.busy).toBe(false);
    expect(r.reports).toEqual([]);
  });
});

describe('after a pinch with one finger still down', () => {
  /** Two fingers pinch the 1 h view to 30 min, then the second lifts and the first stays down. */
  function pinchLiftOne(r: Rig) {
    r.down(500, 0, { id: 11, kind: 'touch' });
    r.down(700, 5, { id: 12, kind: 'touch' });
    r.move(900, 20, { id: 12, kind: 'touch' });
    r.up(900, 40, { id: 12, kind: 'touch' });
    expect(r.view.spanUs).toBe(30 * MIN_US);
  }

  it('keeps the window watched until the last finger is up, without owning the view', () => {
    const r = new Rig(fixed());
    pinchLiftOne(r);
    expect(r.m.watching).toBe(true);
    expect(r.m.busy).toBe(false);
    r.move(300, 60, { id: 11, kind: 'touch' });
    expect(r.view.spanUs).toBe(30 * MIN_US);
    r.up(300, 80, { id: 11, kind: 'touch' });
    expect(r.m.watching).toBe(false);
    expect(r.reports).toEqual([]);
  });

  it('goes back to idle when everything is taken away, and a mouse press then drags and commits', () => {
    const r = new Rig(fixed());
    pinchLiftOne(r);
    r.cancel(null);
    expect(r.m.watching).toBe(false);
    r.drag(600, 40, 100);
    r.up(640, 400);
    // 30 min over 1200 px: 1.5 s a pixel, and rightward is earlier.
    expect(r.commits()).toEqual([P - 40 * 1.5 * SEC_US]);
  });

  it('never hears the last finger lift, and a mouse press still drags and commits, and a wheel still zooms', () => {
    const r = new Rig(fixed());
    pinchLiftOne(r);
    r.drag(600, 40, 100);
    expect(r.m.busy).toBe(true);
    r.up(640, 400);
    expect(r.commits()).toEqual([P - 40 * 1.5 * SEC_US]);
    const before = r.view.spanUs;
    r.wheel({ t: 500, deltaY: 100 });
    expect(r.view.spanUs).toBe(zoomSpanByWheel(before, 100));
    // The finger that was never heard from again does nothing if it turns up.
    r.up(300, 600, { id: 11, kind: 'touch' });
    expect(r.commits()).toHaveLength(1);
  });

  it('lets a fresh finger, a wheel or a scale gesture start over as if nothing were down', () => {
    const touch = new Rig(fixed());
    pinchLiftOne(touch);
    touch.drag(600, 40, 100, 1, { id: 13, kind: 'touch' });
    touch.up(640, 400, { id: 13, kind: 'touch' });
    expect(touch.commits()).toEqual([P - 40 * 1.5 * SEC_US]);

    const wheel = new Rig(fixed());
    pinchLiftOne(wheel);
    wheel.wheel({ t: 100, deltaX: 30 });
    expect(wheel.m.timerDueAtMs).toBe(450);
    wheel.timer(450);
    expect(wheel.commits()).toEqual([P + 30 * 1.5 * SEC_US]);

    const scale = new Rig(fixed());
    pinchLiftOne(scale);
    scale.m.scaleStart(300, scale.ctx());
    const s = scale.m.scale(2, scale.ctx());
    expect(s.view?.spanUs).toBe(15 * MIN_US);
  });
});

describe('wheel and trackpad', () => {
  it.each([
    { name: 'a wheel down zooms out', deltaY: 100, ctrlKey: false },
    { name: 'a wheel up zooms in', deltaY: -100, ctrlKey: false },
    { name: 'a trackpad pinch (Ctrl) zooms with the pinch sensitivity', deltaY: -30, ctrlKey: true },
  ])('$name around the playhead in the fixed model', ({ deltaY, ctrlKey }) => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaY, ctrlKey });
    expect(r.view.spanUs).toBe(zoomSpanByWheel(HOUR_US, deltaY, ctrlKey));
    expect(r.view.playheadUs).toBe(P);
    expect(r.reports).toEqual([]);
    expect(r.m.busy).toBe(false);
    expect(r.m.timerDueAtMs).toBeNull();
  });

  it('zooms around the pointer in the moving model', () => {
    const r = new Rig(moving());
    const under = xToTime(r.view, 300);
    r.wheel({ t: 0, x: 300, deltaY: -200 });
    expect(r.view.spanUs).toBe(zoomSpanByWheel(HOUR_US, -200));
    expect(Math.abs(xToTime(r.view, 300) - under)).toBeLessThanOrEqual(1);
  });

  it('pans the fixed model and commits once, 350 ms after the last horizontal movement', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaX: 30 });
    expect(r.view.playheadUs).toBe(P + 90 * SEC_US);
    expect(r.m.timerDueAtMs).toBe(350);
    r.wheel({ t: 200, deltaX: 30 });
    // A vertical movement in between zooms and does not put the commit off.
    r.wheel({ t: 300, deltaY: -10 });
    expect(r.view.playheadUs).toBe(P + 180 * SEC_US);
    expect(r.m.timerDueAtMs).toBe(550);
    expect(r.m.knob).toBe('pressed');
    r.timer(549);
    expect(r.commits()).toEqual([]);
    r.timer(550);
    expect(r.commits()).toEqual([P + 180 * SEC_US]);
    expect(r.kinds()).toEqual(['scrub', 'scrub', 'scrub-end', 'commit']);
    expect(r.m.timerDueAtMs).toBeNull();
    r.timer(1_000);
    expect(r.commits()).toHaveLength(1);
  });

  it('pans with Shift and a vertical wheel, and with a line-counting wheel', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaY: -20, shiftKey: true });
    expect(r.view.playheadUs).toBe(P - 60 * SEC_US);
    r.wheel({ t: 10, deltaX: 2, deltaMode: 1 });
    expect(r.view.playheadUs).toBe(P - 60 * SEC_US + 32 * PX);
  });

  it('slides the moving view and leaves the playhead time, committing nothing', () => {
    const r = new Rig(moving());
    r.wheel({ t: 0, deltaX: 40 });
    expect(r.view.startUs).toBe(r.start.startUs + 40 * PX);
    expect(r.view.playheadUs).toBe(P);
    expect(r.m.timerDueAtMs).toBeNull();
    expect(r.reports).toEqual([]);
  });

  it('is ignored while a pointer is down', () => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.wheel({ t: 5, deltaY: 100 });
    r.wheel({ t: 6, deltaX: 100 });
    expect(r.view).toBe(r.start);
  });

  it('stops a glide and commits where it stopped 350 ms later', () => {
    const r = new Rig(fixed());
    r.down(600, 0, { altKey: true });
    for (let i = 1; i <= 8; i++) r.move(600 + 20 * i, 10 * i, { altKey: true });
    r.up(760, 80, { altKey: true });
    r.frame(180);
    const at = r.view.playheadUs;
    r.wheel({ t: 190, deltaY: -5 });
    expect(r.m.wantsFrame).toBe(false);
    expect(r.view.playheadUs).toBe(at);
    r.timer(540);
    expect(r.commits()).toEqual([at]);
  });

  it('ends a wheel pan where it is when the track is pressed', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaX: 30 });
    r.down(600, 100, { altKey: true });
    expect(r.commits()).toEqual([P + 90 * SEC_US]);
    r.move(640, 116, { altKey: true });
    r.up(640, 400, { altKey: true });
    expect(r.commits()).toEqual([P + 90 * SEC_US, P + 90 * SEC_US - 40 * PX]);
    r.timer(1_000);
    expect(r.commits()).toHaveLength(2);
  });
});

describe('a gesture taken away', () => {
  type Way = { name: string; id: number | null };
  const ways: Way[] = [
    { name: 'a cancelled pointer', id: 1 },
    { name: 'lost capture', id: 1 },
    { name: 'the window losing focus', id: null },
    { name: 'the tab being hidden', id: null },
  ];

  it.each(ways)('by $name during a drag puts the view back and commits nothing', ({ id }) => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(500, 16);
    r.move(450, 32);
    r.cancel(id);
    expect(r.view).toBe(r.start);
    expect(r.kinds()).toEqual(['scrub', 'scrub', 'scrub-end', 'cancel']);
    expect(r.m.busy).toBe(false);
    expect(r.m.knob).toBe('rest');
    // The pointer's later events do nothing.
    r.move(300, 48);
    r.up(300, 300);
    expect(r.commits()).toEqual([]);
  });

  it.each(ways)('by $name during a moving-model edge pan stops the pan', ({ id }) => {
    const r = new Rig(moving());
    r.down(800, 0, { altKey: true });
    r.move(1_190, 16, { altKey: true });
    r.frame(32);
    r.cancel(id);
    expect(r.view).toBe(r.start);
    expect(r.m.wantsFrame).toBe(false);
    r.frame(48);
    expect(r.view).toBe(r.start);
  });

  it('during a glide puts back the view from before the press that flung it', () => {
    const r = new Rig(fixed());
    r.down(600, 0, { altKey: true });
    for (let i = 1; i <= 8; i++) r.move(600 + 20 * i, 10 * i, { altKey: true });
    r.up(760, 80, { altKey: true });
    r.frame(150);
    // A cancelled pointer that is not down does not stop it; focus going does.
    r.cancel(1);
    expect(r.m.wantsFrame).toBe(true);
    r.cancel(null);
    expect(r.view).toBe(r.start);
    expect(r.m.wantsFrame).toBe(false);
    r.frame(5_000);
    expect(r.commits()).toEqual([]);
    expect(r.kinds().slice(-2)).toEqual(['scrub-end', 'cancel']);
  });

  it('during a wheel pan puts the view back and the timer commits nothing', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaX: 30 });
    r.cancel(null);
    expect(r.view).toBe(r.start);
    expect(r.m.timerDueAtMs).toBeNull();
    r.timer(400);
    expect(r.commits()).toEqual([]);
  });

  it('during a pinch puts the span back', () => {
    const r = new Rig(fixed(), { pointer: 'touch' });
    r.down(500, 0, { id: 11 });
    r.down(700, 5, { id: 12 });
    r.move(900, 20, { id: 12 });
    expect(r.view.spanUs).toBe(30 * MIN_US);
    r.cancel(12);
    expect(r.view).toBe(r.start);
    r.move(950, 30, { id: 11 });
    expect(r.view).toBe(r.start);
  });

  it('before the slop leaves everything as it was and says only that', () => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(602, 16);
    r.cancel(null);
    expect(r.view).toBe(r.start);
    expect(r.kinds()).toEqual(['cancel']);
  });

  it('says so when a drag gives way to a second finger, and not when a pinch ends', () => {
    const r = new Rig(fixed(), { pointer: 'touch' });
    r.down(500, 0, { id: 11 });
    r.move(460, 10, { id: 11 });
    r.down(700, 20, { id: 12 });
    expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'cancel']);
    r.move(900, 30, { id: 12 });
    r.up(900, 40, { id: 12 });
    r.cancel(11);
    expect(r.kinds()).toEqual(['scrub', 'scrub-end', 'cancel']);
  });

  it('ignores a pointer that is not part of the gesture', () => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(500, 16);
    r.cancel(7);
    r.up(500, 300);
    expect(r.commits()).toEqual([P + 100 * PX]);
  });

  it('dispose forgets a gesture without a report', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaX: 30 });
    r.m.dispose();
    expect(r.m.busy).toBe(false);
    expect(r.m.timerDueAtMs).toBeNull();
    r.timer(400);
    expect(r.commits()).toEqual([]);
  });
});

describe('the parent takes the view back', () => {
  /** The parent puts its own view in place, as switching cameras or a key would, and the machine is told. */
  function replace(r: Rig, view: TimelineView) {
    r.view = view;
    const s = r.m.abandon(r.ctx());
    r.reports.push(...s.reports);
    return s;
  }
  const theirs = fixed(us('2026-12-13T09:00:00Z'), 2 * HOUR_US);

  it.each([
    {
      name: 'a drag',
      start: (r: Rig) => {
        r.down(600, 0);
        r.move(500, 16);
      },
      after: (r: Rig) => {
        r.move(400, 300);
        r.up(400, 400);
      },
    },
    {
      name: 'a glide',
      start: (r: Rig) => {
        r.down(600, 0, { altKey: true });
        for (let i = 1; i <= 8; i++) r.move(600 + 20 * i, 10 * i, { altKey: true });
        r.up(760, 80, { altKey: true });
        r.frame(120);
      },
      after: (r: Rig) => {
        for (let t = 136; t < 3_000; t += 16) r.frame(t);
      },
    },
    {
      name: 'a wheel pan',
      start: (r: Rig) => r.wheel({ t: 0, deltaX: 30 }),
      after: (r: Rig) => r.timer(1_000),
    },
  ])('during $name ends it with nothing committed, and nothing after writes over the parent', ({ start, after }) => {
    const r = new Rig(fixed());
    start(r);
    expect(r.m.busy).toBe(true);
    const s = replace(r, theirs);
    expect(s.view).toBeNull();
    expect(r.kinds().at(-1)).toBe('scrub-end');
    expect(r.m.busy).toBe(false);
    expect(r.m.wantsFrame).toBe(false);
    expect(r.m.timerDueAtMs).toBeNull();
    after(r);
    expect(r.view).toBe(theirs);
    expect(r.commits()).toEqual([]);
    expect(r.kinds().filter((k) => k === 'live')).toEqual([]);
  });

  it('does nothing when no gesture is under way', () => {
    const r = new Rig(fixed());
    const s = replace(r, theirs);
    expect(s).toEqual({ view: null, reports: [] });
  });

  it('carries a drag on at the new width after a resize, and never gives out the old one', () => {
    const r = new Rig(fixed());
    r.down(600, 0);
    r.move(500, 16);
    // The track narrows to 800 px: the parent's view has the new width and the same times.
    r.view = { ...r.view, widthPx: 800 };
    r.move(480, 32);
    expect(r.view.widthPx).toBe(800);
    r.up(480, 300);
    expect(r.view.widthPx).toBe(800);
    expect(r.commits()).toHaveLength(1);
  });

  it('puts a taken-away gesture back at the new width', () => {
    const r = new Rig(fixed());
    r.wheel({ t: 0, deltaX: 30 });
    r.view = { ...r.view, widthPx: 800 };
    r.cancel(null);
    expect(r.view).toEqual({ ...r.start, widthPx: 800 });
  });
});

describe('small things', () => {
  it('ignores a trackpad scale that is not a finite number above zero', () => {
    const r = new Rig(fixed());
    r.m.scaleStart(300, r.ctx());
    for (const scale of [NaN, 0, -1, Infinity, -Infinity]) expect(r.m.scale(scale, r.ctx()).view, String(scale)).toBeNull();
    expect(r.m.scale(2, r.ctx()).view?.spanUs).toBe(30 * MIN_US);
  });

  it('asks for no more frames once an edge pan reaches now, until the pointer moves or now does', () => {
    // The view ends at now; held 10 px from the right end it pans until it ends 4% of 1 h (144 s) past now.
    const r = new Rig(createTimelineView({ model: 'moving', playheadUs: NOW - 10 * MIN_US, spanUs: HOUR_US, widthPx: W, viewEndUs: NOW }));
    r.down(1_000, 0, { altKey: true });
    r.move(1_190, 16, { altKey: true });
    let t = 16;
    while (r.m.wantsFrame && t < 10_000) r.frame((t += 16));
    expect(r.m.wantsFrame).toBe(false);
    expect(r.view.endUs).toBe(NOW + 144 * SEC_US);
    expect(r.m.busy).toBe(true);
    // The pointer moves: it looks again, finds the limit where it was, and parks.
    r.move(1_185, (t += 16), { altKey: true });
    expect(r.m.wantsFrame).toBe(true);
    r.frame((t += 16));
    expect(r.m.wantsFrame).toBe(false);
    // The same now changes nothing; a later one moves the limit and the pan goes on to it.
    expect(r.m.surroundings((t += 16), r.ctx()).view).toBeNull();
    expect(r.m.wantsFrame).toBe(false);
    r.opts.nowUs = NOW + 10 * SEC_US;
    r.m.surroundings(t, r.ctx());
    expect(r.m.wantsFrame).toBe(true);
    while (r.m.wantsFrame && t < 20_000) r.frame((t += 16));
    expect(r.view.endUs).toBe(NOW + 10 * SEC_US + 144 * SEC_US);
    r.up(1_185, t + 50, { altKey: true });
    expect(r.kinds().at(-1)).toBe('live');
  });

  it('does not take a frame stamped before the move that started the pan for the limit', () => {
    const r = new Rig(moving());
    r.down(800, 0, { altKey: true });
    r.move(1_180, 100, { altKey: true });
    r.frame(90);
    expect(r.m.wantsFrame).toBe(true);
    r.frame(106);
    expect(r.view.startUs).toBeGreaterThan(r.start.startUs);
  });

  it('asks for no more frames once an edge pan reaches the oldest footage', () => {
    const early = us('2026-12-13T11:00:00Z');
    const r = new Rig(moving(), { coverage: coverageOf(runs(['2026-12-13T11:00:00Z', '2026-12-13T14:58:00Z']), early) });
    r.down(300, 0, { altKey: true });
    r.move(10, 16, { altKey: true });
    let t = 16;
    while (r.m.wantsFrame && t < 10_000) r.frame((t += 16));
    expect(r.m.wantsFrame).toBe(false);
    expect(r.view.startUs).toBe(early);
  });
});

describe('picking event marks, cluster pills and motion ticks', () => {
  const ev = (id: string, iso: string, durationSec: number, classes: TimelineEvent['classes']): TimelineEvent => ({
    id,
    startUs: us(iso),
    endUs: us(iso) + durationSec * SEC_US,
    classes,
  });

  // 1 h view 11:15..12:15 on 1200 px (3 s/px)
  const events: TimelineEvent[] = [
    ev('person-1', '2026-12-13T11:25:00Z', 30, ['person']),
    ev('c1', '2026-12-13T11:40:00Z', 10, ['person']),
    ev('c2', '2026-12-13T11:40:20Z', 10, ['vehicle']),
    ev('c3', '2026-12-13T11:40:40Z', 10, ['animal']),
    ev('motion-1', '2026-12-13T12:07:00Z', 15, ['motion']),
  ];

  it.each(['mouse', 'touch'] as const)(
    'reports pick on a mark tap, cluster with target view on a pill tap, and pick on a motion tick tap (%s)',
    (pointer) => {
      const baseView = fixed();
      const layout = buildTrackItems(events, baseView, pointer, NOW);
      const mark = layout.items.find((it) => it.type === 'event')!;
      const pill = layout.items.find((it) => it.type === 'cluster')!;
      const tick = layout.motionTicks[0];
      expect(mark.type).toBe('event');
      expect(pill.type).toBe('cluster');

      // Tap inside mark's padded hit zone
      const r1 = new Rig(baseView, { pointer, events });
      const markTapX = mark.hitX1 + 2;
      r1.down(markTapX, 0);
      r1.up(markTapX, 20);
      expect(r1.reports).toEqual([{ kind: 'pick', event: events[0] }]);
      expect(r1.view).toBe(baseView);

      // Tap on cluster pill reports cluster + separated target view, no commit
      const r2 = new Rig(baseView, { pointer, events });
      const pillX = (pill.x1 + pill.x2) / 2;
      r2.down(pillX, 0);
      r2.up(pillX, 20);
      expect(r2.reports).toHaveLength(1);
      expect(r2.reports[0].kind).toBe('cluster');
      if (r2.reports[0].kind === 'cluster') {
        expect(r2.reports[0].cluster.count).toBe(3);
        const after = buildTrackItems(events, r2.reports[0].view, pointer, NOW);
        expect(after.items.filter((it) => it.type === 'cluster')).toHaveLength(0);
      }
      expect(r2.view).toBe(baseView);

      // Tap on standalone motion tick reports pick with the motion event
      const r3 = new Rig(baseView, { pointer, events });
      const tickX = (tick.x1 + tick.x2) / 2;
      r3.down(tickX, 0);
      r3.up(tickX, 20);
      expect(r3.reports).toEqual([{ kind: 'pick', event: events[4] }]);
      expect(r3.view).toBe(baseView);
    },
  );

  it('a drag starting on a mark stays a drag and commits time without picking', () => {
    const baseView = fixed();
    const markX = timeToX(baseView, us('2026-12-13T11:25:15Z'));
    const r = new Rig(baseView, { pointer: 'mouse', events });
    r.down(markX, 0);
    r.move(markX + 30, 16, { altKey: true });
    r.up(markX + 30, 300, { altKey: true });
    expect(r.reports.some((rep) => rep.kind === 'pick' || rep.kind === 'cluster')).toBe(false);
    expect(r.kinds().at(-1)).toBe('commit');
  });

  it('snaps a drag to a non-motion event start and attaches the event to both scrub and commit reports', () => {
    // Playhead at 12:00 (x 900); put an event at 11:58:00 (2 min earlier -> drag right by 40 px;
    // drag by 37 px is 3 px = 9 s away < 10 px mouse snap)
    const nearEv = ev('near', '2026-12-13T11:58:00Z', 60, ['animal']);
    const r = new Rig(fixed(), { pointer: 'mouse', events: [nearEv] });
    r.down(600, 0);
    r.move(637, 16);
    expect(r.lastScrub()).toEqual({
      kind: 'scrub',
      timeUs: us('2026-12-13T11:58:00Z'),
      snapped: true,
      event: nearEv,
    });
    expect(r.m.knob).toBe('snapped');
    r.up(637, 300);
    // Release seeks (commit, never pick) and carries the snapped event so a screen can show its bracket
    expect(r.reports.at(-1)).toEqual({
      kind: 'commit',
      timeUs: us('2026-12-13T11:58:00Z'),
      event: nearEv,
    });
    expect(r.reports.some((rep) => rep.kind === 'pick')).toBe(false);

    // Unsnapped release (Alt held) omits event from the commit report
    const rAlt = new Rig(fixed(), { pointer: 'mouse', events: [nearEv] });
    rAlt.down(600, 0, { altKey: true });
    rAlt.move(637, 16, { altKey: true });
    rAlt.up(637, 300, { altKey: true });
    const altCommit = rAlt.reports.at(-1);
    expect(altCommit?.kind).toBe('commit');
    if (altCommit?.kind === 'commit') expect(altCommit.event).toBeUndefined();
  });

  it('reuses a supplied layout on tap without calling buildTrackItems again', () => {
    const baseView = fixed();
    const layout = buildTrackItems(events, baseView, 'mouse', NOW);
    const mark = layout.items.find((it) => it.type === 'event')!;
    const before = trackItemsBuilds();
    const r = new Rig(baseView, { pointer: 'mouse', events, layout });
    r.down((mark.x1 + mark.x2) / 2, 0);
    r.up((mark.x1 + mark.x2) / 2, 20);
    expect(trackItemsBuilds() - before).toBe(0);
    expect(r.reports).toEqual([{ kind: 'pick', event: events[0] }]);
  });

  it.each(['mouse', 'touch'] as const)(
    'seeks on a tap beside a faint motion tick and picks it only when plainMotion is listed (%s)',
    (pointer) => {
      const baseView = fixed();
      const faintLayout = buildTrackItems(events, baseView, pointer, NOW, 'faint');
      const tick = faintLayout.motionTicks[0];
      // 9 px to the left of the tick: outside faint hit zone (<= 5 px each side), inside listed zone (14/22 px)
      const nearX = tick.x1 - 9;

      const rFaint = new Rig(baseView, { pointer, events, plainMotion: 'faint' });
      rFaint.down(nearX, 0);
      rFaint.up(nearX, 20);
      expect(rFaint.reports).toHaveLength(1);
      expect(rFaint.reports[0].kind).toBe('commit');

      const rListed = new Rig(baseView, { pointer, events, plainMotion: 'listed' });
      rListed.down(nearX, 0);
      rListed.up(nearX, 20);
      expect(rListed.reports).toEqual([{ kind: 'pick', event: events[4] }]);
    },
  );
});
