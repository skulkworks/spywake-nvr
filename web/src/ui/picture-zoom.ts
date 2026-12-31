// Zooming into the camera picture, as plain functions. A zoom is a level from 1× up and the part
// of the picture shown, kept as fractions of the picture: the left and top edges of that part, whose width and height
// are both 1 / level. The part keeps the camera's proportions, because it is drawn into the picture's own box (which
// has them), so a fraction across is as long on the screen, in the box, as the same fraction down. Points on the screen
// are given as fractions of that box too (0 at its left or top edge, 1 at its right or bottom).

/** A level and the left and top edges of the part shown, as fractions of the picture. */
export type Zoom = { readonly level: number; readonly x: number; readonly y: number };

/** The part of the picture shown, as fractions of the picture: what the media worker draws into the canvas. */
export type { PictureView } from '../lib/sw/decoder';
import type { PictureView } from '../lib/sw/decoder';

/** A point as fractions of the picture's box. */
export type BoxPoint = { readonly x: number; readonly y: number };

/**
 * The area the picture is in, as fractions of the picture's box at 1×: less than 1 along the side Fill crops (centred; the
 * box is always the whole picture's, and what is outside its area is clipped), and more than 1 where there is room beside
 * a picture shown whole, which a zoomed picture grows into.
 */
export type PicturePart = { readonly w: number; readonly h: number };
const WHOLE: PicturePart = { w: 1, h: 1 };

/** How much of the area the picture takes at a level, as fractions of its box: it grows until it fills the area. */
export const takenAt = ({ w, h }: PicturePart, level: number): PicturePart => ({ w: Math.min(w, Math.max(1, level)), h: Math.min(h, Math.max(1, level)) });

/** The whole picture. */
export const UNZOOMED: Zoom = { level: 1, x: 0, y: 0 };

/**
 * The largest zoom, for every camera and window, as in the Mac app. Until 26 December 2026 it stopped where one pixel of
 * the stream covered four of the screen's, about 6× for an HD camera, and a small selection was not filled.
 */
export const MAX_LEVEL = 16;
/** Levels this close to 1 are 1. */
const ONE = 1 + 1e-3;

/** Whether the zoom shows a part of the picture rather than the whole of it. */
export function isZoomed(zoom: Zoom): boolean {
  return zoom.level > ONE;
}

const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

/**
 * The zoom kept inside its limits: a level from 1 to `max`, and a part that never reaches past the picture's edges.
 * A level that is 1, or not a number, is the picture as it fits, centred. Where `part` crops it, a zoomed picture moves
 * as far as the edges that were cut off, which come within reach evenly from 1×: all of the way by 2×, however
 * much is cut off, and sooner where it is less (1.5× for a quarter).
 */
export function clampZoom(zoom: Zoom, max: number, part = WHOLE): Zoom {
  const level = clamp(Number.isFinite(zoom.level) ? zoom.level : 1, 1, Math.max(1, max));
  if (level <= ONE) return UNZOOMED;
  const within = (at: number, side: number) => {
    const room = Math.min(1 - side / level, level - 1);
    const low = (1 - 1 / level - room) / 2;
    return clamp(Number.isFinite(at) ? at : 0, low, low + room);
  };
  const taken = takenAt(part, level);
  const x = within(zoom.x, taken.w), y = within(zoom.y, taken.h);
  return zoom.level === level && zoom.x === x && zoom.y === y ? zoom : { level, x, y };
}

/**
 * The part of the picture shown, for the media worker; null for the whole picture. `part` is what the canvas covers of
 * the picture's box: less than all of it where Fill crops, more where the zoomed picture has grown past it. The part
 * drawn is the same share of what the zoom shows.
 */
export function viewOf(zoom: Zoom, part: PictureView | null = null): PictureView | null {
  if (!isZoomed(zoom)) return part;
  const { x, y, w, h } = part ?? { x: 0, y: 0, w: 1, h: 1 };
  return { x: zoom.x + x / zoom.level, y: zoom.y + y / zoom.level, w: w / zoom.level, h: h / zoom.level };
}

/** The point of the picture (as fractions of it) under a point of the box. */
export function pictureAt(zoom: Zoom, at: BoxPoint): BoxPoint {
  return { x: zoom.x + at.x / zoom.level, y: zoom.y + at.y / zoom.level };
}

/**
 * Zoomed by `factor` (above 1 in, below 1 out) around a point of the box: the point of the picture under it stays
 * under it, unless an edge or a limit stops it.
 */
