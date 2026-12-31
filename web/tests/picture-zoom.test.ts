import { describe, expect, it } from 'vitest';
import {
  clampZoom, doubleTapZoom, dragBy, forgetZoom, isZoomed, keepZoom, keptZoom, KEY_ZOOM_STEP, levelLabel, MAX_LEVEL, zoomShown, pictureAt,
  pinchZoom, scrollBy, selectionBetween, SELECT_START_PX, UNZOOMED, viewOf, wheelFactor, wheelPixels, zoomAnnouncement, ZoomAnnouncer,
  zoomAround, zoomToSelection, ZoomTaps, DOUBLE_TAP_MS, type Zoom,
} from '../src/ui/picture-zoom';

const close = (actual: number, expected: number, digits = 9) => expect(actual).toBeCloseTo(expected, digits);
const sameZoom = (actual: Zoom, expected: Zoom) => {
  close(actual.level, expected.level);
  close(actual.x, expected.x);
  close(actual.y, expected.y);
};

describe('the largest zoom', () => {
  // 26 December 2026: drags over a grid tile worked "like 50% of the time", the small ones not: an HD camera stopped at 6×.
  it('fills the view with a small selection: a sixteenth of the picture, whatever the stream and the window', () => {
    const at = { x: 0.3, y: 0.6 };
    for (const side of [1 / 6, 1 / 10, 1 / 16]) {
      const zoom = zoomShown({ x0: at.x, y0: at.y, x1: at.x + side, y1: at.y + side }, MAX_LEVEL);
      close(zoom.level, 1 / side, 6);
      close(zoom.x, at.x, 6);
      close(zoom.y, at.y, 6);
    }
    expect(zoomShown({ x0: 0.3, y0: 0.6, x1: 0.31, y1: 0.61 }, MAX_LEVEL).level).toBe(16);
  });
});

describe('limits', () => {
  it('keeps the level between 1 and the largest, and the part shown inside the picture', () => {
    sameZoom(clampZoom({ level: 20, x: 0.5, y: 0.5 }, 8), { level: 8, x: 0.5, y: 0.5 });
    sameZoom(clampZoom({ level: 4, x: 0.9, y: -0.2 }, 8), { level: 4, x: 0.75, y: 0 });
    expect(clampZoom({ level: 0.5, x: 0.2, y: 0.2 }, 8)).toBe(UNZOOMED);
    expect(clampZoom({ level: 1.0004, x: 0.0001, y: 0 }, 8)).toBe(UNZOOMED);
    expect(clampZoom({ level: Number.NaN, x: 0, y: 0 }, 8)).toBe(UNZOOMED);
  });

  it('gives the same zoom back when it is already inside its limits', () => {
    const zoom = { level: 3, x: 0.1, y: 0.2 };
    expect(clampZoom(zoom, 8)).toBe(zoom);
  });

  it('says whether a part is shown, and gives the view drawn', () => {
    expect(isZoomed(UNZOOMED)).toBe(false);
    expect(viewOf(UNZOOMED)).toBeNull();
    expect(viewOf({ level: 4, x: 0.25, y: 0.5 })).toEqual({ x: 0.25, y: 0.5, w: 0.25, h: 0.25 });
  });

  it('turns points of the box into points of the picture', () => {
    const zoom = { level: 4, x: 0.25, y: 0.5 };
    expect(pictureAt(zoom, { x: 0.5, y: 0.5 })).toEqual({ x: 0.375, y: 0.625 });
  });
});

