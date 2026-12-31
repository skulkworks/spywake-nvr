import { describe, expect, it } from 'vitest';
import {
  backingStoreSize,
  hairlineDevicePx,
  lineDevicePx,
  snapLine,
  snapSpan,
} from '../src/ui/timeline/track-pixels';
import {
  hatchPhasePx,
  hatchRedrawDue,
  motionWakeDelayMs,
  pictureShiftDevicePx,
  redrawDue,
  type DrawnTime,
} from '../src/ui/timeline/track-redraw';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { localDaySpan } from '../src/ui/timeline/days';
import { localDateTimeToUtcUs, localDayKeyOf } from '../src/ui/timeline/timezone';
import { createTimelineView, type TrackModel } from '../src/ui/timeline/view';

describe('line widths', () => {
  it.each([
    { dpr: 1, hairline: 1, two: 2, three: 3 },
    { dpr: 1.25, hairline: 1, two: 3, three: 4 },
    { dpr: 1.5, hairline: 1, two: 3, three: 5 },
    { dpr: 2, hairline: 1, two: 4, three: 6 },
    { dpr: 3, hairline: 2, two: 6, three: 9 },
    { dpr: 0.5, hairline: 1, two: 1, three: 2 },
  ])('at $dpr×: hairline $hairline, 2 px line $two, 3 px band $three', ({ dpr, hairline, two, three }) => {
    expect(hairlineDevicePx(dpr)).toBe(hairline);
    expect(lineDevicePx(2, dpr)).toBe(two);
    expect(lineDevicePx(3, dpr)).toBe(three);
  });

  it('never gives a line narrower than one device pixel', () => {
    expect(lineDevicePx(0.1, 1)).toBe(1);
    expect(lineDevicePx(0, 3)).toBe(1);
  });
});

describe('snapLine', () => {
  it.each([
    { css: 100, px: 1, dpr: 1, start: 100 },
    { css: 100.4, px: 1, dpr: 1, start: 100 },
    { css: 100.6, px: 1, dpr: 1, start: 100 },
    { css: 101.1, px: 1, dpr: 1, start: 101 },
    { css: 100, px: 2, dpr: 1, start: 99 },
    { css: 100.5, px: 2, dpr: 1, start: 100 },
    { css: 100, px: 1, dpr: 2, start: 200 },
    { css: 100.3, px: 1, dpr: 2, start: 200 },
    { css: 100, px: 4, dpr: 2, start: 198 },
    { css: 100, px: 2, dpr: 3, start: 299 },
    { css: 33.3333, px: 2, dpr: 3, start: 99 },
    { css: 0, px: 1, dpr: 2, start: 0 },
  ])('$px device px centred on $css at $dpr× starts at $start', ({ css, px, dpr, start }) => {
    const run = snapLine(css, px, dpr);
    expect(run).toEqual({ start, size: px });
    expect(Number.isInteger(run.start)).toBe(true);
    // The run's centre is within half a device pixel of the asked position.
    expect(Math.abs(run.start + px / 2 - css * dpr)).toBeLessThanOrEqual(0.5 + 1e-9);
  });
});

describe('snapSpan', () => {
  it.each([
    { from: 10, to: 20, dpr: 1, min: 0, start: 10, size: 10 },
    { from: 10.4, to: 20.6, dpr: 1, min: 0, start: 10, size: 11 },
    { from: 10.25, to: 10.5, dpr: 2, min: 0, start: 21, size: 0 },
    { from: 10.25, to: 10.5, dpr: 2, min: 1, start: 21, size: 1 },
    { from: 10, to: 10.2, dpr: 1, min: 1, start: 10, size: 1 },
    { from: 1 / 3, to: 2 / 3, dpr: 3, min: 0, start: 1, size: 1 },
  ])('$from to $to at $dpr× (at least $min) covers $size from $start', ({ from, to, dpr, min, start, size }) => {
    expect(snapSpan(from, to, dpr, min)).toEqual({ start, size });
  });

  it('leaves no seam and no overlap between fills that share an edge, at any ratio', () => {
    for (const dpr of [1, 1.25, 1.5, 2, 2.625, 3]) {
      for (let edge = 0; edge < 50; edge += 0.37) {
        const a = snapSpan(edge - 7.3, edge, dpr);
        const b = snapSpan(edge, edge + 5.1, dpr);
        expect(a.start + a.size).toBe(b.start);
      }
    }
  });
});

