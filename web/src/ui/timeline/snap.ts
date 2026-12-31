import { isPlainMotion, type TimelineEvent } from './events';
import { timelineSizes, type PointerKind } from './sizes';
import { MS_US } from './units';
import type { TimelineView } from './view';

/** Live snap on release: 2% of the view, at least 16 px or 1.5 s. */
export const LIVE_SNAP_VIEW_FRACTION = 0.02;
export const LIVE_SNAP_MIN_PX = 16;
export const LIVE_SNAP_MIN_US = 1_500 * MS_US;

export type SnapTarget =
  | { readonly kind: 'event'; readonly timeUs: number; readonly event: TimelineEvent }
  | { readonly kind: 'footage'; readonly timeUs: number };

export interface DragSnapInput {
  readonly timeUs: number;
  readonly view: TimelineView;
  readonly pointer: PointerKind;
  readonly altKey?: boolean;
  readonly events?: readonly TimelineEvent[];
  readonly footageStartsUs?: readonly number[];
}

export interface DragSnapResult {
  readonly timeUs: number;
  readonly snapped: boolean;
  readonly target: SnapTarget | null;
}

/** The snap distance in time: the pointer's snap distance (10 px mouse, 16 px touch) at the view's scale. */
export function snapToleranceUs(view: TimelineView, pointer: PointerKind): number {
  return (timelineSizes(pointer).snapDistance / Math.max(1, view.widthPx)) * view.spanUs;
}

/**
 * Snaps a dragged playhead time to event starts (non-motion) and footage starts
 * within the pointer's snap distance (10 px mouse, 16 px touch). Disabled while Alt is held.
 */
export function snapDragTime(input: DragSnapInput): DragSnapResult {
  const inputTimeUs = Math.round(input.timeUs);
  if (input.altKey) {
    return { timeUs: inputTimeUs, snapped: false, target: null };
  }

  const tolUs = snapToleranceUs(input.view, input.pointer);

  let best: SnapTarget | null = null;
  let bestDist = Infinity;

  if (input.events) {
    for (const event of input.events) {
      if (isPlainMotion(event)) continue;
      const startUs = Math.round(event.startUs);
      const dist = Math.abs(startUs - inputTimeUs);
      if (dist <= tolUs && dist < bestDist) {
        best = { kind: 'event', timeUs: startUs, event };
        bestDist = dist;
      }
    }
  }

  if (input.footageStartsUs) {
    for (const rawStartUs of input.footageStartsUs) {
      const startUs = Math.round(rawStartUs);
      const dist = Math.abs(startUs - inputTimeUs);
      // Strict `<` keeps an event start ahead of a footage start on an exact distance tie.
      if (dist <= tolUs && dist < bestDist) {
        best = { kind: 'footage', timeUs: startUs };
        bestDist = dist;
      }
    }
  }

  if (!best) {
    return { timeUs: inputTimeUs, snapped: false, target: null };
  }
  return { timeUs: best.timeUs, snapped: true, target: best };
}

/**
 * Live snap threshold on release: max(2% of view, 16 px in view, 1.5 s).
 */
export function liveSnapDistanceUs(spanUs: number, widthPx: number): number {
  const byView = Math.max(0, spanUs) * LIVE_SNAP_VIEW_FRACTION;
  const byPx = widthPx > 0 ? (LIVE_SNAP_MIN_PX / widthPx) * Math.max(0, spanUs) : 0;
  return Math.max(byView, byPx, LIVE_SNAP_MIN_US);
}

/**
 * Returns true when releasing at timeUs is within the live snap distance of nowUs (or past nowUs).
 */
export function shouldSnapToLive(
  timeUs: number,
  nowUs: number,
  spanUs: number,
  widthPx: number,
): boolean {
  return nowUs - timeUs <= liveSnapDistanceUs(spanUs, widthPx);
}