describe('a selection', () => {
  it('fills the box at the camera’s proportions: widened on its shorter side around its centre', () => {
    // A wide selection 0.4 across and 0.1 down becomes 0.4 square (in the box's fractions, the camera's proportions).
    const zoom = zoomToSelection(UNZOOMED, { x0: 0.2, y0: 0.45, x1: 0.6, y1: 0.55 }, 16);
    sameZoom(zoom, { level: 2.5, x: 0.2, y: 0.3 });
    // A tall one, drawn from its lower right corner.
    sameZoom(zoomToSelection(UNZOOMED, { x0: 0.6, y0: 0.8, x1: 0.5, y1: 0.4 }, 16), { level: 2.5, x: 0.35, y: 0.4 });
  });

  it('moves inward where the widened part would reach past an edge', () => {
    const zoom = zoomToSelection(UNZOOMED, { x0: 0, y0: 0.95, x1: 0.2, y1: 1 }, 16);
    sameZoom(zoom, { level: 5, x: 0, y: 0.8 });
  });

  it('inside a zoomed picture selects inside what is shown and zooms further', () => {
    const first = { level: 2, x: 0.5, y: 0.5 };
    const zoom = zoomToSelection(first, { x0: 0, y0: 0, x1: 0.5, y1: 0.5 }, 16);
    sameZoom(zoom, { level: 4, x: 0.5, y: 0.5 });
  });

  it('stops at the largest zoom, centred on the selection', () => {
    const zoom = zoomToSelection(UNZOOMED, { x0: 0.49, y0: 0.49, x1: 0.51, y1: 0.51 }, 8);
    sameZoom(zoom, { level: 8, x: 0.5 - 1 / 16, y: 0.5 - 1 / 16 });
  });

  it('of no size changes nothing', () => {
    const zoom = { level: 2, x: 0.1, y: 0.1 };
    expect(zoomToSelection(zoom, { x0: 0.3, y0: 0.3, x1: 0.3, y1: 0.3 }, 16)).toBe(zoom);
  });

  it('is drawn only once the press has gone further than 12 px in a straight line, and kept inside the box', () => {
    expect(selectionBetween({ x: 100, y: 100 }, { x: 100 + SELECT_START_PX, y: 100 }, 800, 450)).toBeNull();
    expect(selectionBetween({ x: 100, y: 100 }, { x: 108, y: 108 }, 800, 450)).toBeNull();
    expect(selectionBetween({ x: 100, y: 100 }, { x: 113, y: 100 }, 800, 450)).toEqual({ left: 100, top: 100, width: 13, height: 0 });
    // 10 px each way is 14 px from the press: past the threshold (a tap's distance is the same, so it is no tap).
    expect(selectionBetween({ x: 100, y: 100 }, { x: 110, y: 110 }, 800, 450)).toEqual({ left: 100, top: 100, width: 10, height: 10 });
    expect(selectionBetween({ x: 700, y: 400 }, { x: 900, y: -50 }, 800, 450)).toEqual({ left: 700, top: 0, width: 100, height: 400 });
  });
});

