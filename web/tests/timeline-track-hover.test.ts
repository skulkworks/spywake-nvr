import { describe, expect, it } from 'vitest';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { TrackGestures, type GestureContext, type GesturePointer, type GestureReport, type GestureStep } from '../src/ui/timeline/track-gestures';
import { HOUR_US } from '../src/ui/timeline/units';
import { createTimelineView, xToTime, type TimelineView } from '../src/ui/timeline/view';

// Hover on the timeline track, fed to the gesture machine as tables. UTC, now
// 13 December 15:00, a 1 h view 1200 px wide with the playhead at 12:00 (3 s a pixel).
const us = (iso: string) => Date.parse(iso) * 1_000;
const NOW = us('2026-12-13T15:00:00Z');
const P = us('2026-12-13T12:00:00Z');
const W = 1200;
const coverage = prepareCoverageHistory({
  items: [{ stream: 'main', earliest_us: us('2026-12-01T00:00:00Z'), runs: [{ start_us: us('2026-12-12T00:00:00Z'), end_us: NOW, recorded_us: NOW - us('2026-12-12T00:00:00Z') }] }],
  nowUs: NOW,
  loadedDays: new Set(['2026-12-12', '2026-12-13']),
  timeZone: 'UTC',
});
const fixed = (playheadUs = P) => createTimelineView({ model: 'fixed', playheadUs, spanUs: HOUR_US, widthPx: W });

class Rig {
  readonly m = new TrackGestures();
  reports: GestureReport[] = [];
  constructor(public view: TimelineView = fixed(), public nowUs = NOW) {}
  ctx(): GestureContext {
    return { view: this.view, nowUs: this.nowUs, coverage, reducedMotion: true, live: false };
  }
  private apply(s: GestureStep): GestureStep {
    if (s.view) this.view = s.view;
    this.reports.push(...s.reports);
    return s;
  }
  ptr(x: number, t: number, o: Partial<GesturePointer> = {}): GesturePointer {
    return { id: 1, kind: 'mouse', button: 0, buttons: 0, x, y: 40, t, altKey: false, ...o };
  }
  hover(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.hoverMove(this.ptr(x, t, o), this.ctx()));
  }
  down(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.down(this.ptr(x, t, { buttons: 1, ...o }), this.ctx()));
  }
  move(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.move(this.ptr(x, t, { buttons: 1, button: -1, ...o }), this.ctx()));
  }
  up(x: number, t: number, o: Partial<GesturePointer> = {}) {
    return this.apply(this.m.up(this.ptr(x, t, o), this.ctx()));
  }
  leave(kind: GesturePointer['kind'] = 'mouse') {
    return this.apply(this.m.leave({ kind }));
  }
  wheel(deltaX: number, deltaY: number, t: number) {
    return this.apply(this.m.wheel({ x: 600, t, deltaX, deltaY, deltaMode: 0, ctrlKey: false, shiftKey: false }, this.ctx()));
  }
  kinds(): string[] {
    return this.reports.map((r) => r.kind);
  }
}

