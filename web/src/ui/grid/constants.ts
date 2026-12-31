/** Camera picture aspect ratio (16:9); tiles in Fit all and cells in a device layout keep this ratio. */
export const ASPECT = 16 / 9;

/** Gap between tiles in CSS pixels (`--sw-grid-gap`). */
export const GAP = 2;

/** Smallest tile width in CSS pixels before the grid switches to scrolling (90 px tall at 16:9). */
export const MIN_W = 160;

/** Largest allowed span in either columns or rows. */
export const MAX_SPAN = 3;

/** Largest column count a device layout can pick. */
export const MAX_COLS = 6;

/**
 * The smallest part of a picture a tile of the grid shows in Fill on a phone held upright: two thirds, so a third at
 * most is cropped (a quarter until 26 December 2026). Where the rows can't take the whole height within that, the
 * pictures stay whole and some of it is empty. Everywhere else Fill has no limit. It is the grid's own: an open camera
 * doesn't go by it.
 */
export const FILL_MIN_SHOWN = 2 / 3;

/** The widest a cell gets in Fill on a phone held upright: 16:9 widened by half (8:3). */
export const MAX_FILL_ASPECT = ASPECT / FILL_MIN_SHOWN;

/**
 * How this device's tiles show their pictures. `fill` (the default): the tiles take the whole grid area and each
 * picture covers its tile, whatever that cuts off. `whole`: every picture whole, at its own proportions, black where
 * it doesn't reach.
 */
export type PictureFit = 'fill' | 'whole';

/** Mode of a computed grid arrangement: fits in the grid area or scrolls vertically. */
export type GridMode = 'fit' | 'scroll';

/** Optional overrides for grid gap and minimum tile width in CSS pixels, and how the pictures show (`whole` when left out). */
export interface GridOptions {
  readonly gap?: number;
  readonly minW?: number;
  readonly pictures?: PictureFit;
  /** Each picture's width over height, in the cameras' order; 16:9 for one that is missing. Automatic rows in Fill go by them. */
  readonly aspects?: readonly number[];
  /** A phone held upright: Fill crops a third of a picture at most there, and leaves height empty instead. */
  readonly phoneUpright?: boolean;
}

/** Span of a tile in columns (`cs`) and rows (`rs`). */
export interface Span {
  readonly cs: number;
  readonly rs: number;
}

/** Positioned tile in CSS pixels; `i` is the index into the input camera order. */
export interface Tile {
  readonly i: number;
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
  readonly cs: number;
  readonly rs: number;
}
