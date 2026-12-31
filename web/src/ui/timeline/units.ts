export const MS_US = 1_000;
export const SEC_US = 1_000_000;
export const MIN_US = 60 * SEC_US;
export const HOUR_US = 60 * MIN_US;
export const DAY_US = 24 * HOUR_US;

export function clamp(value: number, min: number, max: number): number {
  if (value < min) return min;
  if (value > max) return max;
  return value;
}
