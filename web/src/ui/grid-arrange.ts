// Arrange, the grid's editing mode, as plain functions: the working copy the owner edits, what Done stores, and the
// words the bar and the size picker show. All arithmetic is the grid model's (./grid); nothing here recomputes a size.
//
// Rules from the grid model's review: the working copy is kept as it is until Done (a frame stays
// while its camera's span stops cropping, so 1×2 to 2×2 and back keeps it) and only Done brings it to the stored form;
// nothing here writes storage. A camera that is not in the catalog now (hidden, or not yet loaded) keeps its place,
// span and frame in the working copy and in what Done stores.
import {
  ASPECT,
  columnsFromFitAll,
  effectiveCols,
  fitAll,
  layout,
  LAYOUT_VERSION,
  MAX_COLS,
  MAX_SPAN,
  pack,
  serializeLayout,
  spanChoice,
  syncLayoutWithCatalog,
  type FramePosition,
  type PictureFit,
  type SavedLayout,
  type Span,
} from './grid';
import type { GridSpace } from './grid-screen';
import { pictureBox, tileCropped } from './tile-picture';

/** The layout being arranged. `cols` 0 is Fit all. `order` holds every camera the layout knows, shown or not. */
export type Working = {
  readonly cols: number;
  readonly order: readonly string[];
  readonly spans: ReadonlyMap<string, Span>;
  readonly frames: ReadonlyMap<string, FramePosition>;
};

const ONE: Span = { cs: 1, rs: 1 };

/** A layout's own order with the catalog's cameras it does not know yet after it, in the catalog's order. */
function withCatalog(order: readonly string[], ids: readonly string[]): string[] {
  const known = new Set(order);
  return [...order, ...ids.filter((id) => !known.has(id))];
}

/** What Arrange starts from: the saved layout as it is (Fit all when none), with cameras it does not know appended. */
export function startWorking(saved: SavedLayout | null, ids: readonly string[]): Working {
  if (!saved) return resetWorking(ids);
  return {
    cols: saved.cols,
    order: withCatalog(saved.order, ids),
    spans: new Map(Object.entries(saved.spans).map(([id, [cs, rs]]) => [id, { cs, rs }])),
    frames: new Map(Object.entries(saved.frames).map(([id, [x, y]]) => [id, { x, y }])),
  };
}

/** Reset: Fit all in the catalog's order, no spans and no frames. */
export function resetWorking(ids: readonly string[]): Working {
  return { cols: 0, order: [...ids], spans: new Map(), frames: new Map() };
}

/** The cameras drawn now, in the working order: the catalog's, the layout's own order first. */
export function shownOrder(working: Pick<Working, 'order'>, ids: readonly string[]): string[] {
  const shown = new Set(ids);
  return withCatalog(working.order, ids).filter((id) => shown.has(id));
}

/** A camera's span in the working copy, 1×1 when it has none. */
export function spanOf(working: Pick<Working, 'spans'>, id: string): Span {
  return working.spans.get(id) ?? ONE;
}

/** A camera's frame position in the working copy, centred when it has none. */
export function frameOf(working: Working, id: string): FramePosition {
  return working.frames.get(id) ?? { x: 0.5, y: 0.5 };
}

/**
 * The working copy as the layout the grid draws (`arrange` brings it up to date with the catalog for drawing), or
 * null for Fit all. Spans are all allowed ones, so nothing is lost on the way; frames are drawn from the working copy.
 */
export function drawnLayout(working: Pick<Working, 'cols' | 'order' | 'spans'>): SavedLayout | null {
  if (working.cols === 0) return null;
  return {
    v: LAYOUT_VERSION,
    cols: working.cols,
    order: working.order,
    spans: Object.fromEntries([...working.spans].map(([id, span]) => [id, [span.cs, span.rs] as const])),
    frames: {},
  };
}

/**
 * What Done stores, given the cameras shown now: null for Fit all (no layout), otherwise the working copy with every
 * camera the catalog added since entering. Cameras not shown keep their place, span and frame. `serializeLayout`
 * brings it to the stored form (it drops a frame whose span no longer crops, and 1×1 spans).
 */