export function zoomAround(zoom: Zoom, factor: number, at: BoxPoint, max: number, part = WHOLE): Zoom {
  if (!(factor > 0) || !Number.isFinite(factor)) return zoom;
  const level = clamp(zoom.level * factor, 1, Math.max(1, max));
  const under = pictureAt(zoom, at);
  return clampZoom({ level, x: under.x - at.x / level, y: under.y - at.y / level }, max, part);
}

/**
 * Two fingers: the zoom at the start of the pinch scaled by `scale` (the fingers' distance now over at the start),
 * with the point of the picture that was between them at the start (`from`) now between them where they are (`to`).
 */
export function pinchZoom(start: Zoom, scale: number, from: BoxPoint, to: BoxPoint, max: number, part = WHOLE): Zoom {
  if (!(scale > 0) || !Number.isFinite(scale)) return start;
  const level = clamp(start.level * scale, 1, Math.max(1, max));
  const under = pictureAt(start, from);
  return clampZoom({ level, x: under.x - to.x / level, y: under.y - to.y / level }, max, part);
}

/**
 * Moved by hand: the picture follows a pointer that moved `dx`, `dy` (fractions of the box), so the part shown moves
 * the other way. Stops at the edges; does nothing at 1×.
 */
export function dragBy(zoom: Zoom, dx: number, dy: number, max: number, part = WHOLE): Zoom {
  if (!isZoomed(zoom)) return zoom;
  return clampZoom({ level: zoom.level, x: zoom.x - dx / zoom.level, y: zoom.y - dy / zoom.level }, max, part);
}

/**
 * Moved by the wheel or a two-finger scroll of `dx`, `dy` CSS pixels on a box `width × height`: as a page larger than
 * its window scrolls, the part shown moves with the scroll. Stops at the edges; does nothing at 1×.
 */
export function scrollBy(zoom: Zoom, dx: number, dy: number, width: number, height: number, max: number, part = WHOLE): Zoom {
  if (!isZoomed(zoom) || !(width > 0) || !(height > 0)) return zoom;
  return dragBy(zoom, -dx / width, -dy / height, max, part);
}

/** A selection as fractions of the box: two corners, in any order. */
export type BoxRect = { readonly x0: number; readonly y0: number; readonly x1: number; readonly y1: number };

/**
 * The zoom that makes a selection (fractions of the box, drawn over the zoom shown) fill the area: widened on its
 * shorter side to the area's proportions around its own centre, moved inward where that reaches past an edge, and
 * no further in than `max` (then centred on the selection's centre). A selection of no size changes nothing.
 */
export function zoomToSelection(zoom: Zoom, selection: BoxRect, max: number, part = WHOLE): Zoom {
  const taken = takenAt(part, zoom.level), sideways = Math.max(0, taken.w - 1) / 2, upright = Math.max(0, taken.h - 1) / 2;
  const across = (at: number) => clamp(at, -sideways, 1 + sideways), down = (at: number) => clamp(at, -upright, 1 + upright);
  const left = across(Math.min(selection.x0, selection.x1)), right = across(Math.max(selection.x0, selection.x1));
  const top = down(Math.min(selection.y0, selection.y1)), bottom = down(Math.max(selection.y0, selection.y1));
  const side = Math.max((right - left) / part.w, (bottom - top) / part.h);
  if (!(side > 0)) return zoom;
  const level = clamp(zoom.level / side, 1, Math.max(1, max));
  const centre = pictureAt(zoom, { x: (left + right) / 2, y: (top + bottom) / 2 });
  const half = 1 / (2 * level);
  return clampZoom({ level, x: centre.x - half, y: centre.y - half }, max, part);
}

/**
 * What a ⌘ scroll over a camera's grid tile opens it on: the point of the whole picture that was under the pointer (as
 * fractions of it), the pointer in CSS pixels of the window, and how far in.
 */
export type ZoomPoint = { readonly level: number; readonly point: BoxPoint; readonly x: number; readonly y: number };

/** What the camera screen can be asked to show. */
export type ZoomAsked = Zoom | BoxRect | ZoomPoint;

/**
 * The zoom to `level` with the point of the picture `point` at `at` in the box, or as near it as the edges allow: nearer
 * the further in.
 */
export function zoomToPoint(level: number, point: BoxPoint, at: BoxPoint, max: number, part = WHOLE): Zoom {
  return pinchZoom(UNZOOMED, level, point, at, max, part);
}

/**
 * The zoom shown for what the camera screen is asked to show: a zoom inside its limits, or, for the part of the whole
 * picture selected on the camera's grid tile, or the point scrolled on there, the zoom to it, which follows the screen's
 * own size and fit until a hand changes it. `at` is where the pointer of that scroll is in the box, once it is known.
 */
