import { describe, expect, it } from 'vitest';
import { DAY_US, HOUR_US, MIN_US } from '../src/ui/timeline/units';
import {
  DEFAULT_SPAN_US,
  SPAN_MAX_US,
  SPAN_MIN_US,
  WHEEL_LINE_PX,
  WHEEL_PAN_COMMIT_DELAY_MS,
  ZOOM_STEP_FACTOR,
  clampSpanUs,
  formatSpanLabel,
  resetZoomSpanUs,
  sliderPositionToSpanUs,
  spanUsToSliderPosition,
  zoomInSpanUs,
  zoomOutSpanUs,
  zoomSpanByPinch,
  zoomSpanByWheel,
  wheelDeltaPx,
  wheelIntent,
} from '../src/ui/timeline/zoom';

describe('timeline zoom', () => {
  it('pins the span bounds and key step factor', () => {
    expect(SPAN_MIN_US).toBe(300_000_000); // 5 min
    expect(SPAN_MAX_US).toBe(86_400_000_000); // 24 h
    expect(DEFAULT_SPAN_US).toBe(3_600_000_000); // 1 h
    expect(ZOOM_STEP_FACTOR).toBe(1.6);
    expect(resetZoomSpanUs()).toBe(3_600_000_000);
  });

  const sliderCases: Array<{
    name: string;
    spanUs: number;
    expectedPosition: number;
  }> = [
    { name: '5 min (minimum)', spanUs: 5 * MIN_US, expectedPosition: 0 },
    { name: '15 min', spanUs: 15 * MIN_US, expectedPosition: 0.193999639 },
    { name: '1 hour', spanUs: 1 * HOUR_US, expectedPosition: 0.438799928 },
    { name: '3 hours', spanUs: 3 * HOUR_US, expectedPosition: 0.632799567 },
    { name: '6 hours', spanUs: 6 * HOUR_US, expectedPosition: 0.755199711 },
    { name: '12 hours', spanUs: 12 * HOUR_US, expectedPosition: 0.877599856 },
    { name: '24 hours (maximum)', spanUs: 24 * HOUR_US, expectedPosition: 1 },
  ];

  it.each(sliderCases)(
    'maps span <-> slider logarithmically and round-trips at $name',
    ({ spanUs, expectedPosition }) => {
      const pos = spanUsToSliderPosition(spanUs);
      expect(pos).toBeCloseTo(expectedPosition, 6);

      const roundTrippedSpan = sliderPositionToSpanUs(pos);
      expect(Math.abs(roundTrippedSpan - spanUs)).toBeLessThanOrEqual(1);
    },
  );

  it('round-trips slider positions across the entire [0, 1] range', () => {
    const positions = [0, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 1];
    for (const p of positions) {
      const span = sliderPositionToSpanUs(p);
      expect(span).toBeGreaterThanOrEqual(300_000_000);
      expect(span).toBeLessThanOrEqual(86_400_000_000);
      expect(spanUsToSliderPosition(span)).toBeCloseTo(p, 7);
    }
    // Midpoint on log scale is geometric mean sqrt(5 min * 24 h) = sqrt(288) * 5 min = 5_091_168_825 us
    expect(sliderPositionToSpanUs(0.5)).toBe(5_091_168_825);
  });

  it('clamps spans and slider positions so nothing exceeds 24 h or drops below 5 min', () => {
    expect(clampSpanUs(0)).toBe(300_000_000);
    expect(clampSpanUs(60_000_000)).toBe(300_000_000);
    expect(clampSpanUs(48 * HOUR_US)).toBe(86_400_000_000);
    expect(sliderPositionToSpanUs(-0.5)).toBe(300_000_000);
    expect(sliderPositionToSpanUs(1.5)).toBe(86_400_000_000);
    expect(spanUsToSliderPosition(10 * DAY_US)).toBe(1);
    expect(spanUsToSliderPosition(1)).toBe(0);
  });

  const stepCases: Array<{
    name: string;
    startUs: number;
    expectedOutUs: number;
    expectedInUs: number;
  }> = [
    {
      name: 'from 1 h',
      startUs: 3_600_000_000,
      expectedOutUs: 5_760_000_000, // 96 min
      expectedInUs: 2_250_000_000, // 37.5 min
    },
    {
      name: 'clamps zoom in at 5 min',
      startUs: 360_000_000, // 6 min
      expectedOutUs: 576_000_000,
      expectedInUs: 300_000_000,
    },
    {
      name: 'clamps zoom out at 24 h',
      startUs: 64_800_000_000, // 18 h
      expectedOutUs: 86_400_000_000,
      expectedInUs: 40_500_000_000,
    },
  ];

  it.each(stepCases)('steps by 1.6x ($name)', ({ startUs, expectedOutUs, expectedInUs }) => {
    expect(zoomOutSpanUs(startUs)).toBe(expectedOutUs);
    expect(zoomInSpanUs(startUs)).toBe(expectedInUs);
  });

  const labelCases: Array<[number, string]> = [
    [5 * MIN_US, '5 min'],
    [15 * MIN_US, '15 min'],
    [59 * MIN_US, '59 min'],
    [1 * HOUR_US, '1 h'],
    [90 * MIN_US, '1 h 30 min'],
    [2 * HOUR_US + 5 * MIN_US, '2 h 5 min'],
    [24 * HOUR_US, '24 h'],
    [36 * HOUR_US, '24 h'], // clamped
  ];

  it.each(labelCases)('formats friendly span label for %i us as %s', (spanUs, expected) => {
    expect(formatSpanLabel(spanUs)).toBe(expected);
  });

  it('pins wheel and pinch zoom sensitivity and minimum pinch distance as exact numbers', () => {
    const wheelCases: Array<{
      name: string;
      deltaY: number;
      ctrlKey: boolean;
      expectedUs: number;
    }> = [
      { name: 'zero delta', deltaY: 0, ctrlKey: false, expectedUs: 3_600_000_000 },
      // 3_600_000_000 * exp(100 * 0.0025) = 4_622_491_499.5...
      { name: 'plain wheel out (+100)', deltaY: 100, ctrlKey: false, expectedUs: 4_622_491_500 },
      // 3_600_000_000 * exp(-100 * 0.0025) = 2_803_682_819.05...
      { name: 'plain wheel in (-100)', deltaY: -100, ctrlKey: false, expectedUs: 2_803_682_819 },
      // 3_600_000_000 * exp(100 * 0.01) = 9_785_814_582.45...
      { name: 'ctrl/trackpad pinch out (+100)', deltaY: 100, ctrlKey: true, expectedUs: 9_785_814_582 },
      // 3_600_000_000 * exp(-100 * 0.01) = 1_324_365_988.21...
      { name: 'ctrl/trackpad pinch in (-100)', deltaY: -100, ctrlKey: true, expectedUs: 1_324_365_988 },
    ];
    for (const c of wheelCases) {
      expect(zoomSpanByWheel(HOUR_US, c.deltaY, c.ctrlKey)).toBe(c.expectedUs);
    }

    const pinchCases: Array<{
      name: string;
      initialDist: number;
      currentDist: number;
      expectedUs: number;
    }> = [
      { name: 'spread 2x zooms in to 30 min', initialDist: 100, currentDist: 200, expectedUs: 1_800_000_000 },
      { name: 'pinch 2x zooms out to 2 h', initialDist: 200, currentDist: 100, expectedUs: 7_200_000_000 },
      // currentDist clamped to PINCH_MIN_DIST_PX = 20 -> 100 / 20 = 5x -> 5 h
      { name: 'below 20 px floor clamps current distance to 20 px', initialDist: 100, currentDist: 5, expectedUs: 18_000_000_000 },
    ];
    for (const c of pinchCases) {
      expect(zoomSpanByPinch(HOUR_US, c.initialDist, c.currentDist)).toBe(c.expectedUs);
    }
  });
});