export function finishWorking(working: Working, ids: readonly string[]): SavedLayout | null {
  if (working.cols === 0) return null;
  const order = withCatalog(working.order, ids);
  const spans: Record<string, readonly [number, number]> = {};
  const frames: Record<string, readonly [number, number]> = {};
  // Own properties, so a camera ID such as `__proto__` is kept like any other.
  const put = <T>(record: Record<string, T>, id: string, value: T) =>
    Object.defineProperty(record, id, { value, enumerable: true, writable: true, configurable: true });
  for (const id of order) {
    const span = working.spans.get(id);
    if (span && (span.cs !== 1 || span.rs !== 1)) put(spans, id, [span.cs, span.rs] as const);
    const frame = working.frames.get(id);
    if (frame) put(frames, id, [frame.x, frame.y] as const);
  }
  return { v: LAYOUT_VERSION, cols: working.cols, order, spans, frames };
}

/**
 * The working copy with the cameras shown now in `shown` order. Cameras not shown stay in the places they hold in the
 * full order; the shown ones fill the other places in their new order.
 */
export function withShownOrder(working: Working, ids: readonly string[], shown: readonly string[]): Working {
  const full = withCatalog(working.order, ids);
  const visible = new Set(ids);
  let next = 0;
  const order = full.map((id) => (visible.has(id) ? shown[next++] : id));
  return { ...working, order };
}

/** `order` with `id` moved to `index` (clamped), the others keeping their order. */
export function moveTo(order: readonly string[], id: string, index: number): string[] {
  const from = order.indexOf(id);
  if (from < 0) return [...order];
  const rest = order.filter((other) => other !== id);
  const to = Math.max(0, Math.min(rest.length, index));
  rest.splice(to, 0, id);
  return rest;
}

/** A drag over another tile: the dragged camera takes that camera's place in the order shown. */
export function dropOver(order: readonly string[], dragged: string, over: string): string[] {
  const to = order.indexOf(over);
  return to < 0 || dragged === over ? [...order] : moveTo(order, dragged, to);
}

/** Set the column count (0 for Fit all). Spans, order and frames are kept for a later count. */
export function withCols(working: Working, cols: number): Working {
  return { ...working, cols: Math.max(0, Math.min(MAX_COLS, Math.round(cols))) };
}

/** Set a camera's span; 1×1 removes it. A frame is kept, for when the span crops again. */
export function withSpan(working: Working, id: string, span: Span): Working {
  const spans = new Map(working.spans);
  if (span.cs === 1 && span.rs === 1) spans.delete(id);
  else spans.set(id, { cs: span.cs, rs: span.rs });
  return { ...working, spans };
}

/** Set a camera's frame position; centred removes it. */
export function withFrame(working: Working, id: string, frame: FramePosition): Working {
  const frames = new Map(working.frames);
  if (frame.x === 0.5 && frame.y === 0.5) frames.delete(id);
  else frames.set(id, { x: frame.x, y: frame.y });
  return { ...working, frames };
}

/**
 * Whether Done has anything to store: the draft differs from what was there on entering, both brought up to date with
 * the same catalog. Bringing a layout up to date with the catalog (a camera added, one gone) is not a change.
 */
export function layoutChanged(next: SavedLayout | null, entered: SavedLayout | null, ids: readonly string[]): boolean {
  const drawn = (saved: SavedLayout | null) => (saved === null ? null : serializeLayout(syncLayoutWithCatalog(saved, ids)));
  return drawn(next) !== drawn(entered);
}

/**
 * Whether showing the cameras in `next` order instead of the working order changes where any tile goes, in the columns
 * a window `W` wide shows. Spanned tiles are placed first, so moving a 1×1 ahead of one changes nothing on screen: such
 * a drop is no move. Fit all has no packing; every new order there is a move.
 */
export function changesPlacement(working: Working, ids: readonly string[], next: readonly string[], W: number): boolean {
  if (working.cols === 0) return true;
  const cols = effectiveCols(working.cols, W);
  const placed = (order: readonly string[]) => {
    const { placements } = pack(order.map((id) => spanOf(working, id)), cols);
    return new Map(placements.map((p) => [order[p.i], `${p.c},${p.r},${p.cs},${p.rs}`]));
  };
  const before = placed(shownOrder(working, ids));
  const after = placed(next);
  return [...after].some(([id, where]) => before.get(id) !== where);
}

/**
 * The columns Fit all turns into when the owner picks a size or moves a camera in it: as many as the longest Fit all
 * row, at least 2, and no more than the window shows.
 */