describe('the wheel and a pinch', () => {
  it('zoom around the point under the pointer, which stays under it', () => {
    const at = { x: 0.3, y: 0.7 };
    let zoom: Zoom = UNZOOMED;
    const under = pictureAt(zoom, at);
    for (const factor of [1.5, 1.2, 2, 0.8]) {
      zoom = zoomAround(zoom, factor, at, 16);
      const now = pictureAt(zoom, at);
      close(now.x, under.x);
      close(now.y, under.y);
    }
    close(zoom.level, 1.5 * 1.2 * 2 * 0.8);
  });

  it('stop at the limits, and an edge wins over the point', () => {
    expect(zoomAround({ level: 2, x: 0.2, y: 0.2 }, 0.25, { x: 0.5, y: 0.5 }, 16)).toBe(UNZOOMED);
    close(zoomAround({ level: 12, x: 0.4, y: 0.4 }, 2, { x: 0.5, y: 0.5 }, 16).level, 16);
    // Zooming out near the left edge: the part shown cannot start before the picture.
    expect(zoomAround({ level: 4, x: 0, y: 0 }, 0.5, { x: 0.9, y: 0.5 }, 16).x).toBe(0);
  });

  it('a pinch keeps the point between the fingers between them, and moves with them', () => {
    const start = { level: 2, x: 0.25, y: 0.25 };
    const from = { x: 0.4, y: 0.6 }, to = { x: 0.5, y: 0.5 };
    const zoom = pinchZoom(start, 1.5, from, to, 16);
    close(zoom.level, 3);
    const was = pictureAt(start, from), now = pictureAt(zoom, to);
    close(now.x, was.x);
    close(now.y, was.y);
  });

  it('a pinch closing past 1× is the whole picture', () => {
    expect(pinchZoom({ level: 2, x: 0.2, y: 0.3 }, 0.3, { x: 0.5, y: 0.5 }, { x: 0.5, y: 0.5 }, 16)).toBe(UNZOOMED);
  });

  it('wheel movements: lines and pages in pixels; small movements count more per pixel; never more than doubling', () => {
    expect(wheelPixels(3, 1)).toBe(120);
    expect(wheelPixels(1, 2, 700)).toBe(700);
    expect(wheelPixels(-10, 0)).toBe(-10);
    close(wheelFactor(-10), Math.exp(0.1 * Math.log(2)));
    close(wheelFactor(100), Math.exp(-0.1 * Math.log(11)));
    // A mouse notch (100 px, or 3 lines) zooms about 1.27×; a trackpad's small movements about 1 % a pixel.
    expect(wheelFactor(-100)).toBeCloseTo(1.27, 2);
    expect(Math.log(wheelFactor(-2)) / 2).toBeCloseTo(0.009, 3);
    expect(wheelFactor(-100_000)).toBe(2);
    expect(wheelFactor(100_000)).toBe(0.5);
    expect(wheelFactor(0)).toBe(1);
  });

  it('zooms steadily more as the movement grows, with no step anywhere (49 and 50 px zoom nearly alike)', () => {
    let previous = 1;
    for (let dy = 1; dy <= 400; dy++) {
      const factor = wheelFactor(-dy);
      expect(factor).toBeGreaterThan(previous);
      expect(factor / previous).toBeLessThan(1.011);
      previous = factor;
    }
    expect(wheelFactor(-50) / wheelFactor(-49)).toBeLessThan(1.002);
  });
});

describe('moving a zoomed picture', () => {
  it('follows a dragging hand and stops at the edges', () => {
    const zoom = { level: 4, x: 0.5, y: 0.5 };
    sameZoom(dragBy(zoom, 0.4, -0.2, 16), { level: 4, x: 0.4, y: 0.55 });
    sameZoom(dragBy(zoom, -4, 4, 16), { level: 4, x: 0.75, y: 0 });
  });

  it('scrolls with the wheel the way a page larger than its window does', () => {
    const zoom = { level: 4, x: 0.5, y: 0.5 };
    // 80 px down on a 800 × 450 box: the part shown moves down by 80 / 450 of the box, a quarter of that of the picture.
    sameZoom(scrollBy(zoom, 0, 90, 800, 450, 16), { level: 4, x: 0.5, y: 0.5 + 90 / 450 / 4 });
  });

  it('does nothing at 1×', () => {
    expect(dragBy(UNZOOMED, 0.3, 0.3, 16)).toBe(UNZOOMED);
    expect(scrollBy(UNZOOMED, 30, 30, 800, 450, 16)).toBe(UNZOOMED);
  });
});

