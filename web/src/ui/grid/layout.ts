import { filledCell, partInView, stretched, type Cells } from './fill';
import {
  ASPECT,
  FILL_MIN_SHOWN,
  GAP,
  MAX_SPAN,
  MIN_W,
  type GridMode,
  type GridOptions,
  type Span,
  type Tile,
} from './constants';

/** Packed cell placement in grid coordinates; `i` is the index into the input span order. */
export interface Placement {
  readonly i: number;
  readonly c: number;
  readonly r: number;
  readonly cs: number;
  readonly rs: number;
}

/** Result of first-fit packing on a fixed column count. */
export interface PackResult {
  readonly placements: readonly Placement[];
  readonly rows: number;
}

/** Size of one 1×1 grid cell in CSS pixels. */
export interface CellSize {
  readonly w: number;
  readonly h: number;
}

/** Positioned tile inside a device layout, including its packed column `c` and row `r`. */
export interface LayoutTile extends Tile {
  readonly c: number;
  readonly r: number;
}

/** Computed device layout geometry in CSS pixels. */
export interface LayoutResult {
  readonly mode: GridMode;
  /**
   * Why the grid scrolls: `narrow`, the tiles would be too small; `flat`, Fill would crop over half of a 16:9 picture's
   * height in a cell; `fill`, the same for a third, on a phone held upright. Null when it fits.
   */
  readonly scrolls: 'narrow' | 'flat' | 'fill' | null;
  readonly cols: number;
  readonly asked: number;
  readonly cell: CellSize;
  readonly rowsUsed: number;
  readonly tiles: readonly LayoutTile[];
  readonly width: number;
  readonly height: number;
  readonly smallest: number;
}

/**
 * Whether `(cs, rs)` is an allowed tile span:
 * whole numbers from 1 to `MAX_SPAN` (3), and never more than twice as wide as tall or the reverse.
 */
export function allowedSpan(cs: number, rs: number): boolean {
  return (
    Number.isInteger(cs) &&
    Number.isInteger(rs) &&
    cs >= 1 &&
    rs >= 1 &&
    cs <= MAX_SPAN &&
    rs <= MAX_SPAN &&
    cs <= 2 * rs &&
    rs <= 2 * cs
  );
}

/** Whether the size picker can offer a span, and if not, why (the design's "Needs 3 columns" and "Would show under half the picture"). */
export type SpanChoice =
  | { readonly available: true }
  | { readonly available: false; readonly reason: 'needs-columns'; readonly columns: number }
  | { readonly available: false; readonly reason: 'under-half' };

/**
 * Whether a layout of `cols` columns can hold the span `(cs, rs)` as it is.
 * A span outside the allowed set would show under half the picture. An allowed span needs as many columns
 * as it is wide, and at least two, because in one column every tile is 1×1. 1×1 is always available.
 */
export function spanChoice(cs: number, rs: number, cols: number): SpanChoice {
  if (!allowedSpan(cs, rs)) return { available: false, reason: 'under-half' };
  if (cs === 1 && rs === 1) return { available: true };
  const columns = Math.max(cs, 2);
  return cols >= columns ? { available: true } : { available: false, reason: 'needs-columns', columns };
}

/**
 * Clamp a span to fit `cols` visible columns.
 * In one column every tile becomes 1×1. When wider than `cols`, rows scale proportionally
 * and the result is constrained to stay within `MAX_SPAN` and the 2:1 ratio rule.
 */
export function clampSpan(span: Span, cols: number): Span {
  let cs = span.cs || 1;
  let rs = span.rs || 1;
  if (cols <= 1) return { cs: 1, rs: 1 };
  if (cs > cols) {
    rs = Math.max(1, Math.round((rs * cols) / cs));
    cs = cols;
  }
  rs = Math.min(rs, MAX_SPAN, 2 * cs);
  if (cs > 2 * rs) rs = Math.ceil(cs / 2);
  return { cs, rs };
}

/**
 * First-fit packing on `cols` columns: spanned tiles first in input order, then 1×1 tiles
 * in input order into the first free cells. Returns placements sorted by input index `i`.
 */