export function columnsForFitAll(count: number, { width, height, ...space }: GridSpace, pictures: PictureFit = 'whole'): number {
  const fit = fitAll(count, width, height, { pictures, ...space });
  const cols = fit.mode === 'scroll' ? Math.max(2, Math.min(MAX_COLS, fit.cols)) : columnsFromFitAll(fit);
  return Math.max(1, effectiveCols(cols, width));
}

/** The columns the size picker offers sizes for: those the window shows of the layout's, or what Fit all would turn into. */
export function pickerColumns(working: Working, count: number, space: GridSpace, pictures: PictureFit = 'whole'): number {
  return working.cols === 0 ? columnsForFitAll(count, space, pictures) : effectiveCols(working.cols, space.width);
}

/** One button of the bar's Columns: Fit all (0) or a count, disabled when the window cannot show it, left out on a phone. */
export type ColumnsChoice = { readonly cols: number; readonly label: string; readonly disabled: boolean; readonly title: string };

/** The bar's Columns: Fit all and 1 to 6. Counts the window cannot show are disabled, or left out on a phone; the one chosen always stays. */
export function columnsChoices(chosen: number, W: number, phone: boolean): ColumnsChoice[] {
  const fits = effectiveCols(MAX_COLS, W);
  const out: ColumnsChoice[] = [{ cols: 0, label: 'Fit all', disabled: false, title: 'Every camera at once, in the camera list’s order' }];
  for (let cols = 1; cols <= MAX_COLS; cols++) {
    const tooMany = cols > fits && cols !== chosen;
    if (tooMany && phone) continue;
    out.push({ cols, label: String(cols), disabled: tooMany, title: tooMany ? `This window fits ${fits} column${fits === 1 ? '' : 's'}` : `${cols} column${cols === 1 ? '' : 's'}` });
  }
  return out;
}

/**
 * The bar's line on what the result is, and whether it is a warning, in the Mac app's words. A layout that scrolls so
 * each picture keeps enough of its height is what the setting asks for, so it is said plainly; the warnings are larger tiles reduced and tiles that would be too small.
 */
export function resultLine(working: Pick<Working, 'cols' | 'order' | 'spans'>, ids: readonly string[], { width, height, ...space }: GridSpace, pictures: PictureFit = 'whole'): { text: string; warn: boolean } {
  const order = shownOrder(working, ids);
  if (!order.length) return { text: 'No cameras to arrange', warn: false };
  if (working.cols === 0) {
    const fit = fitAll(order.length, width, height, { pictures, ...space });
    return fit.mode === 'fit' ? { text: `Every camera fits · rows of ${fit.rows.join(', ')}`, warn: false }
      : fit.scrolls === 'fill' ? { text: 'Scrolls, so each picture keeps two thirds of itself', warn: false }
      : { text: 'Scrolls: tiles would be too small', warn: true };
  }
  const result = layout(order.map((id) => spanOf(working, id)), working.cols, width, height, { pictures, ...space });
  const reduced = result.cols < result.asked;
  const parts = [`${result.rowsUsed} row${result.rowsUsed === 1 ? '' : 's'}`, {
    fits: 'fits the window',
    narrow: 'scrolls, tiles would be too small',
    flat: 'scrolls, so each picture keeps at least half of its height',
    fill: 'scrolls, so each picture keeps two thirds of its height',
  }[result.scrolls ?? 'fits']];
  if (reduced) parts.unshift(`This window fits ${result.cols} of ${result.asked} columns, so larger tiles are reduced`);
  return { text: parts.join(' · '), warn: reduced || result.scrolls === 'narrow' };
}

/** One cell of the size picker's 3×3 square. */
export type SizeCell = { readonly cs: number; readonly rs: number; readonly available: boolean; readonly reason: string | null };

/** The size picker's cells, row by row, with the reason a size cannot be had in `cols` columns. */
export function sizeCells(cols: number): SizeCell[] {
  const out: SizeCell[] = [];
  for (let rs = 1; rs <= MAX_SPAN; rs++) {
    for (let cs = 1; cs <= MAX_SPAN; cs++) {
      const choice = spanChoice(cs, rs, cols);
      out.push({
        cs, rs, available: choice.available,
        reason: choice.available ? null : choice.reason === 'under-half' ? 'Would show under half the picture' : `Needs ${choice.columns} columns`,
      });
    }
  }
  return out;
}

