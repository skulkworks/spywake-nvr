/**
 * Deciding when the track must be drawn again. The track draws only when something changed: any input other than
 * time, or, while time moves, when its picture would move by half a device pixel or more, or a word or number on it
 * that depends on now would change.
 */
import { formatDuration } from './timezone';

/** Half a device pixel: the smallest movement worth a new picture. */
export const REDRAW_SHIFT_DEVICE_PX = 0.5;

/** The time-dependent part of what a picture was drawn from. */
export interface DrawnTime {
  readonly startUs: number;
  readonly spanUs: number;
  readonly widthPx: number;
  readonly playheadUs: number;
  readonly nowUs: number;
  /**
   * The local day now was in when the picture was drawn, as [start, end). The picture names days relative to now
   * ("Loading today…", "yesterday"), so it is out of date once now leaves that day. Only a drawn picture carries it.
   */
  readonly nowDay?: { readonly startUs: number; readonly endUs: number };
  /** The start of a gap on the drawn picture that runs up to now, whose label gives its length; null when none. */
  readonly nowGapStartUs?: number | null;
}

/** Where now stands on the picture: its offset from the view's start, held to the view at either end. */
function nowOnView(t: DrawnTime): number {
  return Math.min(Math.max(t.nowUs - t.startUs, 0), t.spanUs);
}

/**
 * How far, in device pixels, the picture for `next` would differ from the one drawn for `drawn`. Everything tied to a
 * time moves with the view's start; the playhead and the edge of now (the future, the newest footage) can also move
 * on their own. Now off the picture, before or after it, draws nothing there, so its moves count only while it is on
 * the picture or as it comes on or goes off. A different span or width changes the whole picture and gives Infinity,
 * and so does now leaving the drawn picture's local day or changing the length shown on a gap that runs up to it.
 */
export function pictureShiftDevicePx(drawn: DrawnTime, next: DrawnTime, dpr: number): number {
  if (drawn.spanUs !== next.spanUs || drawn.widthPx !== next.widthPx) return Infinity;
  if (drawn.nowDay && (next.nowUs < drawn.nowDay.startUs || next.nowUs >= drawn.nowDay.endUs)) return Infinity;
  const gap = drawn.nowGapStartUs;
  if (gap != null && formatDuration(next.nowUs - gap) !== formatDuration(drawn.nowUs - gap)) return Infinity;
  const devicePxPerUs = (next.widthPx * dpr) / next.spanUs;
  const view = Math.abs(next.startUs - drawn.startUs);
  const playhead = Math.abs(next.playheadUs - next.startUs - (drawn.playheadUs - drawn.startUs));
  const now = Math.abs(nowOnView(next) - nowOnView(drawn));
  return Math.max(view, playhead, now) * devicePxPerUs;
}

/** Whether a picture drawn for `drawn` is out of date at `next`. */
export function redrawDue(drawn: DrawnTime | null, next: DrawnTime, dpr: number): boolean {
  return drawn === null || pictureShiftDevicePx(drawn, next, dpr) >= REDRAW_SHIFT_DEVICE_PX;
}

/**
 * Milliseconds until a picture moving at `rate` (microseconds of timeline per microsecond of real time: 1 while live
 * or playing at 1×) moves by half a device pixel. A clock that drives the track can sleep this long between updates.
 * Infinity when nothing moves.
 */
export function motionWakeDelayMs(spanUs: number, widthPx: number, dpr: number, rate = 1): number {
  if (rate <= 0 || widthPx <= 0 || dpr <= 0) return Infinity;
  const usPerDevicePx = spanUs / (widthPx * dpr);
  return (REDRAW_SHIFT_DEVICE_PX * usPerDevicePx) / rate / 1_000;
}

/**
 * Whether the hover hairline drawn at `drawnX` is out of date for a mouse now at `nextX` (null for none): it appears,
 * it goes, or it has moved by half a device pixel or more.
 */
export function hoverRedrawDue(drawnX: number | null, nextX: number | null, dpr: number): boolean {
  if (drawnX === null || nextX === null) return drawnX !== nextX;
  return Math.abs(nextX - drawnX) * dpr >= REDRAW_SHIFT_DEVICE_PX;
}

/** Hatch phase in CSS pixels at `nowMs`, moving `speedPxPerS` and repeating every `periodPx`. */
export function hatchPhasePx(nowMs: number, speedPxPerS: number, periodPx: number): number {
  if (periodPx <= 0) return 0;
  const p = ((nowMs / 1_000) * speedPxPerS) % periodPx;
  return p < 0 ? p + periodPx : p;
}

/** Whether the hatch has moved half a device pixel or more since it was drawn at `drawnPx` (wrapping at `periodPx`). */
export function hatchRedrawDue(drawnPx: number, nextPx: number, periodPx: number, dpr: number): boolean {
  const d = Math.abs(nextPx - drawnPx) % periodPx;
  return Math.min(d, periodPx - d) * dpr >= REDRAW_SHIFT_DEVICE_PX;
}

/**
 * What a draw of the track did: built the scene from the coverage and events and painted it (`scene`),
 * painted again the scene it already had with only the hover hairline or the loading hatch moved (`repaint`),
 * or updated only the pulsing right edge of active event marks from the cached base layer (`pulse`).
 */
export type TrackDrawKind = 'scene' | 'repaint' | 'pulse';

/** Minimum, maximum and reduced-motion steady alpha for an active event's pulsing right edge. */
export const PULSE_MIN_ALPHA = 0.35;
export const PULSE_MAX_ALPHA = 0.9;
export const PULSE_STEADY_ALPHA = 0.75;
/** Quantization levels for the pulse wave, capping pulse repaints to ~34/s at a 1400 ms cycle. */
export const PULSE_STEPS = 24;

/**
 * Opacity of the active event pulse at `nowMs` for a cycle of `periodMs` milliseconds.
 * Under `prefers-reduced-motion` (`periodMs <= 0`), returns a steady visible highlight.
 */
export function pulseAlphaAt(nowMs: number, periodMs: number): number {
  if (periodMs <= 0) return PULSE_STEADY_ALPHA;
  const phase = (((nowMs % periodMs) + periodMs) % periodMs) / periodMs;
  const wave = 0.5 + 0.5 * Math.sin(phase * Math.PI * 2);
  const quantized = Math.round(wave * PULSE_STEPS) / PULSE_STEPS;
  return PULSE_MIN_ALPHA + (PULSE_MAX_ALPHA - PULSE_MIN_ALPHA) * quantized;
}

/** Whether the active event pulse needs a strip repaint for `nextAlpha`. */
export function pulseRedrawDue(drawnAlpha: number | null, nextAlpha: number): boolean {
  return drawnAlpha === null || Math.abs(nextAlpha - drawnAlpha) >= 1e-6;
}
