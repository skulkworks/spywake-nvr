import { describe, expect, it } from 'vitest';
import { previewCardAt } from '../src/ui/timeline/card';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { TrackGestures, type GestureContext, type GesturePointer, type GestureReport, type GestureStep } from '../src/ui/timeline/track-gestures';
import { MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView, type TimelineView } from '../src/ui/timeline/view';

// A drag held at now: while the pointer stays still where
// letting go goes live, the playhead stays at now and the card says live as the clock runs, in both playhead models.
// UTC, footage up to now (13 December 15:00), a 5 minute view 1200 px wide (a quarter of a second a pixel).
const us = (iso: string) => Date.parse(iso) * 1_000;
const NOW = us('2026-12-13T15:00:00Z');
const W = 1200;
const SPAN = 5 * MIN_US;
const coverage = prepareCoverageHistory({
  items: [{ stream: 'main', earliest_us: us('2026-12-01T00:00:00Z'), runs: [{ start_us: us('2026-12-12T00:00:00Z'), end_us: NOW, recorded_us: NOW - us('2026-12-12T00:00:00Z') }] }],
  nowUs: NOW,
  loadedDays: new Set(['2026-12-12', '2026-12-13']),
  timeZone: 'UTC',
});

class Rig {
  readonly m = new TrackGestures();
  reports: GestureReport[] = [];
  nowUs = NOW;
  t = 0;
  constructor(public view: TimelineView) {}
  ctx(): GestureContext {
    return { view: this.view, nowUs: this.nowUs, coverage, reducedMotion: true, live: false };
  }
  apply(s: GestureStep): void {
    if (s.view) this.view = s.view;
    this.reports.push(...s.reports);
  }
  ptr(x: number, o: Partial<GesturePointer> = {}): GesturePointer {
    return { id: 1, kind: 'mouse', button: 0, buttons: 1, x, y: 40, t: this.t, altKey: false, ...o };
  }
  /** What GestureTrack does between pointer events: frames while the machine asks, and the clock's new now. */
  holdFor(ms: number, tickMs = 1_000): void {
    const end = this.t + ms;
    let nextTick = this.t + tickMs;
    while (this.t < end) {
      this.t += 16;
      if (this.t >= nextTick) {
        nextTick += tickMs;
        this.nowUs += tickMs * 1_000;
        this.apply(this.m.surroundings(this.t, this.ctx()));
      }
      if (this.m.wantsFrame) this.apply(this.m.frame(this.t, this.ctx()));
    }
  }
  lastScrub(): { timeUs: number; snapped: boolean } {
    const r = [...this.reports].reverse().find((x) => x.kind === 'scrub');
    if (!r || r.kind !== 'scrub') throw new Error('no scrub');
    return r;
  }
  card() {
    return previewCardAt({ history: coverage, timeUs: this.lastScrub().timeUs, nowUs: this.nowUs, view: this.view, interaction: 'drag' });
  }
}

describe('a drag held at now', () => {
  const cases: Array<[string, () => TimelineView, number, number]> = [
    // Fixed: the playhead a minute before now; dragging left 800 px asks for 200 s later, past now.
    ['fixed', () => createTimelineView({ model: 'fixed', playheadUs: NOW - MIN_US, spanUs: SPAN, widthPx: W }), 900, 100],
    // Moving, held right of now but away from the edge: the view ends 30 s after now (now at x 1080).
    ['moving, away from the edge', () => createTimelineView({ model: 'moving', playheadUs: NOW - MIN_US, spanUs: SPAN, widthPx: W, viewEndUs: NOW + 30 * SEC_US }), 840, 1_120],
    // Moving, held at the right edge, where the edge pan runs up to now's margin and parks.
    ['moving, at the edge', () => createTimelineView({ model: 'moving', playheadUs: NOW - MIN_US, spanUs: SPAN, widthPx: W, viewEndUs: NOW + 10 * SEC_US }), 960, 1_195],
  ];

  it.each(cases)('%s: stays at now and says live for 7 s, then goes live on release', (_name, view, from, to) => {
    const r = new Rig(view());
    r.apply(r.m.down(r.ptr(from), r.ctx()));
    r.t += 16;
    r.apply(r.m.move(r.ptr(to), r.ctx()));
    r.holdFor(200);
    expect(r.lastScrub().timeUs).toBe(r.nowUs);
    expect(r.card().state).toBe('live');
    for (let s = 1; s <= 7; s++) {
      r.holdFor(1_000);
      expect(r.view.playheadUs, `after ${s} s`).toBe(r.nowUs);
      expect(r.lastScrub().timeUs, `after ${s} s`).toBe(r.nowUs);
      const card = r.card();
      expect([card.state, card.label, card.detail], `after ${s} s`).toEqual(['live', 'Live', 'Let go to go live']);
    }
    r.t += 16;
    r.apply(r.m.up(r.ptr(to, { buttons: 0 }), r.ctx()));
    expect(r.reports.at(-1)?.kind).toBe('live');
  });

  it('keeps the playhead on the track when now is set back past the left end of a moving view', () => {
    const r = new Rig(createTimelineView({ model: 'moving', playheadUs: NOW - MIN_US, spanUs: SPAN, widthPx: W, viewEndUs: NOW + 30 * SEC_US }));
    r.apply(r.m.down(r.ptr(840), r.ctx()));
    r.t += 16;
    r.apply(r.m.move(r.ptr(1_120), r.ctx()));
    r.holdFor(200);
    expect(r.lastScrub().timeUs).toBe(r.nowUs);
    // A clock correction of six minutes back, more than the five the view spans.
    r.nowUs -= 6 * MIN_US;
    r.t += 16;
    r.apply(r.m.surroundings(r.t, r.ctx()));
    expect(r.view.playheadUs).toBe(r.nowUs);
    expect(r.view.startUs).toBeLessThanOrEqual(r.nowUs);
    expect(r.view.endUs).toBeGreaterThanOrEqual(r.nowUs);
    expect(r.lastScrub().timeUs).toBe(r.nowUs);
    r.t += 16;
    r.apply(r.m.up(r.ptr(1_120, { buttons: 0 }), r.ctx()));
    expect(r.reports.at(-1)?.kind).toBe('live');
  });

  it('moves the playhead on only while held at now: a drag held short of now stays where it is', () => {
    const r = new Rig(createTimelineView({ model: 'fixed', playheadUs: NOW - MIN_US, spanUs: SPAN, widthPx: W }));
    r.apply(r.m.down(r.ptr(900), r.ctx()));
    r.t += 16;
    r.apply(r.m.move(r.ptr(860), r.ctx()));
    const held = r.lastScrub().timeUs;
    expect(held).toBeLessThan(NOW);
    r.holdFor(7_000);
    expect(r.lastScrub().timeUs).toBe(held);
    expect(r.view.playheadUs).toBe(held);
  });
});
