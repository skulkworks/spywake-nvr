// ⌘ (or Ctrl) with the wheel over a grid tile opens its camera zoomed in on the point under the pointer, as in the Mac
// app (`GridTileScroll.swift`); a trackpad's pinch comes as a Ctrl wheel. No DOM here: the grid gives it every wheel
// event over it, and the camera screen asks `ScrollOn` whether a wheel event is still that same scroll.
import { wheelPixels, SELECT_START_PX, type ZoomPoint } from './picture-zoom';
import { partBox } from './tile-picture';
import type { TilePicture } from './tile-select';

/** How far in the camera opens. */
export const OPEN_LEVEL = 1.5;
/** This much scrolling up opens the camera, in CSS pixels: a mouse's slowest notch is 4. */
export const OPEN_SCROLL_PX = 3;
/** Wheel events further apart than this are two scrolls; the momentum after a scroll comes in every frame. */
export const SCROLL_PAUSE_MS = 250;
/** The scroll that opened a camera goes on there until it pauses this long: a slow hand's notches are one scroll. */
export const SCROLL_ON_MS = 1000;

export type TileWheelEvent = {
  /** The pointer, in CSS pixels of the window. */
  readonly x: number;
  readonly y: number;
  readonly dy: number;
  readonly mode: number;
  readonly zoomKey: boolean;
  /** The event's own time, in ms. */
  readonly t: number;
};

/** The tile under the pointer, by its corner in the window and its picture. */
export type TileUnder = TilePicture & { readonly left: number; readonly top: number };

export class TileWheel {
  private last = -Infinity;
  private zooming = false;
  private up = 0;

  /**
   * One wheel event over the grid; `tile` is null where a click would open no camera. The zoom to open that tile's camera
   * with, or null for nothing: only once a scroll, and never for one that began without the key (its momentum goes on
   * after the hand is off, and the key may be pressed by then).
   */
  wheel(w: TileWheelEvent, tile: TileUnder | null): ZoomPoint | null {
    const begins = w.t - this.last > SCROLL_PAUSE_MS;
    this.last = w.t;
    this.zooming = w.zoomKey && (begins || this.zooming);
    if (begins || !this.zooming) this.up = 0;
    if (!this.zooming || !tile) return null;
    this.up = Math.max(0, this.up - wheelPixels(w.dy, w.mode));
    if (this.up < OPEN_SCROLL_PX) return null;
    this.zooming = false;
    const { picture } = tile, shown = partBox(picture, tile.part);
    // Over the black beside the picture, its nearest edge.
    const x = Math.min(shown.left + shown.width, Math.max(shown.left, w.x - tile.left));
    const y = Math.min(shown.top + shown.height, Math.max(shown.top, w.y - tile.top));
    return { level: OPEN_LEVEL, point: { x: (x - picture.left) / picture.width, y: (y - picture.top) / picture.height }, x: w.x, y: w.y };
  }
}

/** The rest of the scroll that opened a camera at `from`: until the key is let go, the pointer moves or it pauses. */
export class ScrollOn {
  private over = false;

  constructor(private readonly from: ZoomPoint, private last: number) {}

  /** Whether this wheel event is still that scroll; once one is not, none after it is. */
  takes(w: Pick<TileWheelEvent, 'x' | 'y' | 'zoomKey' | 't'>): boolean {
    this.over ||= !w.zoomKey || w.t - this.last > SCROLL_ON_MS || Math.hypot(w.x - this.from.x, w.y - this.from.y) > SELECT_START_PX;
    this.last = w.t;
    return !this.over;
  }
}
