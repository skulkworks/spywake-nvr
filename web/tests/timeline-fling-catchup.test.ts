import { describe, expect, it } from 'vitest';
import {
  FLING_FRICTION_PER_MS,
  flingDurationMs,
  flingFromPointerVelocity,
  flingPositionAt,
  FLING_RELEASE_MAX_IDLE_MS,
  FLING_VELOCITY_SAMPLES,
  releaseVelocityPxPerMs,
} from '../src/ui/timeline/fling';
import { HOUR_US, MIN_US } from '../src/ui/timeline/units';

const T0 = Date.parse('2026-12-13T18:00:00Z') * 1_000;

describe('timeline fling', () => {
  it('applies exponential friction 0.994 per ms to the position and the resting point', () => {
    expect(FLING_FRICTION_PER_MS).toBe(0.994);

    // Velocity v0 = 1_000_000 us/ms (= 1 s per ms): it comes to rest -v0 / ln(0.994) = 166_166_165.16 us on.
    const v0 = 1_000_000;
    const rest = flingPositionAt(T0, v0, 1e6);
    expect(rest - T0).toBeCloseTo(166_166_165.16, 0);

    // At t = 0: stays at T0
    expect(flingPositionAt(T0, v0, 0)).toBe(T0);

    // At t = 100 ms: (0.994^100 - 1) / ln(0.994) = 75.136900 ms -> 75_136_900 us
    const pos100 = flingPositionAt(T0, v0, 100);
    expect(pos100 - T0).toBeCloseTo(75_136_900, 0);

    // At t = 500 ms: strictly between pos100 and rest
    const pos500 = flingPositionAt(T0, v0, 500);
    expect(pos500).toBeGreaterThan(pos100);
    expect(pos500).toBeLessThan(rest);
  });

  it('clamps fling positions to earliestUs and nowUs and converts pointer release velocity', () => {
    const bounds = { earliestUs: T0 - 30 * MIN_US, nowUs: T0 + 10 * MIN_US };

    // Huge forward fling clamps at nowUs
    expect(flingPositionAt(T0, 50_000_000, 1e6, bounds)).toBe(bounds.nowUs);
    // Huge backward fling clamps at earliestUs
    expect(flingPositionAt(T0, -50_000_000, 1e6, bounds)).toBe(bounds.earliestUs);

    // Slow release (<= 0.5 px/ms) does not start a fling
    const noFling = flingFromPointerVelocity(T0, 0.5, HOUR_US, 720, bounds);
    expect(noFling.active).toBe(false);
    expect(noFling.restTimeUs).toBe(T0);

    // Fast drag right (+1.0 px/ms on 720 px 1h track -> -5_000_000 us/ms) glides backward
    const fast = flingFromPointerVelocity(T0, 1.0, HOUR_US, 720, bounds);
    expect(fast.active).toBe(true);
    expect(fast.velocityUsPerMs).toBe(-5_000_000);
    // Duration from 1.0 px/ms down to 0.02 px/ms: ln(0.02) / ln(0.994) = 650.045 ms
    expect(fast.durationMs).toBeCloseTo(650.045, 2);
    expect(flingDurationMs(100, 2)).toBeCloseTo(650.045, 2);
    // Position at durationMs equals restTimeUs exactly (0.98 * -830_830_825.8 = -814_214_209 us)
    expect(fast.restTimeUs - T0).toBe(-814_214_209);
    expect(flingPositionAt(fast.startUs, fast.velocityUsPerMs, fast.durationMs, bounds)).toBe(
      fast.restTimeUs,
    );

    // Frame-by-frame sweep (16 ms frames + final end at durationMs): step size never increases
    let prevPos = fast.startUs;
    let prevStep = Infinity;
    for (let t = 16; t < fast.durationMs; t += 16) {
      const pos = flingPositionAt(fast.startUs, fast.velocityUsPerMs, t, bounds);
      const step = Math.abs(pos - prevPos);
      expect(step).toBeLessThanOrEqual(prevStep);
      prevStep = step;
      prevPos = pos;
    }
    const finalStep = Math.abs(fast.restTimeUs - prevPos);
    expect(finalStep).toBeLessThanOrEqual(prevStep);
  });
});

describe('release velocity', () => {
  it('takes six positions and an 80 ms idle limit from the prototype', () => {
    expect(FLING_VELOCITY_SAMPLES).toBe(6);
    expect(FLING_RELEASE_MAX_IDLE_MS).toBe(80);
  });

  const steady = (n: number, pxPerMs: number, stepMs = 16) => Array.from({ length: n }, (_, i) => ({ x: 100 + i * pxPerMs * stepMs, t: 1_000 + i * stepMs }));

  it.each([
    { name: 'no positions', samples: [], releaseMs: 1_000, want: 0 },
    { name: 'one position', samples: [{ x: 10, t: 1_000 }], releaseMs: 1_000, want: 0 },
    // Two positions 16 ms apart, 32 px: 2 px/ms.
    { name: 'two positions', samples: [{ x: 10, t: 1_000 }, { x: 42, t: 1_016 }], releaseMs: 1_016, want: 2 },
    // Leftward is negative.
    { name: 'leftward', samples: [{ x: 42, t: 1_000 }, { x: 10, t: 1_016 }], releaseMs: 1_020, want: -2 },
    // Only the last six count: an early slow stretch is forgotten. Positions 0..9 at 16 ms; the last six run from x(4) to x(9).
    {
      name: 'the last six of ten',
      samples: [...steady(4, 0.1), ...steady(6, 1.5).map((s, i) => ({ x: 200 + i * 24, t: 1_064 + i * 16 }))],
      releaseMs: 1_144,
      want: (5 * 24) / (5 * 16),
    },
    // Two positions in the same millisecond are divided by 1 ms, not 0.
    { name: 'within one millisecond', samples: [{ x: 10, t: 1_000 }, { x: 13, t: 1_000.5 }], releaseMs: 1_001, want: 3 },
    // Released 80 ms after the last position still counts; 81 ms has no speed.
    { name: 'released 80 ms after', samples: steady(6, 1), releaseMs: 1_080 + 80, want: 1 },
    { name: 'released 81 ms after', samples: steady(6, 1), releaseMs: 1_080 + 81, want: 0 },
  ])('$name', ({ samples, releaseMs, want }) => {
    expect(releaseVelocityPxPerMs(samples, releaseMs)).toBeCloseTo(want, 9);
  });
});

describe('fling bounds where now and the oldest footage cross', () => {
  it('follows the one rule clampTimeToBounds has: now wins', () => {
    // Now before the oldest footage (a clock set back): every position the fling gives is now.
    const bounds = { earliestUs: T0 + HOUR_US, nowUs: T0 };
    expect(flingPositionAt(T0 - HOUR_US, 1_000, 50, bounds)).toBe(T0);
    expect(flingPositionAt(T0 + 2 * HOUR_US, -1_000, 1e6, bounds)).toBe(T0);
    const fling = flingFromPointerVelocity(T0 - MIN_US, 2, HOUR_US, 1_200, bounds);
    expect(fling.restTimeUs).toBe(T0);
    expect(flingFromPointerVelocity(T0 - MIN_US, 0.1, HOUR_US, 1_200, bounds).startUs).toBe(T0);
  });
});
