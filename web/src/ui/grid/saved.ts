import { MAX_COLS, type PictureFit, type Span } from './constants';
import type { FramePosition } from './crop';
import { allowedSpan } from './layout';

/** Version of a layout's own fields (`SavedLayout`), unchanged since the first. */
export const LAYOUT_VERSION = 1 as const;

/**
 * Version of what is stored under `sw.grid.<installationId>.<userId>`. Version 2 adds this device's picture
 * setting, and keeps it with no layout too: `{ v: 2, pictures: 'fill' | 'whole', cols?, order?, spans?, frames? }`,
 * where no `cols` is Fit all. Version 1 was a layout alone (`{ v: 1, cols, order, spans, frames }`) and is read as Fill.
 */
export const GRID_VERSION = 2 as const;

/** This device's picture setting when none is stored, and for version 1 data. */
export const DEFAULT_PICTURES: PictureFit = 'fill';

/** Stored span tuple `[cols, rows]`. */
export type SpanTuple = readonly [cs: number, rs: number];

/** Stored frame position tuple `[x, y]`, each in `[0, 1]`. */
export type FrameTuple = readonly [x: number, y: number];

/**
 * Per-device saved grid layout data (`sw.grid.<installationId>.<userId>`, in the stored record of `GRID_VERSION`).
 * Canonical form omits `1×1` spans and centred `[0.5, 0.5]` frames. A frame is kept on any span: in Fill any tile can
 * be cropped, and with Whole picture an uncropped tile does not use it.
 */
export interface SavedLayout {
  readonly v: typeof LAYOUT_VERSION;
  readonly cols: number;
  readonly order: readonly string[];
  readonly spans: Readonly<Record<string, SpanTuple>>;
  readonly frames: Readonly<Record<string, FrameTuple>>;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function repairCoord(value: unknown): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return 0.5;
  const clamped = Math.min(1, Math.max(0, value));
  return clamped === 0 ? 0 : clamped;
}

function repairOrder(rawOrder: unknown): string[] {
  if (!Array.isArray(rawOrder)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of rawOrder) {
    if (typeof item !== 'string' || item.length === 0 || seen.has(item)) continue;
    seen.add(item);
    out.push(item);
  }
  return out;
}

/** Sets an own property, so a camera ID such as `__proto__` is stored like any other and cannot change the record's prototype. */
function setOwn<T>(record: Record<string, T>, id: string, value: T): void {
  Object.defineProperty(record, id, { value, enumerable: true, writable: true, configurable: true });
}

function validCols(cols: unknown): cols is number {
  return typeof cols === 'number' && Number.isInteger(cols) && cols >= 1 && cols <= MAX_COLS;
}

function canonicalizeEntries(
  order: readonly string[],
  rawSpans: unknown,
  rawFrames: unknown,
): { spans: Record<string, SpanTuple>; frames: Record<string, FrameTuple> } {
  const orderSet = new Set(order);
  const spans: Record<string, SpanTuple> = {};
  if (isPlainObject(rawSpans)) {
    for (const [id, rawSpan] of Object.entries(rawSpans)) {
      if (!orderSet.has(id)) continue;
      if (!Array.isArray(rawSpan) || rawSpan.length !== 2) continue;
      const [cs, rs] = rawSpan as [unknown, unknown];
      if (typeof cs !== 'number' || typeof rs !== 'number') continue;
      if (!allowedSpan(cs, rs)) continue;
      if (cs === 1 && rs === 1) continue;
      setOwn<SpanTuple>(spans, id, [cs, rs]);
    }
  }

  const frames: Record<string, FrameTuple> = {};
  if (isPlainObject(rawFrames)) {
    for (const [id, rawFrame] of Object.entries(rawFrames)) {
      if (!orderSet.has(id)) continue;
      if (!Array.isArray(rawFrame)) continue;
      const x = repairCoord(rawFrame[0]);
      const y = repairCoord(rawFrame[1]);
      if (x === 0.5 && y === 0.5) continue;
      setOwn<FrameTuple>(frames, id, [x, y]);
    }
  }

  return { spans, frames };
}

/** Browser storage key for a user's per-device grid layout on an installation. */
export function layoutStorageKey(installationId: string, userId: string): string {
  return `sw.grid.${installationId}.${userId}`;
}

/** The stored record as an object, or null for text that is not JSON, not an object, or of a version not known. */
function readRecord(raw: string): Record<string, unknown> | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isPlainObject(parsed)) return null;
  return parsed.v === LAYOUT_VERSION || parsed.v === GRID_VERSION ? parsed : null;
}