describe('backingStoreSize', () => {
  it.each([
    { w: 1408, h: 84, dpr: 1, box: undefined, width: 1408, height: 84 },
    { w: 1408, h: 84, dpr: 2, box: undefined, width: 2816, height: 168 },
    { w: 358, h: 92, dpr: 3, box: undefined, width: 1074, height: 276 },
    { w: 100.4, h: 84, dpr: 1.5, box: undefined, width: 151, height: 126 },
    { w: 100.4, h: 84, dpr: 1.5, box: { width: 150, height: 126 }, width: 150, height: 126 },
    { w: 0, h: 0, dpr: 2, box: undefined, width: 1, height: 1 },
    { w: 300, h: 84, dpr: 2, box: { width: 0, height: 0 }, width: 600, height: 168 },
    // A device-pixel box that does not match the ratio (an emulated ratio) is not trusted.
    { w: 1408, h: 84, dpr: 2, box: { width: 1408, height: 84 }, width: 2816, height: 168 },
    { w: 1408.5, h: 84, dpr: 2, box: { width: 2818, height: 168 }, width: 2818, height: 168 },
    { w: 1408.5, h: 84, dpr: 2, box: { width: 2819, height: 168 }, width: 2817, height: 168 },
    // Within a device pixel and a half of the CSS size times the ratio, the device-pixel box is taken as it is.
    // 110% zoom on a 1× screen: the ratio is the 32-bit float 1.100000023841858, and 1000 px can be 1099 device px.
    { w: 1000, h: 84, dpr: Math.fround(1.1), box: { width: 1099, height: 92 }, width: 1099, height: 92 },
    { w: 1000, h: 84, dpr: Math.fround(1.1), box: { width: 1101, height: 93 }, width: 1101, height: 93 },
    { w: 1000, h: 84, dpr: Math.fround(1.1), box: { width: 1098, height: 92 }, width: 1100, height: 92 },
    { w: 1000.4, h: 84, dpr: 1.25, box: { width: 1252, height: 105 }, width: 1252, height: 105 },
    { w: 1000.4, h: 84, dpr: 1.25, box: { width: 1253, height: 105 }, width: 1251, height: 105 },
    { w: 100.4, h: 84, dpr: 1.5, box: { width: 152, height: 126 }, width: 152, height: 126 },
    { w: 100.4, h: 84, dpr: 1.5, box: { width: 153, height: 126 }, width: 151, height: 126 },
    { w: 358.33, h: 92, dpr: 3, box: { width: 1076, height: 276 }, width: 1076, height: 276 },
    { w: 358.33, h: 92, dpr: 3, box: { width: 1077, height: 276 }, width: 1075, height: 276 },
    // The emulated ratio stays rejected at 3× too.
    { w: 358, h: 92, dpr: 3, box: { width: 358, height: 92 }, width: 1074, height: 276 },
  ])('$w × $h at $dpr× with box $box.width × $box.height gives $width × $height', ({ w, h, dpr, box, width, height }) => {
    expect(backingStoreSize(w, h, dpr, box)).toEqual({ width, height });
  });
});