describe('hover reports', () => {
  it('reports a mouse with no button held: its x and the time under it, once per change', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.hover(300, 10);
    r.hover(306, 20);
    expect(r.reports).toEqual([
      { kind: 'hover', x: 300, timeUs: xToTime(r.view, 300) },
      { kind: 'hover', x: 306, timeUs: xToTime(r.view, 306) },
    ]);
    expect(r.m.hover).toEqual({ x: 306, timeUs: xToTime(r.view, 306) });
    expect(r.m.watching).toBe(true);
    expect(r.m.busy).toBe(false);
  });

  it.each([
    { name: 'a pen', o: { kind: 'pen' as const } },
    { name: 'a finger', o: { kind: 'touch' as const } },
    { name: 'a mouse with a button held, brought in from elsewhere', o: { buttons: 1 } },
  ])('reports nothing for $name', ({ o }) => {
    const r = new Rig();
    r.hover(300, 0, o);
    expect(r.reports).toEqual([]);
    expect(r.m.hover).toBeNull();
    expect(r.m.watching).toBe(false);
  });

  it('ends a hover when a mouse with a button held moves in', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.hover(310, 10, { buttons: 2 });
    expect(r.kinds()).toEqual(['hover', 'hover-end']);
  });

  it('holds x to the track, 0 to its width, for the time and the x reported', () => {
    const r = new Rig();
    r.hover(-3, 0);
    r.hover(W + 5, 10);
    r.hover(-0.3, 20);
    r.hover(W + 0.3, 30);
    r.hover(W - 0.3, 40);
    expect(r.reports).toEqual([
      { kind: 'hover', x: 0, timeUs: xToTime(r.view, 0) },
      { kind: 'hover', x: W, timeUs: xToTime(r.view, W) },
      { kind: 'hover', x: 0, timeUs: xToTime(r.view, 0) },
      { kind: 'hover', x: W, timeUs: xToTime(r.view, W) },
      { kind: 'hover', x: W - 0.3, timeUs: xToTime(r.view, W - 0.3) },
    ]);
  });

  it('ends the hover when the track narrows past the resting mouse, and keeps it when the mouse is still on it', () => {
    const r = new Rig(createTimelineView({ model: 'fixed', playheadUs: P, spanUs: HOUR_US, widthPx: 1000 }));
    r.hover(700, 0);
    r.view = { ...r.view, widthPx: 800 };
    r.reports.push(...r.m.rehover(r.ctx()).reports);
    expect(r.reports.at(-1)).toEqual({ kind: 'hover', x: 700, timeUs: xToTime(r.view, 700) });
    r.view = { ...r.view, widthPx: 700 };
    r.reports.push(...r.m.rehover(r.ctx()).reports);
    expect(r.reports.at(-1)?.kind).toBe('hover');
    r.view = { ...r.view, widthPx: 600 };
    r.reports.push(...r.m.rehover(r.ctx()).reports);
    expect(r.reports.at(-1)).toEqual({ kind: 'hover-end' });
    expect(r.m.hover).toBeNull();
    expect(r.m.watching).toBe(false);
  });

  it('ends on leave, for a mouse only', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.leave('touch');
    expect(r.kinds()).toEqual(['hover']);
    r.leave();
    r.leave();
    expect(r.kinds()).toEqual(['hover', 'hover-end']);
    expect(r.m.watching).toBe(false);
  });

  it.each([
    { name: 'the primary button', o: {} },
    { name: 'another button', o: { button: 2, buttons: 2 } },
    { name: 'a finger', o: { kind: 'touch' as const, id: 7 } },
  ])('ends when a press begins, with $name, before anything else is reported', ({ o }) => {
    const r = new Rig();
    r.hover(300, 0);
    r.down(300, 10, o);
    expect(r.kinds()).toEqual(['hover', 'hover-end']);
  });

  it('reports nothing while busy, and hovers again on the first move after the gesture ends', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.down(300, 10);
    r.move(320, 26);
    // A mouse move while busy goes to the gesture, never to hover; the component sends hoverMove only while idle,
    // and the machine ignores it while busy anyway.
    r.hover(330, 30);
    r.move(330, 42);
    r.up(330, 400);
    expect(r.kinds()).toEqual(['hover', 'hover-end', 'scrub', 'scrub', 'scrub-end', 'commit']);
    r.hover(331, 420);
    expect(r.kinds().at(-1)).toBe('hover');
  });

  it('ends when a wheel pan starts a gesture, and stays through a wheel zoom', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.wheel(0, 40, 10);
    expect(r.kinds()).toEqual(['hover']);
    r.wheel(40, 0, 20);
    expect(r.kinds()).toEqual(['hover', 'hover-end', 'scrub']);
    expect(r.m.busy).toBe(true);
  });

  it('ends when everything is taken away (the window loses focus)', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.reports.push(...r.m.cancel(null, r.ctx()).reports);
    expect(r.kinds()).toEqual(['hover', 'hover-end']);
    expect(r.m.watching).toBe(false);
  });

  it('keeps a hover when one pointer is cancelled', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.reports.push(...r.m.cancel(5, r.ctx()).reports);
    expect(r.kinds()).toEqual(['hover']);
  });

  it('ends on dispose, and dispose reports nothing else', () => {
    const r = new Rig();
    r.hover(300, 0);
    expect(r.m.dispose().reports).toEqual([{ kind: 'hover-end' }]);
    expect(r.m.dispose().reports).toEqual([]);
    expect(r.m.watching).toBe(false);
    const idle = new Rig();
    expect(idle.m.dispose().reports).toEqual([]);
  });

  it('reports the new time under a resting mouse when the view or now moves it, and nothing when it does not', () => {
    const r = new Rig();
    r.hover(300, 0);
    r.reports.push(...r.m.rehover(r.ctx()).reports);
    expect(r.kinds()).toEqual(['hover']);
    r.view = fixed(P + 60_000_000);
    r.reports.push(...r.m.rehover(r.ctx()).reports);
    expect(r.reports.at(-1)).toEqual({ kind: 'hover', x: 300, timeUs: xToTime(r.view, 300) });
    // Not hovering: nothing.
    r.leave();
    r.view = fixed(P);
    expect(r.m.rehover(r.ctx()).reports).toEqual([]);
  });

  it('is not watched once the hover is over and no gesture is under way', () => {
    const r = new Rig();
    expect(r.m.watching).toBe(false);
    r.hover(10, 0);
    expect(r.m.watching).toBe(true);
    r.down(10, 5);
    expect(r.m.watching).toBe(true);
    r.up(10, 50);
    expect(r.m.watching).toBe(false);
  });
});