describe('wheel input', () => {
  it('commits a wheel pan 350 ms after its last movement and counts a line as 16 px', () => {
    expect(WHEEL_PAN_COMMIT_DELAY_MS).toBe(350);
    expect(WHEEL_LINE_PX).toBe(16);
  });

  it.each([
    { name: 'pixels as they are', delta: -7.5, mode: 0, want: -7.5 },
    { name: 'three lines', delta: 3, mode: 1, want: 48 },
    { name: 'one page, the track wide', delta: -1, mode: 2, want: -1200 },
  ])('reads $name', ({ delta, mode, want }) => {
    expect(wheelDeltaPx(delta, mode, 1200)).toBe(want);
  });

  it.each([
    { name: 'vertical zooms', dx: 2, dy: -40, shift: false, want: { kind: 'zoom', deltaPx: -40 } },
    { name: 'horizontal pans', dx: 30, dy: 4, shift: false, want: { kind: 'pan', deltaPx: 30 } },
    { name: 'leftward pans back', dx: -30, dy: 4, shift: false, want: { kind: 'pan', deltaPx: -30 } },
    { name: 'an even split zooms', dx: 10, dy: 10, shift: false, want: { kind: 'zoom', deltaPx: 10 } },
    { name: 'Shift with a vertical wheel pans by it', dx: 0, dy: 50, shift: true, want: { kind: 'pan', deltaPx: 50 } },
    { name: 'Shift with a horizontal part pans by that', dx: 12, dy: 50, shift: true, want: { kind: 'pan', deltaPx: 12 } },
  ])('$name', ({ dx, dy, shift, want }) => {
    expect(wheelIntent(dx, dy, shift)).toEqual(want);
  });
});
