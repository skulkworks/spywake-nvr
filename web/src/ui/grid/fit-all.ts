import { ASPECT, FILL_MIN_SHOWN, GAP, MAX_COLS, MIN_W, type GridOptions, type Tile } from './constants';
import { partInView } from './fill';
import { effectiveCols, type CellSize } from './layout';

/** Fit-all arrangement: near-even rows of every camera, always inside the grid area. */
export interface FitAllFitResult {
  readonly mode: 'fit';
  readonly rows: readonly number[];
  readonly tiles: readonly Tile[];
  readonly width: number;
  readonly height: number;
  readonly smallest: number;
  readonly largest: number;
  readonly area: number;
}

/** Fallback scrolling arrangement used when no fit-all candidate keeps every tile large enough. */
export interface FitAllScrollResult {
  readonly mode: 'scroll';
  /** Why: `narrow`, the tiles would be too small; `fill`, on a phone held upright a picture would lose over a third. */
  readonly scrolls: 'narrow' | 'fill';
  readonly cols: number;
  readonly rows: readonly number[];
  readonly tiles: readonly Tile[];
  readonly width: number;
  readonly height: number;
  readonly smallest: number;
  readonly largest: number;
  readonly area: number;
}

/** Result of `fitAll`: either every tile fits without scrolling or the grid scrolls in equal columns. */
export type FitAllResult = FitAllFitResult | FitAllScrollResult;

/** Near-even row counts for `n` tiles in `r` rows, shorter rows first: `n = 10, r = 3` -> `[3, 3, 4]`. */
export function rowCounts(n: number, r: number): number[] {
  const base = Math.floor(n / r);
  const extra = n % r;
  return Array.from({ length: r }, (_, k) => (k < r - extra ? base : base + 1));
}

/** Rows of `counts` tiles, each row's tiles the size of its cell and `gap` apart, centred across the widest row. */
function placeRows(counts: readonly number[], cells: readonly CellSize[], gap: number): Omit<FitAllFitResult, 'mode'> {
  const widths = counts.map((k, j) => k * (cells[j].w + gap) - gap);
  const width = Math.max(...widths);
  const tiles: Tile[] = [];
  let y = 0;
  counts.forEach((k, j) => {
    const { w, h } = cells[j];
    const left = (width - widths[j]) / 2;
    for (let c = 0; c < k; c++) tiles.push({ i: tiles.length, x: left + c * (w + gap), y, w, h, cs: 1, rs: 1 });
    y += h + gap;
  });
  return {
    rows: counts,
    tiles,
    width,
    height: y - gap,
    smallest: Math.min(...cells.map((cell) => cell.w)),
    largest: Math.max(...cells.map((cell) => cell.w)),
    area: tiles.reduce((sum, tile) => sum + tile.w * tile.h, 0),
  };
}

/**
 * Evaluate one `r`-row Fit-all candidate for `n` cameras in a `W × H` grid area.
 * All rows start at the largest common height that fits; shorter rows take spare height up to full width
 * so they remain on top. If shorter rows cannot grow, rows reverse so full rows come first in reading order.
 * Returns `null` when a row would be empty or the common height is non-positive.
 */
export function candidate(
  n: number,
  r: number,
  W: number,
  H: number,
  gap: number = GAP,
): FitAllFitResult | null {
  const counts = rowCounts(n, r);
  if (counts[0] === 0) return null;
  const cap = (k: number) => (W - (k - 1) * gap) / (k * ASPECT);
  const room = H - (r - 1) * gap;
  const h0 = Math.min(...counts.map(cap), room / r);
  if (h0 <= 0) return null;
  const heights = counts.map(() => h0);
  const spare = room - h0 * r;
  const shortRows = counts
    .map((_, j) => j)
    .filter((j) => counts[j] === counts[0] && counts[0] !== counts[r - 1]);
  if (spare > 0.5 && shortRows.length) {
    const grow = Math.min(cap(counts[0]) - h0, spare / shortRows.length);
    shortRows.forEach((j) => {
      heights[j] += grow;
    });
  }
  // When shorter rows could not grow, every tile is the same size: put full rows first in reading order.
  if (heights.every((h) => Math.abs(h - h0) < 0.5)) counts.reverse();
  const cells = counts.map((_, j) => ({
    w: heights[j] * ASPECT,
    h: heights[j],
  }));
  return { mode: 'fit', ...placeRows(counts, cells, gap) };
}

/**
 * Fill for every camera at once: whole rows that take the area between them, shorter rows first. The tiles of a row
 * share the width. A row's natural height is its tile's width over its pictures' proportions (their geometric mean),
 * and all rows are scaled by one number to take the area's height, so pictures of the same proportions lose the same
 * share. Of the row counts whose tiles are all at least `minW` wide and 90 px high, and whose pictures all keep `least`
 * of themselves in view, the one that shows the most, counting for each camera the share of its picture in view; the
 * fewer rows when two are equal.
 *
 * When there is none and `least` is set (a phone held upright), the rows keep their natural height and the rest of the
 * area stays empty: of the row counts that fit, the one with the most picture. When none fits either, the grid scrolls:
 * as many columns as fit, each row its natural height, at least 90 px and at most the area's.
 */
