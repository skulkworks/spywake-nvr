// Where a tile's picture goes, as plain functions: the whole picture's box, which can be many times the tile in Fill, and
// the part of it in view, the only part the tile's canvas holds. All crop arithmetic is the grid model's (`cropRect`,
// `spanCrops`); nothing here recomputes it.
import type { Health } from '../lib/sw/api';
import type { PictureView, TilePlace } from '../lib/sw/decoder';
import type { DeviceSize } from '../lib/sw/stream-choice';
import { ASPECT, FILL_MIN_SHOWN, cropRect, spanCrops, type FramePosition, type PictureFit, type Span } from './grid';

/** A box in CSS pixels from the tile's top left. The whole picture's can reach outside the tile. */
export type PictureBox = { readonly left: number; readonly top: number; readonly width: number; readonly height: number };

const CENTRED: FramePosition = { x: 0.5, y: 0.5 };

/**
 * An unframed tile whose proportions are this close to the picture's, as a fraction of the picture's (|tile ÷
 * picture − 1|), is filled by it, stretched by less than this; further off, the picture is fitted inside. Below it a
 * fitted picture would leave a hairline of frame showing for nothing: the gaps alone make a square span up to about
 * 0.6 % off at the smallest cells (a 3×3 of 160 px cells, 484 × 274).
 */
export const SAME_PROPORTIONS = 0.03;

/**
 * The proportions of a camera's picture: its main stream's, as the recorder probed them, or 16:9 until it has.
 * The main stream, because a sub stream is sometimes squeezed into other proportions and is drawn to the main's.
 */
export function pictureAspect(health: Pick<Health, 'streams'> | undefined): number {
  const probe = health?.streams.main.probe;
  const width = probe?.width ?? 0;
  const height = probe?.height ?? 0;
  return width > 0 && height > 0 ? width / height : ASPECT;
}

/**
 * The least of either side of a picture its tile shows: all of it with Whole, no limit in Fill, and two thirds in
 * Fill on a phone held upright.
 */
export function leastShownIn(pictures: PictureFit, phoneUpright: boolean): number {
  if (pictures === 'whole') return 1;
  return phoneUpright ? FILL_MIN_SHOWN : 0;
}

/**
 * The height of a picture of proportions `aspect` made as large as an area of `w × h` allows: covering it, but never so
 * large that less than `minShown` of either side shows. 1 is the whole picture, fitted inside; 0 covers the area
 * whatever that cuts off.
 */
function fillHeight(w: number, h: number, aspect: number, minShown = FILL_MIN_SHOWN): number {
  return Math.min(Math.max(w / aspect, h), Math.min(w / aspect, h) / minShown);
}

/**
 * Where the whole picture goes in a tile of `w × h` CSS pixels with span `span` (the span as shown, after a narrow window
 * reduced it), at `frame` (centred when none is saved), never distorted. `minShown` is the least of either side in view
 * (`leastShownIn`). At 0, Fill, the picture covers the tile whatever that cuts off. Otherwise a span the owner frames
 * (`spanCrops`: 1×2, 2×1, 3×2, 2×3) is covered too, by the part `cropRect` gives, and any other tile shows the full
 * tile when the proportions agree within `SAME_PROPORTIONS` (a square span is a hair off 16:9 for its gaps: a 3×3 of
 * 160 px cells is 484 × 274, 0.64 % off), or else the picture as large as `minShown` lets it be: at 1, Whole, fitted
 * inside and centred; on a phone held upright, a picture of other proportions (4:3, 9:16) that would lose more than a
 * third either way stops there and leaves the rest of the tile black.
 */
export function pictureBox(w: number, h: number, span: Span, frame: FramePosition | null = null, aspect = ASPECT, minShown = 1): PictureBox {
  if (!(w > 0) || !(h > 0)) return { left: 0, top: 0, width: 0, height: 0 };
  const { x, y } = frame ?? CENTRED;
  if (minShown > 0) {
    if (spanCrops(span)) {
      const visible = cropRect(w, h, x, y, aspect);
      const width = w / visible.w;
      const height = h / visible.h;
      return { left: 0 - visible.x * width, top: 0 - visible.y * height, width, height };
    }
    if (Math.abs(w / h / aspect - 1) < SAME_PROPORTIONS) return { left: 0, top: 0, width: w, height: h };
  }
  const height = fillHeight(w, h, aspect, minShown);
  const width = height * aspect;
  return {
    left: width > w ? 0 - (width - w) * x : (w - width) / 2,
    top: height > h ? 0 - (height - h) * y : (h - height) / 2,
    width,
    height,
  };
}