describe('redrawing', () => {
  const at = (nowUs: number, over: Partial<DrawnTime> = {}): DrawnTime => ({
    startUs: nowUs - 0.75 * HOUR_US,
    spanUs: HOUR_US,
    widthPx: 1440,
    playheadUs: nowUs,
    nowUs,
    ...over,
  });

  it.each([
    // live in the fixed model: the whole picture moves with now (1 h over 1440 px = 2.5 s per CSS pixel)
    { name: 'live 1 s later at 1×', a: at(0), b: at(1_000_000), dpr: 1, shift: 0.4, due: false },
    { name: 'live 1.25 s later at 1×', a: at(0), b: at(1_250_000), dpr: 1, shift: 0.5, due: true },
    { name: 'live 1 s later at 2×', a: at(0), b: at(1_000_000), dpr: 2, shift: 0.8, due: true },
    // paused: the view stands still and only the edge of now moves, inside the view
    {
      name: 'paused, now 2 s later',
      a: at(0, { startUs: -0.75 * HOUR_US, playheadUs: -HOUR_US / 2 }),
      b: at(2_000_000, { startUs: -0.75 * HOUR_US, playheadUs: -HOUR_US / 2 }),
      dpr: 1,
      shift: 0.8,
      due: true,
    },
    // moving model while playing: the playhead moves over a still view
    {
      name: 'playhead 1 s along a still view',
      a: at(0, { startUs: -HOUR_US, playheadUs: -HOUR_US / 2, nowUs: 0 }),
      b: at(0, { startUs: -HOUR_US, playheadUs: -HOUR_US / 2 + 1_000_000, nowUs: 0 }),
      dpr: 1,
      shift: 0.4,
      due: false,
    },
    { name: 'a different span', a: at(0), b: at(0, { spanUs: 2 * HOUR_US }), dpr: 1, shift: Infinity, due: true },
    { name: 'a different width', a: at(0), b: at(0, { widthPx: 390 }), dpr: 1, shift: Infinity, due: true },
    { name: 'nothing changed', a: at(0), b: at(0), dpr: 3, shift: 0, due: false },
  ])('$name: shift $shift device px, due $due', ({ a, b, dpr, shift, due }) => {
    expect(pictureShiftDevicePx(a, b, dpr)).toBeCloseTo(shift, 9);
    expect(redrawDue(a, b, dpr)).toBe(due);
  });

  it('is always due with nothing drawn yet', () => {
    expect(redrawDue(null, at(0), 1)).toBe(true);
  });

  it.each([
    { span: 5 * MIN_US, width: 1440, dpr: 1, rate: 1, ms: 104.1666 },
    { span: 5 * MIN_US, width: 1440, dpr: 2, rate: 1, ms: 52.0833 },
    { span: HOUR_US, width: 1440, dpr: 1, rate: 1, ms: 1250 },
    { span: DAY_US, width: 1440, dpr: 1, rate: 1, ms: 30_000 },
    { span: DAY_US, width: 358, dpr: 3, rate: 1, ms: 40_223.46 },
    { span: HOUR_US, width: 1440, dpr: 1, rate: 16, ms: 78.125 },
    { span: HOUR_US, width: 1440, dpr: 1, rate: 0, ms: Infinity },
  ])('$span µs over $width px at $dpr×, rate $rate: wake after $ms ms', ({ span, width, dpr, rate, ms }) => {
    const got = motionWakeDelayMs(span, width, dpr, rate);
    if (ms === Infinity) expect(got).toBe(Infinity);
    else expect(got).toBeCloseTo(ms, 2);
  });

  it('wakes exactly when the live picture becomes due', () => {
    for (const [span, width, dpr] of [[5 * MIN_US, 1440, 1], [HOUR_US, 390, 2], [DAY_US, 1000, 3]]) {
      const ms = motionWakeDelayMs(span, width, dpr);
      const a = at(0, { spanUs: span, widthPx: width, startUs: -0.75 * span });
      const later = (us: number) => at(us, { spanUs: span, widthPx: width, startUs: us - 0.75 * span });
      expect(redrawDue(a, later(ms * 1_000 * 0.99), dpr)).toBe(false);
      expect(redrawDue(a, later(ms * 1_000 * 1.0001), dpr)).toBe(true);
    }
  });
});

