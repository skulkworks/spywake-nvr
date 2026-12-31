import type { DrawSample, LiveStats } from '../../src/lib/sw/live-engine';

export const GRID_WARMUP_TIMEOUT = 'The browser grid did not draw 30 clocked motion pictures per lane during warm-up.';

export function failedWindow(fixtureStarted: boolean, reason: string) {
  return { status: fixtureStarted ? 'miss' as const : 'invalid' as const, reason };
}

export function completedWindow(passed: boolean, enoughTime: boolean, unlocked: boolean, start: number, end: number) {
  const qualified = enoughTime && passed;
  const exclusion = !unlocked ? 'Console locked during the window.' :
    !validLoad(start, end) ? 'Load rose above 6 at the end of the window.' : undefined;
  return {
    status: exclusion ? 'invalid' as const : qualified ? 'pass' as const : 'miss' as const,
    reason: exclusion ?? (!enoughTime ? 'The worker clock recorded less than twelve seconds.' : undefined),
    would_pass: exclusion === undefined ? undefined : qualified,
  };
}

export function completedExclusions(windows: readonly { status: string; would_pass?: boolean; reason?: string }[]) {
  return windows.flatMap(({ status, would_pass, reason }) =>
    status === 'invalid' && would_pass !== undefined ? [{ would_pass, reason }] : []);
}

export function clockedDelays(first: Pick<LiveStats, 'clock'>, last: Pick<LiveStats, 'clock'>,
  samples: readonly Pick<DrawSample, 'delayUs' | 'ingressDelayUs'>[]) {
  return {
    clock_start: first.clock, clock_end: last.clock,
    delay_us: distribution(samples.flatMap(({ delayUs }) => delayUs ?? [])),
    ingress_delay_us: distribution(samples.flatMap(({ ingressDelayUs }) => ingressDelayUs ?? [])),
  };
}

export type Motion = {
  drawn: number;
  received: number;
  excluded: number;
  in_flight?: number;
  unaccounted?: number;
  late_ratio: number;
  decoder_errors: number;
  unclocked: number;
};

export function deliveredRatio({ drawn, received, excluded, in_flight = 0 }: Pick<Motion, 'drawn' | 'received' | 'excluded' | 'in_flight'>) {
  const eligible = received - excluded - in_flight;
  return eligible > 0 ? drawn / eligible : 0;
}

export function motionTarget(lane: Motion) {
  return !lane.unaccounted && deliveredRatio(lane) >= 0.99 && lane.late_ratio < 0.01 && lane.decoder_errors === 0 && lane.unclocked === 0;
}

type PictureCounts = { drawn: number; dropped: number; received: number; excluded: number; in_flight: number; overdue: number };
export function unaccountedPictures({ received, excluded, drawn, dropped, in_flight, overdue }: PictureCounts) {
  return received - excluded - drawn - dropped - in_flight - overdue;
}

export function lateRatio(overBudget: number, dropped: number, received: number, excluded: number, inFlight = 0, overdue = 0) {
  const scored = received - excluded - inFlight;
  return scored > 0 ? (overBudget + dropped + overdue) / scored : 1;
}

export function rowVerdict(windows: readonly ('pass' | 'miss' | 'invalid')[], required = 3, passing = required) {
  const valid = windows.filter((status) => status !== 'invalid');
  if (valid.filter((status) => status === 'miss').length > required - passing) return 'miss';
  return valid.length === required ? 'pass' : 'invalid';
}

export const validLoad = (start: number, end: number) => start < 4 && end <= 6;

export function workerCadence(drawn: number, startMs: number, endMs: number) {
  return endMs > startMs ? drawn * 1000 / (endMs - startMs) : 0;
}

export function distribution(values: readonly number[]) {
  if (!values.length) return null;
  const sorted = [...values].sort((left, right) => left - right);
  const percentile = (p: number) => sorted[Math.ceil(sorted.length * p) - 1];
  const median = (sorted[(sorted.length - 1) >> 1] + sorted[sorted.length >> 1]) / 2;
  return { samples: sorted.length, median, p95: percentile(.95), p99: percentile(.99), max: sorted.at(-1)! };
}

export function drawIntervals(finishedUs: readonly number[]) {
  const intervals = finishedUs.slice(1).map((finished, index) => finished - finishedUs[index]).sort((left, right) => left - right);
  const summary = distribution(intervals);
  if (!summary) return null;
  const p05 = intervals[Math.ceil(intervals.length * .05) - 1];
  return { ...summary, min: intervals[0], p05, spread: summary.p95 - p05 };
}

export function range(values: number[]) {
  if (!values.length) return null;
  const sorted = [...values].sort((left, right) => left - right);
  const middle = Math.floor(sorted.length / 2);
  const median = sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
  return { median, min: sorted[0], max: sorted.at(-1)! };
}

/** Measured key ingress relative to the first key of camera 1 in this window. */
export function keyPhases(arrivals: readonly (readonly number[])[]) {
  const [reference = []] = arrivals;
  if (!reference.length) return null;
  const origin = reference[0];
  const period = drawIntervals(reference)?.median ?? null;
  return { reference_period_us: period, lanes: arrivals.map((keys) => {
    const relative = keys.map((time) => time - origin);
    return {
      key_arrivals_us: relative,
      phase_us: period && period > 0 ? distribution(relative.map((time) => {
        const offset = ((time % period) + period) % period;
        return Math.round(offset > period / 2 ? offset - period : offset);
      })) : null,
    };
  }) };
}
