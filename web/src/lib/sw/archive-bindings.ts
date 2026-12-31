import type { Direction, Range } from './api';

export function bindingAt(bounds: Range, durationUs: number, atUs: number): Range {
  const target = Math.max(bounds.start_us, Math.min(bounds.end_us - 1, atUs));
  const start = target - (target - bounds.start_us) % durationUs;
  return { start_us: start, end_us: Math.min(start + durationUs, bounds.end_us) };
}

/** Choose a playable target across an exclusive binding edge, skipping empty intervals. */
export function acrossBinding(binding: Range, coverage: readonly Range[], direction: Direction): number | undefined {
  if (direction === 'forward') {
    const next = coverage.find((item) => item.end_us > binding.end_us);
    if (next) return Math.max(binding.end_us, next.start_us);
  } else {
    const prior = coverage.findLast((item) => item.start_us < binding.start_us);
    if (prior) return Math.min(binding.start_us, prior.end_us) - 1;
  }
}