export function zoomShown(asked: ZoomAsked, max: number, part = WHOLE, at?: BoxPoint | null): Zoom {
  if ('point' in asked) return zoomToPoint(asked.level, asked.point, at ?? asked.point, max, part);
  return 'level' in asked ? clampZoom(asked, max, part) : zoomToSelection(UNZOOMED, asked, max, part);
}

/** The selection as drawn, in CSS pixels of the box: its corners kept inside the box. */
export type Selection = { readonly left: number; readonly top: number; readonly width: number; readonly height: number };

/**
 * A mouse or pen press moves further than this from where it went down, in CSS pixels in a straight line, before it
 * draws a selection (`--sw-zoom-select-start`); one that never goes further is a tap (the screen's `TapWatch` is given
 * the same distance), so every press is one or the other, or a selection dragged back within it (nothing).
 */
export const SELECT_START_PX = 12;

/**
 * The selection from the press at `start` to the pointer at `now`, both in CSS pixels from the box's top left, kept
 * inside `part`, what shows of a box `width × height` at the zoom shown; null while the pointer is within `SELECT_START_PX` of the press.
 */
export function selectionBetween(start: BoxPoint, now: BoxPoint, width: number, height: number, part = WHOLE): Selection | null {
  if (Math.hypot(now.x - start.x, now.y - start.y) <= SELECT_START_PX) return null;
  const inside = (at: number, length: number, side: number) => clamp(at, length * (1 - side) / 2, length * (1 + side) / 2);
  const x0 = inside(start.x, width, part.w), x1 = inside(now.x, width, part.w);
  const y0 = inside(start.y, height, part.h), y1 = inside(now.y, height, part.h);
  return { left: Math.min(x0, x1), top: Math.min(y0, y1), width: Math.abs(x1 - x0), height: Math.abs(y1 - y0) };
}

/** A wheel's movement in CSS pixels, from its delta and `deltaMode` (0 pixels, 1 lines, 2 pages). */
export function wheelPixels(delta: number, mode: number, pageSize = 800): number {
  if (!Number.isFinite(delta)) return 0;
  return mode === 1 ? delta * 40 : mode === 2 ? delta * pageSize : delta;
}

/**
 * How much one wheel event zooms, from its upward movement in CSS pixels (negative `dy` zooms in). A trackpad pinch
 * and a two-finger scroll send many small movements, a mouse wheel a few large ones: small movements count for more
 * per pixel, so both take about the same hand movement for the same zoom. The zoom grows steadily with the movement
 * and less per pixel the larger it is (the level's logarithm by 0.1 × ln(1 + |dy| / 10): about 1 % a pixel for small
 * movements, 1.27× for a mouse's 100 px notch), never by a step, and one event never more than doubles or halves it.
 */
export function wheelFactor(dy: number): number {
  if (!Number.isFinite(dy) || dy === 0) return 1;
  return clamp(Math.exp(-Math.sign(dy) * 0.1 * Math.log1p(Math.abs(dy) / 10)), 0.5, 2);
}

/** What ⌘↑ and ⌘↓ (Ctrl off a Mac) zoom by: one mouse wheel notch of 100 px. */
export const KEY_ZOOM_STEP = wheelFactor(-100);

/**
 * The level as the chip shows it: one decimal below 10× ("3.2×"), whole above ("12×"); just above 1×, two decimals
 * rounded up ("1.04×"), so a zoomed picture never says "1.0×".
 */
export function levelLabel(level: number): string {
  if (level > 1 && level < 1.095) return `${(Math.ceil(level * 100 - 1e-9) / 100).toFixed(2)}×`;
  const rounded = level < 9.95 ? Math.round(level * 10) / 10 : Math.round(level);
  return `${Number.isInteger(rounded) && rounded < 10 ? rounded.toFixed(1) : rounded}×`;
}

/** What the live region says once a zoom settles: said again only when the words change (a new level, a reset). */
export function zoomAnnouncement(zoom: Zoom): string {
  return isZoomed(zoom) ? `Zoomed to ${levelLabel(zoom.level)}` : 'Zoom reset';
}

/**
 * The live region's words for the zoom: going into a zoom ("Zoomed in") and out of it ("Zoom reset")
 * as each zoom is shown, however quickly one follows the other, and the level once the zoom settles, each only when
 * it is not what was said last.
 */
export class ZoomAnnouncer {
  private zoomed: boolean;
  private said: string;

  constructor(zoom: Zoom) {
    this.zoomed = isZoomed(zoom);
    this.said = zoomAnnouncement(zoom);
  }