describe('words, motion and keeping', () => {
  it.each([[1, '1.0×'], [1.002, '1.01×'], [1.04, '1.04×'], [1.0266, '1.03×'], [1.094, '1.10×'], [1.1, '1.1×'], [3.24, '3.2×'], [3, '3.0×'],
    [9.96, '10×'], [12.4, '12×'], [16, '16×']])('level %s reads %s', (level, words) => {
    expect(levelLabel(level)).toBe(words);
  });

  it('announces a settled zoom and a reset', () => {
    expect(zoomAnnouncement({ level: 3.24, x: 0, y: 0 })).toBe('Zoomed to 3.2×');
    expect(zoomAnnouncement(UNZOOMED)).toBe('Zoom reset');
    // Just into a zoom: said as a zoom, never as 1.0×.
    expect(zoomAnnouncement({ level: 1.03, x: 0, y: 0 })).toBe('Zoomed to 1.03×');
  });

  it('says going into a zoom and out of it at once, however quickly, and the level once it settles', () => {
    const zoomed = { level: 2.5, x: 0.2, y: 0.2 };
    const words = new ZoomAnnouncer(UNZOOMED);
    // In and out again before anything settles: both said, as they happen.
    expect(words.shown(zoomed)).toBe('Zoomed in');
    expect(words.shown({ ...zoomed, level: 3 })).toBeNull();
    expect(words.shown(UNZOOMED)).toBe('Zoom reset');
    expect(words.settled(UNZOOMED)).toBeNull();
    // In and settled: the level, once; a move at the same level says nothing.
    expect(words.shown(zoomed)).toBe('Zoomed in');
    expect(words.settled(zoomed)).toBe('Zoomed to 2.5×');
    expect(words.settled({ ...zoomed, x: 0.3 })).toBeNull();
    expect(words.settled({ ...zoomed, level: 4 })).toBe('Zoomed to 4.0×');
    // Out: said at once, not again when it settles.
    expect(words.shown(UNZOOMED)).toBe('Zoom reset');
    expect(words.settled(UNZOOMED)).toBeNull();
    // A screen that opens zoomed (kept for it) says nothing until the zoom changes.
    const kept = new ZoomAnnouncer(zoomed);
    expect(kept.shown(zoomed)).toBeNull();
    expect(kept.settled(zoomed)).toBeNull();
  });

  it('keeps the zoom of the camera screen on show only, and forgets it when the view changes or it resets', () => {
    forgetZoom();
    expect(keptZoom('a')).toBe(UNZOOMED);
    keepZoom('a', { level: 3, x: 0.1, y: 0.2 });
    expect(keptZoom('a')).toEqual({ level: 3, x: 0.1, y: 0.2 });
    // Another camera's screen: the first camera's zoom is not kept beside it.
    keepZoom('b', { level: 2, x: 0, y: 0 });
    expect(keptZoom('a')).toBe(UNZOOMED);
    expect(keptZoom('b')).toEqual({ level: 2, x: 0, y: 0 });
    forgetZoom();
    expect(keptZoom('b')).toBe(UNZOOMED);
    keepZoom('a', { level: 3, x: 0.1, y: 0.2 });
    keepZoom('a', UNZOOMED);
    expect(keptZoom('a')).toBe(UNZOOMED);
  });
});

describe('the zoom keys', () => {
  it('step by one mouse wheel notch, so two in and two out come back to 1×', () => {
    expect(KEY_ZOOM_STEP).toBeCloseTo(wheelFactor(-100), 12);
    expect(KEY_ZOOM_STEP).toBeGreaterThan(1.2);
    expect(KEY_ZOOM_STEP).toBeLessThan(1.35);
    const centre = { x: 0.5, y: 0.5 };
    let zoom = zoomAround(zoomAround(UNZOOMED, KEY_ZOOM_STEP, centre, 8), KEY_ZOOM_STEP, centre, 8);
    expect(zoom.level).toBeCloseTo(KEY_ZOOM_STEP ** 2, 9);
    expect(zoom.x).toBeCloseTo(0.5 - 1 / (2 * zoom.level), 9);
    zoom = zoomAround(zoomAround(zoom, 1 / KEY_ZOOM_STEP, centre, 8), 1 / KEY_ZOOM_STEP, centre, 8);
    expect(zoom).toBe(UNZOOMED);
  });
});

