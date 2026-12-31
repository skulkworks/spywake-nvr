import { clampTimeToBounds, type TimeBounds } from './jumps';

/** Exponential friction per millisecond during a track fling. */
export const FLING_FRICTION_PER_MS = 0.994;
/** Minimum pointer release speed (px/ms) to initiate a fling (from prototype timeline.js). */
export const FLING_MIN_START_SPEED_PX_PER_MS = 0.5;
/** Stopping speed threshold (px/ms) for terminating a glide animation (from prototype timeline.js). */
export const FLING_STOP_SPEED_PX_PER_MS = 0.02;

/** Release speed is measured over the last six pointer positions of a drag (from prototype timeline.js). */
export const FLING_VELOCITY_SAMPLES = 6;
/** A release more than 80 ms after the last movement has no speed: the pointer had stopped (from prototype timeline.js). */
export const FLING_RELEASE_MAX_IDLE_MS = 80;

/** A pointer position during a drag: x in CSS pixels along the track, t in milliseconds. */
export interface PointerSample {
  readonly x: number;
  readonly t: number;
}

/**
 * The pointer's speed at release in px/ms (positive to the right), from the last FLING_VELOCITY_SAMPLES positions of
 * the drag: the distance from the first of them to the last over the time between them (at least 1 ms). Zero when
 * there are fewer than two positions or the release came more than FLING_RELEASE_MAX_IDLE_MS after the last one.
 */
export function releaseVelocityPxPerMs(samples: readonly PointerSample[], releaseMs: number): number {
  if (samples.length < 2) return 0;
  const recent = samples.slice(-FLING_VELOCITY_SAMPLES);
  const a = recent[0];
  const b = recent[recent.length - 1];
  if (releaseMs - b.t > FLING_RELEASE_MAX_IDLE_MS) return 0;
  return (b.x - a.x) / Math.max(1, b.t - a.t);
}

const LN_FRICTION = Math.log(FLING_FRICTION_PER_MS);

export interface FlingState {
  readonly active: boolean;
  readonly startUs: number;
  readonly velocityUsPerMs: number;
  readonly restTimeUs: number;
  readonly durationMs: number;
}

function applyBounds(timeUs: number, bounds?: TimeBounds): number {
  return bounds ? clampTimeToBounds(timeUs, bounds) : Math.round(timeUs);
}

/**
 * Exact continuous position along the glide at elapsedMs:
 *   p(t) = p0 + v0 * (0.994^t - 1) / ln(0.994)
 */
export function flingPositionAt(
  startUs: number,
  initialVelocityUsPerMs: number,
  elapsedMs: number,
  bounds?: TimeBounds,
): number {
  const t = Math.max(0, elapsedMs);
  if (t === 0 || initialVelocityUsPerMs === 0) {
    return applyBounds(startUs, bounds);
  }
  const offsetUs = (initialVelocityUsPerMs * (Math.pow(FLING_FRICTION_PER_MS, t) - 1)) / LN_FRICTION;
  return applyBounds(startUs + offsetUs, bounds);
}

/** Time in milliseconds until |v(t)| decays down to stopSpeedUsPerMs. */
export function flingDurationMs(
  initialVelocityUsPerMs: number,
  stopSpeedUsPerMs: number,
): number {
  const speed = Math.abs(initialVelocityUsPerMs);
  if (speed <= stopSpeedUsPerMs || stopSpeedUsPerMs <= 0) return 0;
  return Math.log(stopSpeedUsPerMs / speed) / LN_FRICTION;
}

/**
 * Builds a fling from a fixed-model pointer release velocity (px/ms).
 * Dragging right (positive px/ms) slides the track right, so time moves backward (negative µs/ms).
 */
export function flingFromPointerVelocity(
  startUs: number,
  pointerPxPerMs: number,
  spanUs: number,
  widthPx: number,
  bounds?: TimeBounds,
): FlingState {
  const safeWidth = Math.max(1, widthPx);
  const active = Math.abs(pointerPxPerMs) > FLING_MIN_START_SPEED_PX_PER_MS;
  if (!active) {
    const clamped = applyBounds(startUs, bounds);
    return {
      active: false,
      startUs: clamped,
      velocityUsPerMs: 0,
      restTimeUs: clamped,
      durationMs: 0,
    };
  }

  const velocityUsPerMs = (-pointerPxPerMs / safeWidth) * spanUs;
  const stopSpeedUsPerMs = (FLING_STOP_SPEED_PX_PER_MS / safeWidth) * spanUs;
  const durationMs = flingDurationMs(velocityUsPerMs, stopSpeedUsPerMs);
  return {
    active: true,
    startUs: Math.round(startUs),
    velocityUsPerMs,
    restTimeUs: flingPositionAt(startUs, velocityUsPerMs, durationMs, bounds),
    durationMs,
  };
}