/**
 * Whether a tile of `w × h` with span `span` shows only part of its picture: the owner can frame it in Arrange, and its
 * frame position is used. Every framed span, and in Fill any tile whose proportions are not the picture's.
 */
export function tileCropped(w: number, h: number, span: Span, aspect = ASPECT, minShown = 1): boolean {
  return shownPart(pictureBox(w, h, span, null, aspect, minShown), w, h) !== null;
}

/**
 * The part of a picture an area of `w × h` CSS pixels shows when the whole picture sits at `box`, as fractions of the
 * picture, or null when all of it shows. A tile's canvas holds this part alone.
 */
export function shownPart(box: PictureBox, w: number, h: number): PictureView | null {
  if (!(box.width > 0) || !(box.height > 0) || !(w > 0) || !(h > 0)) return null;
  const left = Math.max(0, box.left), top = Math.max(0, box.top);
  const right = Math.min(w, box.left + box.width), bottom = Math.min(h, box.top + box.height);
  const edge = 0.5;
  if (box.left >= -edge && box.top >= -edge && box.left + box.width <= w + edge && box.top + box.height <= h + edge) return null;
  return { x: (left - box.left) / box.width, y: (top - box.top) / box.height, w: Math.max(0, right - left) / box.width, h: Math.max(0, bottom - top) / box.height };
}

/** Where the part `part` of a picture sits when the whole picture is at `picture`; the whole for null. */
export function partBox(picture: PictureBox, part: PictureView | null): PictureBox {
  if (!part) return picture;
  return {
    left: picture.left + part.x * picture.width, top: picture.top + part.y * picture.height,
    width: part.w * picture.width, height: part.h * picture.height,
  };
}

/**
 * What the canvas of a tile holds whose whole picture is at `picture` and which shows the part `part` of it: one value, so
 * that the canvas's size, its part and the size the stream is chosen for always belong together.
 */
export function tilePlace(picture: PictureBox, part: PictureView | null, devicePixelRatio: number): TilePlace {
  const { width, height } = partBox(picture, part);
  const ratio = devicePixelRatio || 1;
  return { size: { ...drawnSize({ width, height }, ratio), ratio, css: { width, height } }, view: part, picture: drawnSize(picture, ratio) };
}

/**
 * Whether a tile shows a recorded picture drawn for `held` clearly larger than it was drawn: more than `REREAD_GROWTH`
 * times in device pixels, either way (a smaller step is not worth a read).
 */
export function outgrown(held: TilePlace, wanted: TilePlace): boolean {
  return wanted.picture.width > held.picture.width * REREAD_GROWTH || wanted.picture.height > held.picture.height * REREAD_GROWTH;
}
export const REREAD_GROWTH = 1.25;

/**
 * Whether a canvas holding the part `held` of a picture has all of the part `wanted` (null: the whole picture), give or
 * take a thousandth of the picture.
 */
export function partCovers(held: PictureView | null, wanted: PictureView | null): boolean {
  if (!held) return true;
  const { x, y, w, h } = wanted ?? { x: 0, y: 0, w: 1, h: 1 };
  const slack = 1e-3;
  return x >= held.x - slack && y >= held.y - slack && x + w <= held.x + held.w + slack && y + h <= held.y + held.h + slack;
}

/**
 * The size, in device pixels, a stream is chosen by for a picture drawn in `box`: the whole picture's, so for a
 * cropped tile the picture scaled to cover the tile, not the part that shows. Rounded as the pipeline measures a
 * canvas (`displayedSize`).
 */
export function drawnSize(box: Pick<PictureBox, 'width' | 'height'>, devicePixelRatio: number): DeviceSize {
  if (!(box.width > 0) || !(box.height > 0)) return { width: 0, height: 0 };
  const scale = devicePixelRatio || 1;
  // A hair is added so that a side worked out to 203.49999999999997 rounds as 203.5 does.
  const pixels = (side: number) => Math.max(1, Math.round(side * scale + 1e-6));
  return { width: pixels(box.width), height: pixels(box.height) };
}
