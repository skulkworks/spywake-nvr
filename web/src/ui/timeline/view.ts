import { clamp } from './units';
import { clampSpanUs } from './zoom';

export type TrackModel = 'fixed' | 'moving';
export type TimelineLayout = 'wide' | 'narrow' | 'overlay';

/** Fixed model places the playhead three quarters along the track. */
export const FIXED_PLAYHEAD_FRACTION = 0.75;
/** The share of the span kept clear at each edge of the track when a row or a cluster is fitted into the view. */
export const TRACK_FIT_MARGIN = 0.05;
/** Moving model pans when the pointer comes within 36 px of either end. */
export const MOVING_EDGE_PAN_MARGIN_PX = 36;
/** Moving model live future margin at the right edge (from prototype timeline.js). */
export const MOVING_LIVE_FUTURE_FRACTION = 0.04;
/** Moving model max edge-pan speed as a fraction of span per millisecond (from prototype timeline.js). */
export const MOVING_EDGE_PAN_RATE_PER_MS = 0.0009;
/** Timeline layout breakpoint between wide and narrow. */
export const WIDE_LAYOUT_MIN_WIDTH_PX = 760;

export interface TimelineViewInput {
  readonly playheadUs: number;
  readonly spanUs: number;
  readonly widthPx: number;
  readonly model?: TrackModel;
  /** Moving model only: explicit right edge of the visible interval. */
  readonly viewEndUs?: number;
  /** Moving model default placement when viewEndUs is omitted: live leaves 4% future margin. */
  readonly live?: boolean;
}

export interface TimelineView {
  readonly model: TrackModel;
  readonly playheadUs: number;
  readonly spanUs: number;
  readonly widthPx: number;
  readonly startUs: number;
  readonly endUs: number;
}

export function createTimelineView(input: TimelineViewInput): TimelineView {
  const model: TrackModel = input.model ?? 'fixed';
  const playheadUs = Math.round(input.playheadUs);
  const spanUs = clampSpanUs(input.spanUs);
  const widthPx = Math.max(1, input.widthPx);

  if (model === 'fixed') {
    const startUs = playheadUs - spanUs * FIXED_PLAYHEAD_FRACTION;
    return {
      model,
      playheadUs,
      spanUs,
      widthPx,
      startUs,
      endUs: startUs + spanUs,
    };
  }

  const endUs =
    input.viewEndUs !== undefined
      ? input.viewEndUs
      : input.live
        ? playheadUs + spanUs * MOVING_LIVE_FUTURE_FRACTION
        : playheadUs + spanUs * (1 - FIXED_PLAYHEAD_FRACTION);
  return {
    model,
    playheadUs,
    spanUs,
    widthPx,
    startUs: endUs - spanUs,
    endUs,
  };
}

export function timeToX(view: TimelineView, timeUs: number): number {
  return ((timeUs - view.startUs) / view.spanUs) * view.widthPx;
}

export function xToTime(view: TimelineView, x: number): number {
  return Math.round(view.startUs + (x / view.widthPx) * view.spanUs);
}

export function playheadX(view: TimelineView): number {
  return timeToX(view, view.playheadUs);
}

/**
 * Zooms while keeping the playhead at its current horizontal position on the track.
 * In the fixed model, the playhead remains at 75% across the track.
 */
export function zoomViewAroundPlayhead(
  view: TimelineView,
  newSpanUs: number,
  nowUs?: number,
): TimelineView {
  const spanUs = clampSpanUs(newSpanUs);
  if (view.model === 'fixed') {
    return createTimelineView({
      model: 'fixed',
      playheadUs: view.playheadUs,
      spanUs,
      widthPx: view.widthPx,
    });
  }

  const frac = (view.playheadUs - view.startUs) / view.spanUs;
  let endUs = view.playheadUs + (1 - frac) * spanUs;
  if (nowUs !== undefined) {
    endUs = Math.min(endUs, nowUs + spanUs * MOVING_LIVE_FUTURE_FRACTION);
  }
  return createTimelineView({
    model: 'moving',
    playheadUs: view.playheadUs,
    spanUs,
    widthPx: view.widthPx,
    viewEndUs: endUs,
  });
}

/**
 * Zooms around a given track x coordinate (wheel, pinch).
 * - In the fixed model, the playhead's time is the picture's time, so zooming always keeps
 *   the playhead fixed (equivalent to zoomViewAroundPlayhead).
 * - In the moving model, the time under anchorX stays pinned at anchorX.
 */