/**
 * A size in words for the picker, by its span alone ("square", "tall"): how much of the picture a tile shows depends
 * on the setting and the window, so the picker promises nothing about it.
 */
export function sizeWords(span: Span): string {
  if (span.cs === 1 && span.rs === 1) return 'one cell';
  if (span.cs === span.rs) return 'square';
  return span.cs > span.rs ? 'wide' : 'tall';
}

/**
 * Whether a tile drawn `w × h` at span `cs × rs` is framed: its picture is cropped there (`tileCropped`), so dragging it
 * moves the part shown. A span that crops in one window may not in another, where Fill's cells have other proportions.
 */
export function framed(tile: { readonly w: number; readonly h: number; readonly cs: number; readonly rs: number }, aspect = ASPECT, minShown = 1): boolean {
  return tileCropped(tile.w, tile.h, tile, aspect, minShown);
}

/**
 * The frame position after dragging a framed tile's picture by `(dx, dy)` CSS pixels from `start`: the picture
 * follows the pointer, so the part shown moves the other way. Clamped to the picture's edges; an axis the picture
 * fills exactly does not move.
 */
export function draggedFrame(start: FramePosition, dx: number, dy: number, w: number, h: number, span: Span, aspect: number, minShown = 1): FramePosition {
  const box = pictureBox(w, h, span, start, aspect, minShown);
  const spareW = box.width - w;
  const spareH = box.height - h;
  const clamp = (value: number) => Math.min(1, Math.max(0, value));
  return {
    x: spareW > 0.5 ? clamp(start.x - dx / spareW) : start.x,
    y: spareH > 0.5 ? clamp(start.y - dy / spareH) : start.y,
  };
}

/** A tile as drawn, for moving focus between tiles with the arrow keys. */
export type TileBox = { readonly id: string; readonly x: number; readonly y: number; readonly w: number; readonly h: number };

/**
 * The tile focus moves to from `id` with an arrow key: left and right go to the previous and next tile in reading
 * order; up and down to the nearest tile whose middle is above or below this one's, nearest across first. Null at an
 * edge.
 */
export function neighbour(tiles: readonly TileBox[], id: string, key: 'ArrowLeft' | 'ArrowRight' | 'ArrowUp' | 'ArrowDown'): string | null {
  const index = tiles.findIndex((tile) => tile.id === id);
  if (index < 0) return tiles[0]?.id ?? null;
  if (key === 'ArrowLeft') return tiles[index - 1]?.id ?? null;
  if (key === 'ArrowRight') return tiles[index + 1]?.id ?? null;
  const from = tiles[index];
  const cx = from.x + from.w / 2;
  const cy = from.y + from.h / 2;
  const below = key === 'ArrowDown';
  let best: TileBox | null = null;
  let bestScore = Infinity;
  for (const tile of tiles) {
    if (tile.id === id) continue;
    const ty = tile.y + tile.h / 2;
    if (below ? ty <= cy + 0.5 : ty >= cy - 0.5) continue;
    // Rows first, then across: a tile one row away always beats one two rows away.
    const across = Math.abs(tile.x + tile.w / 2 - cx);
    const score = Math.abs(ty - cy) * 1e4 + across;
    if (score < bestScore) { best = tile; bestScore = score; }
  }
  return best?.id ?? null;
}

/** What a tile shows and does while the grid is arranged. */
export type TileArrange = {
  /** Its size as the owner set it ("2×2"); 1×1 in Fit all. */
  readonly size: string;
  /** Its picture is framed (its span as drawn crops it): dragging the picture moves the part shown. */
  readonly framed: boolean;
  /** It is being dragged to a new place. */
  readonly dragging: boolean;
  /** Its picture is being dragged to frame it. */
  readonly framing: boolean;
  /** The dragged tile is over it, and is taking its place. */
  readonly target: boolean;
  /** Its size picker is open. */
  readonly picking: boolean;
  /** It is the tile chosen (tapped, long-pressed, focused or picking its size): a finger frames only this one. */
  readonly chosen: boolean;
  /** While dragged, where it is drawn (from the arrangement's top left), following the pointer. */
  readonly dragAt: { readonly x: number; readonly y: number } | null;
};
