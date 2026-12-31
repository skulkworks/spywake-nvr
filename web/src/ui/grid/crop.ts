import { ASPECT, type Span } from './constants';

const CROP_TOLERANCE = 0.01;

/** Normalized frame position within a cropped tile, each axis from 0 to 1 (0.5 is centred). */
export interface FramePosition {
  readonly x: number;
  readonly y: number;
}

/** Visible sub-rectangle of a picture as fractions in `[0, 1]`, plus whether cropping occurred. */
export interface VisiblePicture {
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
  readonly cropped: boolean;
}

function clampFrameCoord(value: number): number {
  if (!Number.isFinite(value)) return 0.5;
  const clamped = Math.min(1, Math.max(0, value));
  return clamped === 0 ? 0 : clamped;
}

/**
 * Visible rectangle of a picture (aspect ratio `aspect`, default 16:9) filling a tile of `w × h`
 * at frame position `(fx, fy)` in `[0, 1]` (centred by default).
 * For a 16:9 picture, multiplying `{ x, w }` by 1600 and `{ y, h }` by 900 matches `gridfit.js`'s `cropView`.
 */
export function cropRect(
  w: number,
  h: number,
  fx: number = 0.5,
  fy: number = 0.5,
  aspect: number = ASPECT,
): VisiblePicture {
  if (
    !Number.isFinite(w) ||
    !Number.isFinite(h) ||
    !Number.isFinite(aspect) ||
    w <= 0 ||
    h <= 0 ||
    aspect <= 0
  ) {
    return { x: 0, y: 0, w: 1, h: 1, cropped: false };
  }
  const tileAspect = w / h;
  if (Math.abs(tileAspect - aspect) < CROP_TOLERANCE) {
    return { x: 0, y: 0, w: 1, h: 1, cropped: false };
  }
  const xPos = clampFrameCoord(fx);
  const yPos = clampFrameCoord(fy);
  if (tileAspect < aspect) {
    const rw = tileAspect / aspect;
    return { x: (1 - rw) * xPos, y: 0, w: rw, h: 1, cropped: true };
  }
  const rh = aspect / tileAspect;
  return { x: 0, y: (1 - rh) * yPos, w: 1, h: rh, cropped: true };
}

/**
 * Whether a tile span is one the owner frames. This, not `cropRect(...).cropped`, decides whether a tile offers
 * framing and keeps a frame position: the 2 px gaps make a large square tile a hair off 16:9 at small cell sizes
 * (a 3×3 of 160 px cells is 484 × 274), which `cropRect` reports as a crop of under one per cent.
 *
 * Whether a tile span crops a picture of aspect ratio `aspect` (default 16:9) on the 16:9 cell grid.
 * For 16:9 pictures: true for 1×2, 2×1, 3×2, 2×3; false for 1×1, 2×2, 3×3.
 */
export function spanCrops(span: Span, aspect: number = ASPECT): boolean {
  if (
    !Number.isFinite(span.cs) ||
    !Number.isFinite(span.rs) ||
    !Number.isFinite(aspect) ||
    span.cs <= 0 ||
    span.rs <= 0 ||
    aspect <= 0
  ) {
    return false;
  }
  return Math.abs((span.cs / span.rs) * ASPECT - aspect) >= CROP_TOLERANCE;
}
