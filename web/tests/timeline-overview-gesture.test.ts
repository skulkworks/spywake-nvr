import { describe, expect, it } from 'vitest';
import { overviewRange, type OverviewView } from '../src/ui/timeline/overview';
import { OverviewGesture } from '../src/ui/timeline/overview-gesture';
import { HOUR_US } from '../src/ui/timeline/units';

const NOW = Date.parse('2026-12-16T12:00:00Z') * 1_000;
const WIDTH = 1000;

function setup(view: OverviewView = { spanUs: 12 * HOUR_US, endUs: NOW - 6 * HOUR_US }) {
  let current = view;
  const gesture = new OverviewGesture({
    view: () => current,
    setView: (next) => { current = next; },
    nowUs: () => NOW,
    widthPx: () => WIDTH,
    shownRange: () => overviewRange(current, NOW),
  });
  return { gesture, get view() { return current; } };
}

const touch = (id: number, x: number, y = 30) => ({ id, x, y, kind: 'touch' as const });

describe('OverviewGesture', () => {
  it('pans with one finger past the slop, and a press that never moved is a click', () => {
    const t = setup();
    const before = t.view;
    t.gesture.down(touch(1, 500));
    expect(t.gesture.move(touch(1, 505))).toBe('still');
    expect(t.gesture.up(1)).toBe(true);
    t.gesture.down(touch(1, 500));
    expect(t.gesture.move(touch(1, 600))).toBe('pan');
    expect(overviewRange(t.view, NOW).endUs).toBeLessThan(overviewRange(before, NOW).endUs);
    expect(t.gesture.up(1)).toBe(false);
  });

  it('releases a scrub without panning, and drops a cancelled or pinched scrub', () => {
    const t = setup();
    const original = t.view;
    t.gesture.down(touch(1, 400), true);
    expect(t.gesture.move(touch(1, 500))).toBe('scrub');
    expect(t.view).toEqual(original);
    expect(t.gesture.up(1)).toBe(true);

    t.gesture.down(touch(1, 400), true);
    expect(t.gesture.up(1, true)).toBe(false);

    t.gesture.down(touch(1, 400), true);
    t.gesture.down(touch(2, 600), true);
    expect(t.gesture.move(touch(2, 700))).toBe('pinch');
    expect(t.gesture.up(2)).toBe(false);
    expect(t.gesture.up(1)).toBe(false);
  });

  it('zooms with two fingers, and lifting one keeps the zoom: the other finger pans from the zoomed view', () => {
    const t = setup();
    t.gesture.down(touch(1, 400));
    t.gesture.down(touch(2, 600));
    // Fingers apart: zoomed in.
    expect(t.gesture.move(touch(2, 800))).toBe('pinch');
    const zoomed = t.view.spanUs;
    expect(zoomed).toBeLessThan(12 * HOUR_US);
    // One finger lifts; the other moves on.
    expect(t.gesture.up(2)).toBe(false);
    expect(t.gesture.move(touch(1, 420))).toBe('pan');
    expect(t.view.spanUs).toBe(zoomed);
    expect(t.gesture.move(touch(1, 480))).toBe('pan');
    expect(t.view.spanUs).toBe(zoomed);
    // Lifting the last finger is not a click.
    expect(t.gesture.up(1)).toBe(false);
  });

  it('starts a pinch from where the fingers are: a second finger after a one-finger pan', () => {
    const t = setup();
    t.gesture.down(touch(1, 300));
    expect(t.gesture.move(touch(1, 500))).toBe('pan');
    expect(t.view.spanUs).toBe(12 * HOUR_US);
    t.gesture.down(touch(2, 700));
    // The fingers are 200 px apart, not the 400 from where the first one landed: a 1 px move barely zooms.
    expect(t.gesture.move(touch(1, 501))).toBe('pinch');
    expect(t.view.spanUs).toBeGreaterThan(12 * HOUR_US);
    expect(t.view.spanUs).toBeLessThan(12 * HOUR_US * 1.01);
    // Pinched together to half the distance: twice the span, the zoom's own limit allowing.
    expect(t.gesture.move(touch(2, 601))).toBe('pinch');
    expect(t.view.spanUs).toBe(24 * HOUR_US);
  });

  it('keeps the pair pinching when a third finger lands, and the third finger changes nothing', () => {
    const t = setup();
    t.gesture.down(touch(1, 400));
    t.gesture.down(touch(2, 600));
    expect(t.gesture.move(touch(2, 800))).toBe('pinch');
    expect(t.view.spanUs).toBe(6 * HOUR_US);
    t.gesture.down(touch(3, 100));
    expect(t.view.spanUs).toBe(6 * HOUR_US);
    // An original finger moves on: still the same pinch, a little further in, never back to 12 h.
    expect(t.gesture.move(touch(2, 810))).toBe('pinch');
    expect(t.view.spanUs).toBeLessThan(6 * HOUR_US);
    expect(t.view.spanUs).toBeGreaterThan(6 * HOUR_US * 0.95);
    const pinched = t.view;
    // The third finger moving does nothing.
    expect(t.gesture.move(touch(3, 300))).toBe('still');
    expect(t.view).toBe(pinched);
    // No finger of the three is a click.
    expect(t.gesture.up(3)).toBe(false);
    expect(t.gesture.up(2)).toBe(false);
    expect(t.view.spanUs).toBe(pinched.spanUs);
    expect(t.gesture.up(1)).toBe(false);
  });
});