describe('now moving on its own', () => {
  const tz = 'Europe/London';
  const london = (hour: number, minute = 0, second = 0) =>
    localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, hour, minute, second, tz);
  const span = 5 * MIN_US;
  const width = 1440;
  /** A paused 5 min view with its playhead at `playheadUs`, drawn at `nowUs` as the track records it. */
  const drawnAt = (model: TrackModel, playheadUs: number, nowUs: number, nowGapStartUs: number | null = null): DrawnTime => {
    const v = createTimelineView({ playheadUs, spanUs: span, widthPx: width, model, live: false });
    const day = localDaySpan(localDayKeyOf(nowUs, tz), tz);
    return {
      startUs: v.startUs,
      spanUs: v.spanUs,
      widthPx: v.widthPx,
      playheadUs: v.playheadUs,
      nowUs,
      nowDay: { startUs: day.startUs, endUs: day.endUs },
      nowGapStartUs,
    };
  };
  const nextAt = (d: DrawnTime, nowUs: number): DrawnTime => ({
    startUs: d.startUs,
    spanUs: d.spanUs,
    widthPx: d.widthPx,
    playheadUs: d.playheadUs,
    nowUs,
  });
  const P = london(5);
  const viewOf = (model: TrackModel, playheadUs = P) => createTimelineView({ playheadUs, spanUs: span, widthPx: width, model, live: false });
  // 5 min over 1440 px at 1×: 4.8 device px a second.
  const rows = (model: TrackModel) => {
    const v = viewOf(model);
    const lateP = london(13, 55);
    const late = viewOf(model, lateP);
    return [
      { name: '10 h after the view, 150 ms later', a: drawnAt(model, P, v.endUs + 10 * HOUR_US), next: v.endUs + 10 * HOUR_US + 150_000, shift: 0 },
      { name: '10 h after the view, a minute later', a: drawnAt(model, P, v.endUs + 10 * HOUR_US), next: v.endUs + 10 * HOUR_US + MIN_US, shift: 0 },
      { name: 'an hour before the view, a minute later', a: drawnAt(model, P, v.startUs - HOUR_US), next: v.startUs - HOUR_US + MIN_US, shift: 0 },
      // About 10 h after a view ending near 14:00, now passes local midnight: "today" becomes "yesterday".
      { name: 'about 10 h after the view, across local midnight', a: drawnAt(model, lateP, london(23, 59, 59) + 900_000), next: london(23, 59, 59) + 1_050_000, shift: Infinity, viewEnd: late.endUs },
      { name: 'inside the view, 150 ms later', a: drawnAt(model, P, P - 30 * SEC_US), next: P - 30 * SEC_US + 150_000, shift: 0.72 },
      { name: 'inside the view, 50 ms later', a: drawnAt(model, P, P - 30 * SEC_US), next: P - 30 * SEC_US + 50_000, shift: 0.24 },
      { name: 'coming onto the view at its end', a: drawnAt(model, P, v.endUs + 20_000), next: v.endUs - 200_000, shift: 0.96 },
      { name: 'leaving the view at its end', a: drawnAt(model, P, v.endUs - 200_000), next: v.endUs + 10 * HOUR_US, shift: 0.96 },
      { name: 'jumping from before the view to after it', a: drawnAt(model, P, v.startUs - HOUR_US), next: v.endUs + HOUR_US, shift: width },
      // A gap on the picture runs up to now and its label says 3h 20m: a second later it still does, at 3h 21m it changes.
      { name: 'a gap to now labelled 3h 20m, a second later', a: drawnAt(model, P, v.endUs + 10 * HOUR_US, v.endUs + 10 * HOUR_US - (3 * HOUR_US + 20 * MIN_US + 10 * SEC_US)), next: v.endUs + 10 * HOUR_US + SEC_US, shift: 0 },
      { name: 'a gap to now labelled 3h 20m, 50 s later', a: drawnAt(model, P, v.endUs + 10 * HOUR_US, v.endUs + 10 * HOUR_US - (3 * HOUR_US + 20 * MIN_US + 10 * SEC_US)), next: v.endUs + 10 * HOUR_US + 50 * SEC_US, shift: Infinity },
    ];
  };
  for (const model of ['fixed', 'moving'] as const) {
    it.each(rows(model))(`${model} model, now $name: shift $shift device px`, ({ a, next, shift, viewEnd }) => {
      if (viewEnd !== undefined) expect(a.nowUs - viewEnd).toBeGreaterThan(9.9 * HOUR_US);
      const b = nextAt(a, next);
      if (shift === Infinity) expect(pictureShiftDevicePx(a, b, 1)).toBe(Infinity);
      else expect(pictureShiftDevicePx(a, b, 1)).toBeCloseTo(shift, 9);
      expect(redrawDue(a, b, 1)).toBe(shift >= 0.5);
    });
  }

  it('checks the same in both models: the playhead stands inside the view', () => {
    for (const model of ['fixed', 'moving'] as const) {
      const v = viewOf(model);
      expect(P).toBeGreaterThan(v.startUs);
      expect(P - 30 * SEC_US).toBeGreaterThan(v.startUs);
      expect(P).toBeLessThan(v.endUs - 200_000);
    }
  });
});

describe('hatch', () => {
  it.each([
    { ms: 0, phase: 0 },
    { ms: 40, phase: 1 },
    { ms: 480, phase: 0 },
    { ms: 500, phase: 0.5 },
    { ms: -40, phase: 11 },
  ])('at $ms ms moving 25 px/s over a 12 px period is at $phase', ({ ms, phase }) => {
    expect(hatchPhasePx(ms, 25, 12)).toBeCloseTo(phase, 9);
  });

  it.each([
    { drawn: 0, next: 0.4, dpr: 1, due: false },
    { drawn: 0, next: 0.5, dpr: 1, due: true },
    { drawn: 0, next: 0.25, dpr: 2, due: true },
    { drawn: 11.8, next: 0.1, dpr: 1, due: false },
    { drawn: 11.6, next: 0.1, dpr: 1, due: true },
  ])('drawn at $drawn, now $next at $dpr×: due $due', ({ drawn, next, dpr, due }) => {
    expect(hatchRedrawDue(drawn, next, 12, dpr)).toBe(due);
  });
});