describe('a double-tap or double-click', () => {
  it('zooms to 2.5× centred on the point at 1×, inside the edges and the largest level, and resets a zoom', () => {
    const near = (zoom: { level: number; x: number; y: number }, level: number, x: number, y: number) => {
      expect(zoom.level).toBeCloseTo(level, 9);
      expect(zoom.x).toBeCloseTo(x, 9);
      expect(zoom.y).toBeCloseTo(y, 9);
    };
    near(doubleTapZoom(UNZOOMED, { x: 0.5, y: 0.5 }, 8), 2.5, 0.3, 0.3);
    near(doubleTapZoom(UNZOOMED, { x: 0.4, y: 0.6 }, 8), 2.5, 0.2, 0.4);
    // Near an edge: as near as the picture allows.
    near(doubleTapZoom(UNZOOMED, { x: 0.05, y: 0.95 }, 8), 2.5, 0, 0.6);
    // A largest level below 2.5: that.
    near(doubleTapZoom(UNZOOMED, { x: 0.5, y: 0.5 }, 2), 2, 0.25, 0.25);
    expect(doubleTapZoom({ level: 3, x: 0.1, y: 0.2 }, { x: 0.5, y: 0.5 }, 8)).toBe(UNZOOMED);
  });
});

describe('taps on a zoomed picture', () => {
  function clock() {
    let now = 0;
    const timers: { at: number; run: () => void; done: boolean }[] = [];
    const after = (ms: number, run: () => void) => {
      const timer = { at: now + ms, run, done: false };
      timers.push(timer);
      return () => { timer.done = true; };
    };
    const advance = (ms: number) => {
      now += ms;
      for (const timer of timers) if (!timer.done && timer.at <= now) { timer.done = true; timer.run(); }
    };
    return { after, advance };
  }

  it('acts on a tap once it has waited', () => {
    const c = clock();
    const taps = new ZoomTaps(c.after);
    const acts: string[] = [];
    expect(taps.tap({ x: 100, y: 100, t: 0 }, () => acts.push('first'))).toBe(false);
    expect(taps.waiting).toBe(true);
    c.advance(DOUBLE_TAP_MS - 1);
    expect(acts).toEqual([]);
    c.advance(1);
    expect(acts).toEqual(['first']);
    expect(taps.waiting).toBe(false);
  });

  it('takes a second tap near and soon after as a double tap: neither acts', () => {
    const c = clock();
    const taps = new ZoomTaps(c.after);
    const acts: string[] = [];
    taps.tap({ x: 100, y: 100, t: 0 }, () => acts.push('first'));
    c.advance(100);
    expect(taps.tap({ x: 110, y: 115, t: 100 }, () => acts.push('second'))).toBe(true);
    c.advance(1_000);
    expect(acts).toEqual([]);
  });

  it('keeps two taps apart when the second is too far or too late: each acts at its own time', () => {
    for (const second of [{ x: 150, y: 100, t: 100 }, { x: 100, y: 100, t: DOUBLE_TAP_MS + 1 }]) {
      const c = clock();
      const taps = new ZoomTaps(c.after);
      const acts: string[] = [];
      taps.tap({ x: 100, y: 100, t: 0 }, () => acts.push('first'));
      c.advance(second.t);
      expect(taps.tap(second, () => acts.push('second'))).toBe(false);
      c.advance(DOUBLE_TAP_MS);
      expect(acts).toEqual(['first', 'second']);
    }
  });

  it('drops every waiting tap on cancel', () => {
    const c = clock();
    const taps = new ZoomTaps(c.after);
    const acts: string[] = [];
    taps.tap({ x: 100, y: 100, t: 0 }, () => acts.push('first'));
    taps.tap({ x: 300, y: 100, t: 50 }, () => acts.push('second'));
    taps.cancel();
    c.advance(1_000);
    expect(acts).toEqual([]);
    expect(taps.waiting).toBe(false);
  });
});