function filledRows(aspects: readonly number[], W: number, H: number, gap: number, minW: number, least: number): FitAllResult {
  const n = aspects.length;
  const minH = minW / ASPECT;
  const natural = (counts: readonly number[]): CellSize[] => {
    let first = 0;
    return counts.map((k) => {
      const w = (W - (k - 1) * gap) / k;
      const mean = Math.exp(aspects.slice(first, first + k).reduce((sum, aspect) => sum + Math.log(aspect), 0) / k);
      first += k;
      return { w, h: w / mean };
    });
  };
  const largeEnough = (cells: readonly CellSize[]) => cells.every(({ w, h }) => w >= minW - 1e-9 && h >= minH - 1e-9);
  let best: { shown: number; rows: FitAllFitResult } | null = null;
  let loose: FitAllFitResult | null = null;
  let scrolls: FitAllScrollResult['scrolls'] = 'narrow';
  for (let r = 1; r <= n; r++) {
    const counts = rowCounts(n, r);
    const whole = natural(counts);
    const scale = (H - (r - 1) * gap) / whole.reduce((sum, cell) => sum + cell.h, 0);
    const cells = whole.map(({ w, h }) => ({ w, h: h * scale }));
    if (largeEnough(cells)) {
      const rows: FitAllFitResult = { mode: 'fit', ...placeRows(counts, cells, gap) };
      const parts = rows.tiles.map((tile, i) => partInView(tile, aspects[i]));
      const shown = parts.reduce((sum, part) => sum + part, 0);
      if (Math.min(...parts) < least - 1e-9) scrolls = 'fill';
      else if (shown > (best?.shown ?? 0) + 1e-9) best = { shown, rows };
    }
    if (least > 0 && scale >= 1 && largeEnough(whole)) {
      const rows: FitAllFitResult = { mode: 'fit', ...placeRows(counts, whole, gap) };
      if (rows.area > (loose?.area ?? 0) + 1e-6) loose = rows;
    }
  }
  if (best) return best.rows;
  if (loose) return loose;
  const cols = effectiveCols(n, W, { gap, minW });
  const counts = rowCounts(n, Math.ceil(n / cols));
  const cells = natural(counts).map(({ w, h }) => ({ w: Math.max(minW, w), h: Math.max(minH, Math.min(h, H)) }));
  return { mode: 'scroll', scrolls, cols: counts[counts.length - 1], ...placeRows(counts, cells, gap) };
}

/**
 * Fit all: arrangement with the most picture area where every tile is at least `minW` wide.
 * Ties within 1% of area go to the arrangement with the larger smallest tile.
 * Falls back to `scrollFallback` when no arrangement keeps every tile at `minW`.
 *
 * In Fill (`options.pictures`) the rows take the whole area instead (`filledRows`), on a phone held upright only as
 * long as no picture loses more than a third.
 */
export function fitAll(n: number, W: number, H: number, options: GridOptions = {}): FitAllResult {
  const gap = options.gap ?? GAP;
  const minW = options.minW ?? MIN_W;
  if (n <= 0) {
    return {
      mode: 'fit',
      rows: [],
      tiles: [],
      width: 0,
      height: 0,
      smallest: 0,
      largest: 0,
      area: 0,
    };
  }
  if (options.pictures === 'fill') {
    const aspects = Array.from({ length: n }, (_, i) => options.aspects?.[i] ?? ASPECT);
    return filledRows(aspects, W, H, gap, minW, options.phoneUpright ? FILL_MIN_SHOWN : 0);
  }
  let best: FitAllFitResult | null = null;
  for (let r = 1; r <= n; r++) {
    const c = candidate(n, r, W, H, gap);
    if (!c || c.smallest < minW) continue;
    if (!best || c.area > best.area * 1.01 || (c.area > best.area * 0.99 && c.smallest > best.smallest)) best = c;
  }
  return best ?? scrollFallback(n, W, { gap, minW }, H);
}

/**
 * Whole pictures below the minimum width: equal columns, as many as fit at `minW` or wider, full width, scrolling
 * vertically. A tile is never taller than the window height `H`.
 */
export function scrollFallback(
  n: number,
  W: number,
  options: GridOptions = {},
  H: number = Infinity,
): FitAllScrollResult {
  const gap = options.gap ?? GAP;
  const minW = options.minW ?? MIN_W;
  const cols = effectiveCols(n, W, { gap, minW });
  const w = Math.max(minW, Math.min((W - (cols - 1) * gap) / cols, H * ASPECT));
  const h = w / ASPECT;
  const width = cols * w + (cols - 1) * gap;
  const tiles: Tile[] = Array.from({ length: n }, (_, i) => ({
    i,
    x: (i % cols) * (w + gap),
    y: Math.floor(i / cols) * (h + gap),
    w,
    h,
    cs: 1,
    rs: 1,
  }));
  const rows = Math.ceil(n / cols);
  return {
    mode: 'scroll',
    scrolls: 'narrow',
    cols,
    rows: Array.from({ length: rows }, (_, j) => Math.min(cols, n - j * cols)),
    tiles,
    width,
    height: rows * h + (rows - 1) * gap,
    smallest: w,
    largest: w,
    area: n * w * h,
  };
}

/**
 * Column count chosen when the owner first picks a tile size while in Fit all:
 * as many columns as the longest Fit-all row, at least 2, capped at `MAX_COLS` (6).
 */
export function columnsFromFitAll(result: Pick<FitAllResult, 'rows'>): number {
  const longestRow = result.rows.reduce((max, count) => Math.max(max, count), 0);
  return Math.max(2, Math.min(MAX_COLS, longestRow));
}