export function pack(spans: readonly Span[], cols: number): PackResult {
  const taken: boolean[][] = [];
  const free = (r: number, c: number) => !(taken[r] && taken[r][c]);
  const fits = (r: number, c: number, cs: number, rs: number) => {
    if (c + cs > cols) return false;
    for (let y = r; y < r + rs; y++) {
      for (let x = c; x < c + cs; x++) {
        if (!free(y, x)) return false;
      }
    }
    return true;
  };
  const mark = (r: number, c: number, cs: number, rs: number) => {
    for (let y = r; y < r + rs; y++) {
      taken[y] = taken[y] || [];
      for (let x = c; x < c + cs; x++) taken[y][x] = true;
    }
  };
  const order = spans.map((s, i) => ({ i, ...clampSpan(s, cols) }));
  const first = order
    .filter((s) => s.cs * s.rs > 1)
    .concat(order.filter((s) => s.cs * s.rs === 1));
  const out: Placement[] = [];
  for (const s of first) {
    let placed = false;
    for (let r = 0; !placed; r++) {
      for (let c = 0; c < cols && !placed; c++) {
        if (fits(r, c, s.cs, s.rs)) {
          mark(r, c, s.cs, s.rs);
          out.push({ i: s.i, c, r, cs: s.cs, rs: s.rs });
          placed = true;
        }
      }
      if (r > 4 * spans.length + 8) break;
    }
  }
  const rows = out.reduce((m, p) => Math.max(m, p.r + p.rs), 0);
  out.sort((a, b) => a.i - b.i);
  return { placements: out, rows };
}

/** Columns a grid area of width `W` can show for a requested `cols` without cells falling below `minW`. */
export function effectiveCols(cols: number, W: number, options: GridOptions = {}): number {
  const gap = options.gap ?? GAP;
  const minW = options.minW ?? MIN_W;
  return Math.max(1, Math.min(cols, Math.floor((W + gap) / (minW + gap))));
}

/**
 * Compute a device layout for `spans` in `cols` requested columns inside a `W × H` grid area.
 * With whole pictures, cells keep 16:9 and shrink to fit the height down to `minW`; below that, cells take full column
 * width (never taller than `H`) and the grid scrolls vertically.
 * In Fill (`options.pictures`), the tiles take the whole area with no empty cell (`stretched`). On a phone held upright
 * they do so only as long as it fits and no 16:9 picture in a square tile loses more than a third; otherwise the
 * cells above are widened to the full width, keeping their height, and made taller where they would otherwise be
 * wider than `MAX_FILL_ASPECT` (`filledCell`); the grid scrolls if the rows then no longer fit the height.
 */
export function layout(
  spans: readonly Span[],
  cols: number,
  W: number,
  H: number,
  options: GridOptions = {},
): LayoutResult {
  const gap = options.gap ?? GAP;
  const minW = options.minW ?? MIN_W;
  const E = effectiveCols(cols, W, { gap, minW });
  const { placements, rows } = pack(spans, E);
  const full = (W - (E - 1) * gap) / E;
  const gaps = (rows - 1) * gap;
  const result = (cell: CellSize, cells: readonly Cells[], scrolls: LayoutResult['scrolls']): LayoutResult => {
    const tiles = placements.map((p, k): LayoutTile => ({
      i: p.i,
      x: cells[k].c * (cell.w + gap),
      y: cells[k].r * (cell.h + gap),
      w: cells[k].cs * (cell.w + gap) - gap,
      h: cells[k].rs * (cell.h + gap) - gap,
      cs: p.cs,
      rs: p.rs,
      c: p.c,
      r: p.r,
    }));
    return {
      mode: scrolls ? 'scroll' : 'fit',
      scrolls,
      cols: E,
      asked: cols,
      cell,
      rowsUsed: rows,
      tiles,
      width: E * (cell.w + gap) - gap,
      height: rows * cell.h + gaps,
      smallest: Math.min(cell.w, ...tiles.map((tile) => tile.w)),
    };
  };
  if (options.pictures === 'fill' && rows) {
    // Rows of one height that share the area's, and no empty cells.
    const whole = full / ASPECT;
    const minH = minW / ASPECT;
    const share = (H - gaps) / rows;
    const scrolls = share < minH ? 'narrow' : rows > 1 && share < whole / 2 ? 'flat' : null;
    const filled = result({ w: full, h: scrolls ? Math.max(minH, Math.min(whole, H)) : share }, stretched(placements, E, rows), scrolls);
    const keeps = (tile: LayoutTile) => tile.cs !== tile.rs || partInView(tile, ASPECT) >= FILL_MIN_SHOWN - 1e-9;
    if (!options.phoneUpright || (!scrolls && filled.tiles.every(keeps))) return filled;
  }
  const fitted = Math.min(full, rows ? ((H - gaps) / rows) * ASPECT : full);
  const narrow = fitted < minW;
  const cw = narrow ? Math.max(minW, Math.min(full, H * ASPECT)) : fitted;
  const cell = options.pictures === 'fill' && rows ? filledCell(full, cw / ASPECT, H) : { w: cw, h: cw / ASPECT };
  const tall = options.pictures === 'fill' && rows * cell.h + gaps > H + 0.5;
  return result(cell, placements, narrow ? 'narrow' : tall ? 'fill' : null);
}
