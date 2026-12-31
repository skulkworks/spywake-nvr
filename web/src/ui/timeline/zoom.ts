import { clamp, DAY_US, HOUR_US, MIN_US } from './units';

export const SPAN_MIN_US = 5 * MIN_US;
export const SPAN_MAX_US = DAY_US;
export const DEFAULT_SPAN_US = HOUR_US;
export const ZOOM_STEP_FACTOR = 1.6;
export const WHEEL_ZOOM_SENSITIVITY = 0.0025;
export const WHEEL_PINCH_SENSITIVITY = 0.01;
export const PINCH_MIN_DIST_PX = 20;

const SPAN_LOG_RATIO = Math.log(SPAN_MAX_US / SPAN_MIN_US);

export function clampSpanUs(spanUs: number): number {
  return clamp(spanUs, SPAN_MIN_US, SPAN_MAX_US);
}

/** Maps a normalized slider position in [0, 1] logarithmically to a span in [5 min, 24 h]. */
export function sliderPositionToSpanUs(position: number): number {
  const p = clamp(position, 0, 1);
  if (p === 0) return SPAN_MIN_US;
  if (p === 1) return SPAN_MAX_US;
  return clampSpanUs(Math.round(SPAN_MIN_US * Math.pow(SPAN_MAX_US / SPAN_MIN_US, p)));
}

/** Maps a span in [5 min, 24 h] logarithmically to a normalized slider position in [0, 1]. */
export function spanUsToSliderPosition(spanUs: number): number {
  const s = clampSpanUs(spanUs);
  if (s === SPAN_MIN_US) return 0;
  if (s === SPAN_MAX_US) return 1;
  return Math.log(s / SPAN_MIN_US) / SPAN_LOG_RATIO;
}

export function zoomOutSpanUs(spanUs: number): number {
  return clampSpanUs(Math.round(clampSpanUs(spanUs) * ZOOM_STEP_FACTOR));
}

export function zoomInSpanUs(spanUs: number): number {
  return clampSpanUs(Math.round(clampSpanUs(spanUs) / ZOOM_STEP_FACTOR));
}

export function resetZoomSpanUs(): number {
  return DEFAULT_SPAN_US;
}

/**
 * Friendly span label rounded to whole minutes (e.g. "5 min", "1 h", "1 h 30 min", "24 h").
 */
export function formatSpanLabel(spanUs: number): string {
  const clamped = clampSpanUs(spanUs);
  const minutes = Math.round(clamped / MIN_US);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  const rem = minutes % 60;
  return rem > 0 ? `${hours} h ${rem} min` : `${hours} h`;
}

export function zoomSpanByWheel(spanUs: number, deltaY: number, ctrlKey = false): number {
  const current = clampSpanUs(spanUs);
  const sensitivity = ctrlKey ? WHEEL_PINCH_SENSITIVITY : WHEEL_ZOOM_SENSITIVITY;
  return clampSpanUs(Math.round(current * Math.exp(deltaY * sensitivity)));
}

/**
 * The span after a pinch from `initialDistPx` to `currentDistPx` between the fingers. Both distances have the same
 * floor (PINCH_MIN_DIST_PX), so fingers that land close together do not jump the span on their first move.
 */
export function zoomSpanByPinch(
  initialSpanUs: number,
  initialDistPx: number,
  currentDistPx: number,
): number {
  const safeInitial = Math.max(PINCH_MIN_DIST_PX, Math.abs(initialDistPx));
  const safeCurrent = Math.max(PINCH_MIN_DIST_PX, Math.abs(currentDistPx));
  return clampSpanUs(Math.round(clampSpanUs(initialSpanUs) * (safeInitial / safeCurrent)));
}

/** A horizontal wheel or trackpad swipe commits this long after its last movement ("Dragging"). */
export const WHEEL_PAN_COMMIT_DELAY_MS = 350;
/** A wheel that counts in lines (WheelEvent.DOM_DELTA_LINE, Firefox's mouse wheel) moves this many pixels a line. */
export const WHEEL_LINE_PX = 16;

/**
 * A wheel delta in pixels. `deltaMode` is the WheelEvent's: 0 pixels, 1 lines (WHEEL_LINE_PX each), 2 pages (the
 * track's width each).
 */
export function wheelDeltaPx(delta: number, deltaMode: number, pagePx: number): number {
  if (deltaMode === 1) return delta * WHEEL_LINE_PX;
  if (deltaMode === 2) return delta * pagePx;
  return delta;
}

export type WheelIntent = { readonly kind: 'zoom'; readonly deltaPx: number } | { readonly kind: 'pan'; readonly deltaPx: number };

/**
 * What a wheel movement over the track does (from prototype timeline.js): mostly vertical zooms by its vertical
 * delta; mostly horizontal, or any movement with Shift held, pans by its horizontal delta (by the vertical one when a
 * Shift wheel has no horizontal part). Deltas are in pixels.
 */
export function wheelIntent(deltaX: number, deltaY: number, shiftKey = false): WheelIntent {
  if (Math.abs(deltaX) > Math.abs(deltaY) || shiftKey) {
    return { kind: 'pan', deltaPx: shiftKey && deltaX === 0 ? deltaY : deltaX };
  }
  return { kind: 'zoom', deltaPx: deltaY };
}