  /** A zoom shown: the words to say now, when it goes into a zoom or out of one, else null. */
  shown(zoom: Zoom): string | null {
    const zoomed = isZoomed(zoom);
    if (zoomed === this.zoomed) return null;
    this.zoomed = zoomed;
    this.said = zoomed ? 'Zoomed in' : 'Zoom reset';
    return this.said;
  }

  /** The zoom settled: its level, or the reset, when that is not what was said last, else null. */
  settled(zoom: Zoom): string | null {
    this.zoomed = isZoomed(zoom);
    const words = zoomAnnouncement(zoom);
    if (words === this.said) return null;
    this.said = words;
    return words;
  }
}

/** The level a double-tap or double-click at 1× zooms to. */
export const DOUBLE_TAP_LEVEL = 2.5;

/**
 * What a double-tap or double-click at a point of the box does: zoomed, back to the whole picture; at 1×,
 * `DOUBLE_TAP_LEVEL` centred on that point, kept inside the picture's edges and the largest level.
 */
export function doubleTapZoom(zoom: Zoom, at: BoxPoint, max: number, part = WHOLE): Zoom {
  if (isZoomed(zoom)) return UNZOOMED;
  const level = Math.min(DOUBLE_TAP_LEVEL, Math.max(1, max));
  const under = pictureAt(zoom, at);
  return clampZoom({ level, x: under.x - 1 / (2 * level), y: under.y - 1 / (2 * level) }, max, part);
}

/**
 * Whether a double-tap or double-click on the picture zooms (in at 1×, back out while zoomed). Off since the owner's
 * decision of 16 December: taps and clicks on the picture act at once, with no wait for a second one. Set it to true to
 * bring back double-tap and double-click zoom and the `DOUBLE_TAP_MS` wait before a tap acts; nothing else changes.
 */
export const DOUBLE_TAP_ZOOM: boolean = false;

/** A double-tap: a second tap within this long of the first... */
export const DOUBLE_TAP_MS = 250;
/** ...and this close, in CSS pixels. */
export const DOUBLE_TAP_PX = 24;

type TapAt = { readonly x: number; readonly y: number; readonly t: number };

/**
 * Taps on the picture: each waits `DOUBLE_TAP_MS` before it acts, and a second tap within that time
 * and `DOUBLE_TAP_PX` of a waiting one is a double tap (the waiting one does not act). A second tap later or further
 * away is a tap of its own: the first still acts at its time, and the second waits as any tap does.
 */
export class ZoomTaps {
  private waitingTaps: (TapAt & { cancel: () => void })[] = [];

  /** `after` runs `run` after `ms` and returns its cancel (the screen's clock). */
  constructor(private readonly after: (ms: number, run: () => void) => () => void) {}

  /** A tap at `at`: true when it is the second of a double tap, else false and `act` runs once it has waited. */
  tap(at: TapAt, act: () => void): boolean {
    for (let i = this.waitingTaps.length - 1; i >= 0; i--) {
      const first = this.waitingTaps[i];
      if (at.t - first.t <= DOUBLE_TAP_MS && Math.hypot(at.x - first.x, at.y - first.y) <= DOUBLE_TAP_PX) {
        this.waitingTaps.splice(i, 1);
        first.cancel();
        return true;
      }
    }
    const entry = { x: at.x, y: at.y, t: at.t, cancel: () => {} };
    entry.cancel = this.after(DOUBLE_TAP_MS, () => {
      this.waitingTaps = this.waitingTaps.filter((other) => other !== entry);
      act();
    });
    this.waitingTaps.push(entry);
    return false;
  }

  /** Some tap is waiting. */
  get waiting(): boolean {
    return this.waitingTaps.length > 0;
  }

  /** Every waiting tap is dropped (a hand on the picture, the screen closing). */
  cancel(): void {
    for (const entry of this.waitingTaps) entry.cancel();
    this.waitingTaps = [];
  }
}

/**
 * The zoom of the camera screen on show, in memory only and for one screen: it outlives the screen
 * being drawn again in place (a sign-in over it), and is forgotten when the view changes (`forgetZoom`). The grid
 * leaves the part selected on a tile, or the point scrolled on, here for the screen it opens.
 */
let kept: { readonly cameraId: string; readonly zoom: ZoomAsked } | null = null;
export function keptZoom(cameraId: string): ZoomAsked {
  return kept?.cameraId === cameraId ? kept.zoom : UNZOOMED;
}
export function keepZoom(cameraId: string, zoom: ZoomAsked) {
  kept = !('level' in zoom) || zoom.level > ONE ? { cameraId, zoom } : null;
}
export function forgetZoom() {
  kept = null;
}