export function zoomViewAroundX(
  view: TimelineView,
  newSpanUs: number,
  anchorX: number,
  nowUs?: number,
): TimelineView {
  if (view.model === 'fixed') {
    return zoomViewAroundPlayhead(view, newSpanUs, nowUs);
  }

  const spanUs = clampSpanUs(newSpanUs);
  const anchorUs = xToTime(view, anchorX);
  const frac = anchorX / view.widthPx;
  const startUs = anchorUs - frac * spanUs;
  let endUs = startUs + spanUs;

  if (nowUs !== undefined) {
    endUs = Math.min(endUs, nowUs + spanUs * MOVING_LIVE_FUTURE_FRACTION);
  }
  return createTimelineView({
    model: 'moving',
    playheadUs: view.playheadUs,
    spanUs,
    widthPx: view.widthPx,
    viewEndUs: endUs,
  });
}

/** In the fixed model, dragging right moves the track right and moves the playhead earlier in time. */
export function dragFixedPlayheadUs(
  startPlayheadUs: number,
  deltaXPx: number,
  spanUs: number,
  widthPx: number,
): number {
  const safeSpan = clampSpanUs(spanUs);
  const safeWidth = Math.max(1, widthPx);
  return Math.round(startPlayheadUs - (deltaXPx / safeWidth) * safeSpan);
}

/**
 * Normalized edge-pan factor in [-1, 1] for the moving playhead model.
 * Non-zero when pointer x is within 36 px of the left (negative) or right (positive) end.
 */
export function edgePanFactor(x: number, widthPx: number): number {
  const safeWidth = Math.max(1, widthPx);
  const margin = Math.min(MOVING_EDGE_PAN_MARGIN_PX, safeWidth / 2);
  if (x < margin) {
    return clamp(-(margin - x) / margin, -1, 0);
  }
  if (x > safeWidth - margin) {
    return clamp((x - (safeWidth - margin)) / margin, 0, 1);
  }
  return 0;
}

/**
 * The furthest back a moving-model view's right end may be panned: its left end at the oldest footage, or where it is
 * now when it already began before that. Null `earliestUs` (the oldest footage not known) leaves panning back free.
 */
function movingMinEndUs(view: TimelineView, earliestUs: number | null | undefined): number {
  return earliestUs === null || earliestUs === undefined ? -Infinity : Math.min(view.endUs, earliestUs + view.spanUs);
}

/**
 * Advances a moving-model view by one edge-pan step when pointerX is within 36 px of either end. With `nowUs` the
 * right end goes no further than the live future margin past now; with `earliestUs` the left end goes back no further
 * than the oldest footage.
 */
export function panMovingView(
  view: TimelineView,
  pointerX: number,
  dtMs: number,
  nowUs?: number,
  earliestUs?: number | null,
): TimelineView {
  const factor = edgePanFactor(pointerX, view.widthPx);
  const shiftUs = factor * view.spanUs * MOVING_EDGE_PAN_RATE_PER_MS * Math.max(0, dtMs);
  let nextEndUs = view.endUs + shiftUs;
  if (nowUs !== undefined && shiftUs > 0) {
    const maxEndUs = nowUs + view.spanUs * MOVING_LIVE_FUTURE_FRACTION;
    nextEndUs = Math.min(nextEndUs, maxEndUs);
  }
  if (shiftUs < 0) nextEndUs = Math.max(nextEndUs, movingMinEndUs(view, earliestUs));
  const shifted = createTimelineView({
    model: 'moving',
    playheadUs: view.playheadUs,
    spanUs: view.spanUs,
    widthPx: view.widthPx,
    viewEndUs: nextEndUs,
  });
  const clampedX = clamp(pointerX, 0, view.widthPx);
  return {
    ...shifted,
    playheadUs: xToTime(shifted, clampedX),
  };
}

/**
 * Moving model, a horizontal wheel or trackpad swipe: slides the view by `deltaPx` worth of time (positive is later)
 * and leaves the playhead's time alone, so it moves across the track with its time. With `nowUs`, the view's right end
 * goes no further than the live future margin past now (from prototype timeline.js); with `earliestUs`, its left end
 * goes back no further than the oldest footage.
 */
export function panMovingViewByPx(view: TimelineView, deltaPx: number, nowUs?: number, earliestUs?: number | null): TimelineView {
  let endUs = view.endUs + (deltaPx / view.widthPx) * view.spanUs;
  if (nowUs !== undefined) {
    endUs = Math.min(endUs, nowUs + view.spanUs * MOVING_LIVE_FUTURE_FRACTION);
  }
  if (deltaPx < 0) endUs = Math.max(endUs, movingMinEndUs(view, earliestUs));
  return createTimelineView({
    model: 'moving',
    playheadUs: view.playheadUs,
    spanUs: view.spanUs,
    widthPx: view.widthPx,
    viewEndUs: endUs,
  });
}

/** Picks layout from the timeline's own width and phone-landscape mode. */
export function timelineLayout(widthPx: number, isPhoneLandscape = false): TimelineLayout {
  if (isPhoneLandscape) return 'overlay';
  return widthPx >= WIDE_LAYOUT_MIN_WIDTH_PX ? 'wide' : 'narrow';
}