describe('the zoom of a picture Fill crops', () => {
  // Three quarters of the height shows at 1×, centred; the box is the whole picture's, a quarter of it outside the area.
  const part = { w: 1, h: 0.75 };
  /** The top and bottom of what the area shows, as fractions of the picture. */
  const seen = (zoom: Zoom) => {
    const at = (y: number) => pictureAt(zoom, { x: 0.5, y }).y;
    return [at((1 - part.h) / 2), at((1 + part.h) / 2)];
  };

  it('gives the canvas, which holds only what the area shows, the same part the whole picture’s box would show there', () => {
    const inView = { x: 0, y: 0.125, w: 1, h: 0.75 };
    expect(viewOf(UNZOOMED, inView)).toEqual(inView);
    const zoom = clampZoom({ level: 2, x: 0.1, y: 9 }, 16, part), view = viewOf(zoom, inView)!;
    expect(view).toMatchObject({ x: 0.1, w: 0.5, h: 0.375 });
    close(view.y, seen(zoom)[0]);
    close(view.y + view.h, seen(zoom)[1]);
  });

  it('goes out to the chosen fit, centred', () => {
    expect(clampZoom({ level: 0.4, x: 0, y: 0.3 }, 8, part)).toBe(UNZOOMED);
    expect(seen(UNZOOMED)).toEqual([0.125, 0.875]);
    expect(zoomAround({ level: 2, x: 0, y: 0.6 }, 0.25, { x: 0.5, y: 0.5 }, 16, part)).toBe(UNZOOMED);
  });

  it('can be moved to the edges Fill cut off, and no further', () => {
    const up = dragBy({ level: 2, x: 0.25, y: 0.25 }, 0, 5, 16, part), down = dragBy({ level: 2, x: 0.25, y: 0.25 }, 0, -5, 16, part);
    close(seen(up)[0], 0);
    close(seen(down)[1], 1);
    // Across, nothing is cut off: the limits are the whole picture's.
    expect(dragBy({ level: 2, x: 0.25, y: 0.25 }, 5, 0, 16, part).x).toBe(0);
  });

  it('comes back to the centre evenly as it nears 1×, with no jump at the end', () => {
    let last = seen(clampZoom({ level: 2, x: 0, y: -1 }, 16, part))[0];
    for (let step = 199; step >= 100; step--) {
      const top = seen(clampZoom({ level: step / 100, x: 0, y: -1 }, 16, part))[0];
      expect(top).toBeGreaterThanOrEqual(-1e-9);
      expect(Math.abs(top - last)).toBeLessThan(0.02);
      last = top;
    }
    close(last, 0.125);
  });

  it.each([0.9, 0.75, 0.46, 0.2, 0.05])('has every edge in reach by 2× where only %f of a side shows', (side) => {
    for (const part of [{ w: side, h: 1 }, { w: 1, h: side }]) {
      const axis = part.w < 1 ? 'x' : 'y';
      const at = (zoom: Zoom, edge: number) => pictureAt(zoom, { x: 0.5, y: 0.5, [axis]: edge })[axis];
      const zoom = { level: 2, x: 0.25, y: 0.25 };
      close(at(dragBy(zoom, 9, 9, 16, part), (1 - side) / 2), 0);
      close(at(dragBy(zoom, -9, -9, 16, part), (1 + side) / 2), 1);
    }
  });

  it('fits a selection into the part that shows', () => {
    // All of the height that shows, a tenth of the width: nothing to zoom to.
    expect(zoomToSelection(UNZOOMED, { x0: 0.4, y0: 0.125, x1: 0.5, y1: 0.875 }, 16, part)).toBe(UNZOOMED);
    // Half the height that shows: 2×, all of it in view.
    const zoom = zoomToSelection(UNZOOMED, { x0: 0.4, y0: 0.125, x1: 0.5, y1: 0.5 }, 16, part);
    close(zoom.level, 2);
    close(seen(zoom)[0], 0.125);
    close(seen(zoom)[1], 0.5);
  });

  it('keeps a selection dragged out of the area at its edge', () => {
    expect(selectionBetween({ x: 100, y: 200 }, { x: 300, y: 900 }, 800, 400, part)).toEqual({ left: 100, top: 200, width: 200, height: 150 });
  });
});
