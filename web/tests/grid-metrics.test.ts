import { expect, it } from 'vitest';
import { until } from './e2e/fixture';
import { clockedDelays, completedExclusions, completedWindow, failedWindow, GRID_WARMUP_TIMEOUT, deliveredRatio, keyPhases,
  distribution, drawIntervals, lateRatio, motionTarget, rowVerdict, unaccountedPictures, validLoad, workerCadence } from './e2e/grid-metrics';

it('scores cadence against the same window’s received pictures and deliberate exclusions', () => {
  const lane = { drawn: 236, received: 241, excluded: 5, late_ratio: 0, decoder_errors: 0, unclocked: 0 };
  expect(workerCadence(lane.drawn, 500, 12_500)).toBeCloseTo(19.667);
  expect(deliveredRatio(lane)).toBe(1);
  expect(motionTarget(lane)).toBe(true);
  expect(motionTarget({ ...lane, drawn: 99, received: 105 })).toBe(true);
  expect(motionTarget({ ...lane, drawn: 98, received: 105 })).toBe(false);
  expect(motionTarget({ ...lane, drawn: 0, received: lane.excluded })).toBe(false);
  expect(motionTarget({ ...lane, late_ratio: lateRatio(1, 2, 242, 5) })).toBe(false);
  expect(motionTarget({ ...lane, late_ratio: .01 })).toBe(false);
  expect(motionTarget({ ...lane, decoder_errors: 1 })).toBe(false);
  expect(motionTarget({ ...lane, unclocked: 1 })).toBe(false);
});

it('requires three passing sessions, retains exclusions, and scores exact load boundaries', () => {
  expect(rowVerdict(['pass', 'invalid', 'pass', 'pass'])).toBe('pass');
  expect(rowVerdict(['pass', 'miss', 'pass'])).toBe('miss');
  expect(rowVerdict(['pass', 'invalid', 'pass'])).toBe('invalid');
  expect(rowVerdict(['miss', 'invalid', 'pass'])).toBe('miss');
  expect(rowVerdict(['pass', 'pass', 'pass', 'pass', 'pass', 'miss'], 6, 5)).toBe('pass');
  expect(rowVerdict(['pass', 'pass', 'pass', 'pass', 'miss', 'miss'], 6, 5)).toBe('miss');
  expect(rowVerdict(['pass', 'pass', 'pass', 'pass', 'pass', 'invalid'], 6, 5)).toBe('invalid');
  expect(validLoad(3.99, 6)).toBe(true);
  expect(validLoad(4, 5)).toBe(false);
  expect(validLoad(3, 6.001)).toBe(false);
  expect(distribution(Array.from({ length: 100 }, (_, index) => 100 - index))).toEqual({
    samples: 100, median: 50.5, p95: 95, p99: 99, max: 100,
  });
  expect(drawIntervals([10, 20, 65, 70])).toMatchObject({ min: 5, median: 10, p05: 5, p95: 45, spread: 40 });
});

it('keeps a fixture timeout separate from a scored browser warm-up failure', async () => {
  const fixtureTimeout = 'Timed out waiting for the local fixture to start.';
  await expect(until(async () => undefined, 0)).rejects.toThrow(fixtureTimeout);
  await expect(until(async () => undefined, 0, GRID_WARMUP_TIMEOUT)).rejects.toThrow(GRID_WARMUP_TIMEOUT);
  expect(failedWindow(false, fixtureTimeout)).toEqual({ status: 'invalid', reason: fixtureTimeout });
  expect(failedWindow(true, GRID_WARMUP_TIMEOUT)).toEqual({ status: 'miss', reason: GRID_WARMUP_TIMEOUT });
});

it('publishes reasons and hypothetical scores for completed exclusions', () => {
  const load = completedWindow(true, true, true, 3.9, 6.001);
  const lock = completedWindow(false, true, false, 3.9, 5);
  const short = completedWindow(true, false, true, 3.9, 6);
  expect(load).toEqual({ status: 'invalid', reason: 'Load rose above 6 at the end of the window.', would_pass: true });
  expect(lock).toEqual({ status: 'invalid', reason: 'Console locked during the window.', would_pass: false });
  expect(short).toMatchObject({ status: 'miss', reason: 'The worker clock recorded less than twelve seconds.' });
  expect(completedExclusions([load, lock, short, failedWindow(false, 'Fixture start failed.')])).toEqual([
    { reason: load.reason, would_pass: true }, { reason: lock.reason, would_pass: false },
  ]);
});

it('retains the clock at both window boundaries and aggregates ingress separately from presentation timestamps', () => {
  const first = { clock: { offsetUs: -1_400, rttUs: 200, uncertaintyUs: 100 } };
  const last = { clock: { offsetUs: -1_100, rttUs: 400, uncertaintyUs: 250 } };
  expect(clockedDelays(first, last, [
    { delayUs: 32_000, ingressDelayUs: 25_000 },
    { delayUs: 40_000, ingressDelayUs: 45_000 },
    { delayUs: null, ingressDelayUs: null },
  ])).toEqual({
    clock_start: first.clock, clock_end: last.clock,
    delay_us: { samples: 2, median: 36_000, p95: 40_000, p99: 40_000, max: 40_000 },
    ingress_delay_us: { samples: 2, median: 35_000, p95: 45_000, p99: 45_000, max: 45_000 },
  });
});

it('omits in-budget pictures from both denominators and counts overdue pictures as late', () => {
  const counts = { drawn: 238, received: 242, excluded: 0, in_flight: 1, overdue: 1, dropped: 2 };
  const scored = { ...counts, late_ratio: lateRatio(0, counts.dropped, counts.received, 0, 1, 1),
    unaccounted: unaccountedPictures(counts), decoder_errors: 0, unclocked: 0 };
  expect(scored.unaccounted).toBe(0);
  expect(deliveredRatio(scored)).toBe(238 / 241);
  expect(scored.late_ratio).toBe(3 / 241);
  expect(motionTarget(scored)).toBe(false);
  expect(deliveredRatio({ drawn: 0, received: 1, excluded: 0, in_flight: 1 })).toBe(0);
  expect(unaccountedPictures({ ...counts, overdue: 0 })).toBe(1);
  expect(motionTarget({ ...scored, drawn: 241, late_ratio: 0, unaccounted: -3 })).toBe(false);
});

it('records actual key arrivals and signed phases relative to the reference camera', () => {
  const phases = keyPhases([[500, 2500, 4500], [1000, 3000, 5000], [2200, 4200], []]);
  expect(phases?.reference_period_us).toBe(2_000);
  expect(phases?.lanes.map(({ phase_us }) => phase_us?.median ?? null)).toEqual([0, 500, -300, null]);
  expect(phases?.lanes[2].key_arrivals_us).toEqual([1700, 3700]);
  expect(keyPhases([[], [1000]])).toBeNull();
});