/**
 * Parse a stored JSON string into a canonical `SavedLayout`, or `null` for none: unreadable text, a version other than
 * 1 or 2, a column count outside integers 1..6, or a version 2 record without one (Fit all).
 * Repairs order entries, invalid spans (-> 1×1) and non-finite/out-of-range frames.
 */
export function parseLayout(raw: string): SavedLayout | null {
  const parsed = readRecord(raw);
  if (!parsed) return null;
  const cols = parsed.cols;
  if (!validCols(cols)) return null;
  const order = repairOrder(parsed.order);
  const { spans, frames } = canonicalizeEntries(order, parsed.spans, parsed.frames);
  return { v: LAYOUT_VERSION, cols, order, spans, frames };
}

/**
 * This device's picture setting in stored text: Fill for nothing stored, for text that cannot be read, for version 1
 * data (which predates the setting) and for any value but `whole`.
 */
export function parsePictures(raw: string | null): PictureFit {
  const parsed = raw === null ? null : readRecord(raw);
  return parsed?.v === GRID_VERSION && parsed.pictures === 'whole' ? 'whole' : DEFAULT_PICTURES;
}

/**
 * Serialize a `SavedLayout` and the picture setting to JSON (version 2), omitting default `1×1` spans and centred
 * `[0.5, 0.5]` frames so reading it back with `parseLayout` and `parsePictures` yields an equal canonical layout.
 * Throws a `RangeError` for a column count `parseLayout` would reject (not a whole number from 1 to 6),
 * so a bad value fails where it is written instead of silently losing the layout on the next load.
 */
export function serializeLayout(saved: SavedLayout, pictures: PictureFit = DEFAULT_PICTURES): string {
  if (!validCols(saved.cols)) throw new RangeError(`Invalid column count: ${String(saved.cols)}`);
  const order = repairOrder(saved.order);
  const { spans, frames } = canonicalizeEntries(order, saved.spans, saved.frames);
  return JSON.stringify({
    v: GRID_VERSION,
    pictures,
    cols: saved.cols,
    order,
    spans,
    frames,
  });
}

/**
 * What to store for this device's grid: a layout (or null for Fit all) and the picture setting. Null when there is
 * nothing to store (Fit all with the default setting), so the key is removed and Fit all stays what it always was.
 * Fit all with Whole picture is the setting alone, `{ v: 2, pictures: 'whole' }`, which `parseLayout` reads as no
 * layout.
 */
export function serializeGrid(saved: SavedLayout | null, pictures: PictureFit): string | null {
  if (saved) return serializeLayout(saved, pictures);
  return pictures === DEFAULT_PICTURES ? null : JSON.stringify({ v: GRID_VERSION, pictures });
}

/**
 * Bring a saved layout up to date with the visible camera catalog (in catalog order).
 * Removed cameras drop out with their span and frame; newly visible cameras append at the end
 * in catalog order at 1×1; remaining cameras keep their saved order, spans, and frames.
 *
 * Use the result to draw, and never store it as a side effect of a sync: a catalog that is empty or partly
 * loaded for a moment would drop cameras, and writing that back loses their spans and frames for good.
 * Store a layout only on the owner's own action (Done, Reset, a size or order change). For the same reason
 * Arrange keeps its working copy as it is and brings it to this canonical form only on Done.
 */
export function syncLayoutWithCatalog(
  saved: SavedLayout,
  catalog: readonly string[],
): SavedLayout {
  const cleanCatalog = repairOrder(catalog);
  const catalogSet = new Set(cleanCatalog);
  const seen = new Set<string>();
  const nextOrder: string[] = [];

  for (const id of saved.order) {
    if (catalogSet.has(id) && !seen.has(id)) {
      seen.add(id);
      nextOrder.push(id);
    }
  }
  for (const id of cleanCatalog) {
    if (!seen.has(id)) {
      seen.add(id);
      nextOrder.push(id);
    }
  }

  const { spans, frames } = canonicalizeEntries(nextOrder, saved.spans, saved.frames);
  return {
    v: LAYOUT_VERSION,
    cols: saved.cols,
    order: nextOrder,
    spans,
    frames,
  };
}

/** Read a camera's span from a saved layout, defaulting to 1×1. */
export function spanForCamera(saved: SavedLayout, cameraId: string): Span {
  if (Object.hasOwn(saved.spans, cameraId)) {
    const [cs, rs] = saved.spans[cameraId];
    return { cs, rs };
  }
  return { cs: 1, rs: 1 };
}

/** Read a camera's frame position from a saved layout, defaulting to centred `(0.5, 0.5)`. */
export function frameForCamera(saved: SavedLayout, cameraId: string): FramePosition {
  if (Object.hasOwn(saved.frames, cameraId)) {
    const [x, y] = saved.frames[cameraId];
    return { x, y };
  }
  return { x: 0.5, y: 0.5 };
}
