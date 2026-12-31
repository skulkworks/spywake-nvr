// What the grid screen rests on, as plain functions: which arrangement a catalog gets in a grid area, where its
// tiles go, and which camera a number key opens. All arithmetic is the grid model's (./grid); nothing here
// recomputes a size.
import {
  GAP,
  fitAll,
  layout,
  layoutStorageKey,
  parseLayout,
  spanForCamera,
  syncLayoutWithCatalog,
  type GridMode,
  type GridOptions,
  type PictureFit,
  type SavedLayout,
} from './grid';
import { formatRoute, isValidSegment } from './router';
import type { Tone } from './tile-state';

/** One tile placed in the grid, in CSS pixels from the arrangement's top left. */
export type PlacedTile = {
  readonly id: string;
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
  readonly cs: number;
  readonly rs: number;
};

/** Where every tile goes. `tiles` is in reading order as drawn (`readingOrder`): the order number keys and Tab follow. */
export type Arrangement = {
  /** Fit all (no layout saved, or one that could not be read) or this browser's saved layout. */
  readonly kind: 'fit-all' | 'layout';
  readonly mode: GridMode;
  /** How the tiles show their pictures: covering them, or whole. */
  readonly pictures: PictureFit;
  /** Columns shown: the saved layout's, reduced to what the area can show; for Fit all, the longest row. */
  readonly cols: number;
  readonly width: number;
  readonly height: number;
  readonly tiles: readonly PlacedTile[];
};

/**
 * This browser's saved layout for an installation and user, as stored text, or null. Storage that cannot be read
 * (blocked, private mode, a throwing accessor) is the same as nothing saved. Only reads: the grid never writes.
 */
export function readSavedLayout(storage: () => Pick<Storage, 'getItem'> | undefined, installationId: string, userId: string): string | null {
  try {
    return storage()?.getItem(layoutStorageKey(installationId, userId)) ?? null;
  } catch {
    return null;
  }
}

/**
 * Reading order on screen: by row, then by column, of each tile's top-left cell. Packing can put a later camera of
 * a saved layout above or left of an earlier one; the tiles are drawn, numbered and tabbed through as they are seen.
 * Tiles in one row share a top edge to the pixel, so half a pixel separates rows safely.
 */
function readingOrder(a: PlacedTile, b: PlacedTile): number {
  return Math.abs(a.y - b.y) > 0.5 ? a.y - b.y : a.x - b.x;
}

const EMPTY = (kind: Arrangement['kind'], cols: number, pictures: PictureFit): Arrangement => ({ kind, mode: 'fit', pictures, cols, width: 0, height: 0, tiles: [] });

/** The saved layout as the model reads it, or null for nothing saved or a value it does not accept. */
export function parseSaved(text: string | null): SavedLayout | null {
  return text === null ? null : parseLayout(text);
}

/** The room a grid is laid out in, in CSS pixels, and what its rules go by besides: `aspects` in the order of the cameras' IDs. */
export type GridSpace = { readonly width: number; readonly height: number } & Pick<GridOptions, 'aspects' | 'phoneUpright'>;

/**
 * The arrangement for cameras `ids` (in the catalog's order) in a grid area of `W × H` CSS pixels: the saved layout
 * (`parseSaved`, read once when it is read or changes) synced with the catalog, or Fit all in the catalog's order
 * when there is none, with this device's picture setting (the grid screen always passes it; Whole picture when left
 * out, as the model). The synced layout is for drawing only and is never written back.
 */
export function arrange(
  ids: readonly string[], parsed: SavedLayout | null, W: number, H: number, pictures: PictureFit = 'whole',
  { aspects, phoneUpright }: Pick<GridOptions, 'aspects' | 'phoneUpright'> = {},
): Arrangement {
  if (parsed) {
    const synced = syncLayoutWithCatalog(parsed, ids);
    if (!synced.order.length) return EMPTY('layout', parsed.cols, pictures);
    const result = layout(synced.order.map((id) => spanForCamera(synced, id)), synced.cols, W, H, { pictures, phoneUpright });
    return {
      kind: 'layout', mode: result.mode, pictures, cols: result.cols, width: result.width, height: result.height,
      tiles: result.tiles.map((tile) => ({ id: synced.order[tile.i], x: tile.x, y: tile.y, w: tile.w, h: tile.h, cs: tile.cs, rs: tile.rs }))
        .sort(readingOrder),
    };
  }
  if (!ids.length) return EMPTY('fit-all', 0, pictures);
  const result = fitAll(ids.length, W, H, { pictures, aspects, phoneUpright });
  return {
    kind: 'fit-all', mode: result.mode, pictures,
    cols: result.mode === 'scroll' ? result.cols : Math.max(...result.rows),
    width: result.width, height: result.height,
    tiles: result.tiles.map((tile) => ({ id: ids[tile.i], x: tile.x, y: tile.y, w: tile.w, h: tile.h, cs: tile.cs, rs: tile.rs })),
  };
}

/** The space around the tiles in the grid area: none in Fill, which runs to the edges, except on a phone held upright. */
export function gridInset(pictures: PictureFit, phoneUpright: boolean): number {
  return pictures === 'fill' && !phoneUpright ? 0 : GAP;
}

/**
 * The size the tiles are placed in: the grid area's `box` less `inset` on every side and the `room` a scrollbar takes in
 * this browser (0 where scrollbars overlay the page), and whether that room is kept (`gutter`). It is kept whether or
 * not a scrollbar shows, so one coming or going never changes the width the layout depends on.
 * Only a grid that runs to the edges (`inset` 0) and fits the full width without scrolling (`fits`) keeps none: which of
 * the two it is goes by the full width alone, so that cannot flip either. With the arrangement `place` makes at that
 * size, null while the area has none.
 */
export function gridSpace<Placed extends { readonly mode: 'fit' | 'scroll' }>(
  box: { readonly width: number; readonly height: number }, inset: number, room: number, place: (width: number, height: number) => Placed,
): { readonly width: number; readonly height: number; readonly gutter: boolean; readonly arrangement: Placed | null } {
  const width = Math.max(0, box.width - 2 * inset), height = Math.max(0, box.height - 2 * inset);
  const placed = (w: number) => (w > 0 && height > 0 ? place(w, height) : null);
  if (room <= 0 || inset === 0) {
    const arrangement = placed(width);
    if (room <= 0 || arrangement?.mode === 'fit') return { width, height, gutter: false, arrangement };
  }
  const narrower = Math.max(0, width - room);
  return { width: narrower, height, gutter: true, arrangement: placed(narrower) };
}

/** The same camera IDs in the same order: the arrangement is computed again only when they are not. */
export function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/** A counting duration changes at most once in this long, whatever arrives. */
export const TICK_MS = 1000;

/**
 * The time the tiles are drawn against, given the one they were last drawn against and the clock now: it moves only
 * once a full tick has passed, so new health arriving between ticks is drawn at once without making the counting
 * durations of the other tiles change faster than once a second.
 */
export function drawnClock(drawn: number, wall: number): number {
  return wall - drawn >= TICK_MS ? wall : drawn;
}

/** When the tiles are next drawn against a later time: when the next words change on their own, but not within a tick. */
export function nextTick(nextChange: number, drawn: number): number {
  return Math.max(nextChange, drawn + TICK_MS);
}

/**
 * Space above the arrangement (none in Fill, which takes the area's height): a fitted grid is centred in the area, except with the all-cameras timeline open
 * (`docked`), when it sits against the top of the area and any spare height goes between it and the timeline. A
 * scrolling grid starts at the top.
 */
export function topOffset(arrangement: Pick<Arrangement, 'mode' | 'height'>, H: number, docked = false): number {
  return arrangement.mode === 'fit' && !docked ? Math.max(0, Math.floor((H - arrangement.height) / 2)) : 0;
}

/** The address of a camera's view, or null for an ID the router cannot put in an address. */
export function cameraAddress(id: string, timeUs: number | null = null, panel = false): string | null {
  return isValidSegment(id) ? formatRoute({ screen: 'camera', id, query: { t: timeUs ?? undefined, panel } }) : null;
}

/** The number key shown on the tile drawn at `index`: 1 to 9, then 0 for the tenth; none after that. */
export function numberKeyFor(index: number): string | null {
  return index >= 0 && index < 10 ? String((index + 1) % 10) : null;
}

/** The camera a number key opens: 1 to 9 the first nine tiles in the order drawn, 0 the tenth. */
export function cameraForKey(key: string, tiles: readonly Pick<PlacedTile, 'id'>[]): string | null {
  if (!/^[0-9]$/.test(key)) return null;
  const index = key === '0' ? 9 : Number(key) - 1;
  return tiles[index]?.id ?? null;
}

export type KeyEventLike = {
  readonly key: string;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly altKey: boolean;
  readonly shiftKey: boolean;
  readonly isComposing?: boolean;
  readonly defaultPrevented?: boolean;
  /** A key held down repeats; only the first press counts. */
  readonly repeat?: boolean;
};

/** Whether a grid key may act: no modifier, not a repeat of a key held down, not while composing, not typed into a field. */
export function gridKeyAllowed(event: KeyEventLike, target: { closest?: (selector: string) => unknown } | null): boolean {
  if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.isComposing || event.defaultPrevented || event.repeat) return false;
  const field = target?.closest?.('input, textarea, select, [contenteditable]:not([contenteditable="false"])');
  return !field;
}

/** Where the grid stands for its keys. */
export type GridKeyState = {
  readonly recorded?: boolean;
  /** The timeline is open and steps from event to event: [ also goes back from live. */
  readonly eventSteps?: boolean;
  readonly signedIn: boolean;
  /** The all-cameras timeline can show (signed in, with tiles or rows). */
  readonly overviewPossible: boolean;
  /** The all-cameras timeline is open. */
  readonly overviewShown: boolean;
  readonly hasTiles: boolean;
  /** The server has events: V goes to them, and B switches the boxes drawn from the same analysis. */
  readonly events: boolean;
  /** A modal sheet or a menu is open over the grid (`layerOpen`): its keys are its own. */
  readonly layer: boolean;
  /** Arranging: the keys are Arrange's (`arrangeKeyAction`), none of these. */
  readonly arranging: boolean;
};

export type GridKeyAction = 'none' | 'arrange' | 'overview' | 'overview-close' | 'readout' | 'boxes' | 'pictures' | 'events' | 'full-screen' | 'open' | 'play' | 'previous' | 'next';

/**
 * What a key does on the grid (the key table's Grid section, `keys.ts`): under `gridKeyAllowed`'s rule and never with a
 * layer open, signed out or while arranging, A Arrange (with tiles), T the all-cameras timeline, Esc closes it while it
 * is open, I the tiles' readout, W Fill or Whole for the tiles' pictures (both with tiles), B the detection boxes and V
 * Events (where the server has them), F full screen, a digit a camera
 * (`open`; `cameraForKey` says which). At a past time Space plays or pauses and [ ] step; [ also steps back from live
 * while the timeline is open on a server with events.
 */
export function gridKeyAction(event: KeyEventLike, target: { closest?: (selector: string) => unknown } | null, state: GridKeyState): GridKeyAction {
  if (!state.signedIn || state.layer || state.arranging || !gridKeyAllowed(event, target)) return 'none';
  const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
  if (state.recorded) {
    if (key === ' ') return 'play';
    if (key === '[') return 'previous';
    if (key === ']') return 'next';
  }
  if (key === '[' && state.eventSteps) return 'previous';
  if (key === 'a') return state.hasTiles ? 'arrange' : 'none';
  if (key === 't') return state.overviewPossible ? 'overview' : 'none';
  if (key === 'Escape') return state.overviewShown ? 'overview-close' : 'none';
  if (key === 'i') return state.hasTiles ? 'readout' : 'none';
  if (key === 'w') return state.hasTiles ? 'pictures' : 'none';
  if (key === 'b') return state.events && state.hasTiles ? 'boxes' : 'none';
  if (key === 'v') return state.events ? 'events' : 'none';
  if (key === 'f') return 'full-screen';
  return /^[0-9]$/.test(key) ? 'open' : 'none';
}

/** Where Arrange stands for its keys. */
export type ArrangeKeyState = {
  /** A tile being dragged, or the size picker open: only Esc acts, a step back. */
  readonly busy: boolean;
  /** The camera whose tile (or size picker) has the focus. */
  readonly tile: string | null;
  /** The focus is on the grid itself (a tile, or the area), not on a link, button or field: Enter is then Done. */
  readonly onGrid: boolean;
};

export type ArrangeKeyAction = 'none' | 'back' | 'done' | 'earlier' | 'later' | 'focus' | 'size';

/**
 * What a key does while arranging (the key table's Arranging section): never while typing, composing, with ⌘ or Ctrl,
 * or for a key held down. Esc a step back (a drag, then the picker, then arranging cancelled); with a drag or the
 * picker under way nothing else. Enter on the grid Done; ⌥ with an arrow, or [ ], moves the focused camera earlier or
 * later; an arrow moves the focus between tiles; S the focused camera's size picker.
 */
export function arrangeKeyAction(event: KeyEventLike, target: { closest?: (selector: string) => unknown } | null, state: ArrangeKeyState): ArrangeKeyAction {
  // A key held down acts once: its repeats do nothing.
  if (event.isComposing || event.defaultPrevented || event.ctrlKey || event.metaKey || event.repeat) return 'none';
  if (target?.closest?.('input, textarea, select, [contenteditable]:not([contenteditable="false"])')) return 'none';
  const plain = !event.altKey && !event.shiftKey;
  const key = event.key;
  if (key === 'Escape') return plain ? 'back' : 'none';
  if (state.busy) return 'none';
  if (key === 'Enter') return plain && state.onGrid ? 'done' : 'none';
  const arrow = key === 'ArrowLeft' || key === 'ArrowRight' || key === 'ArrowUp' || key === 'ArrowDown';
  const earlier = (event.altKey && (key === 'ArrowLeft' || key === 'ArrowUp')) || (key === '[' && !event.altKey);
  const later = (event.altKey && (key === 'ArrowRight' || key === 'ArrowDown')) || (key === ']' && !event.altKey);
  if ((earlier || later) && state.tile !== null) return earlier ? 'earlier' : 'later';
  if (arrow && plain) return 'focus';
  if ((key === 's' || key === 'S') && plain && state.tile !== null) return 'size';
  return 'none';
}

/** What the grid says when it has no tiles. */
export type GridEmpty =
  /** The catalog is empty: no cameras yet (an admin) or none shared (a viewer). */
  | { readonly kind: 'no-cameras'; readonly role: 'admin' | 'viewer' }
  /**
   * There are cameras, but none in the grid: the Hidden ones (in the catalog's order) open from here; with none
   * Hidden, every camera is Disabled.
   */
  | { readonly kind: 'none-active'; readonly hidden: readonly { readonly id: string; readonly name: string }[]; readonly allDisabled: boolean; readonly admin: boolean };

/**
 * What the grid says with no tiles, by role: only while signed in, and only once the mirror has the catalog (null
 * while it is still loading); null while any camera is Active, since those have tiles.
 */
export function gridEmpty(
  phase: string, catalog: readonly { readonly id: string; readonly name: string; readonly state: string }[] | null, role: 'admin' | 'viewer',
): GridEmpty | null {
  if (phase !== 'signed-in' || catalog === null || catalog.some((camera) => camera.state === 'active')) return null;
  if (!catalog.length) return { kind: 'no-cameras', role };
  const hidden = catalog.filter((camera) => camera.state === 'hidden').map(({ id, name }) => ({ id, name }));
  return { kind: 'none-active', hidden, allDisabled: hidden.length === 0, admin: role === 'admin' };
}

/**
 * Whether a camera in view that should play has no live picture yet, as the grid opens: the bar says "Connecting…" rather
 * than "Live" over pictures from before. `tiles` is null until the cameras are known and placed. One that is offline or
 * can't play says so itself, and the bar doesn't wait for it.
 */
export function awaitsPictures(
  tiles: readonly Pick<PlacedTile, 'id' | 'y'>[] | null,
  height: number,
  tone: (id: string) => Tone | undefined,
  pictured: ReadonlySet<string>,
): boolean {
  return tiles === null || tiles.some(({ id, y }) => y < height && !pictured.has(id) && ['live', 'off', undefined].includes(tone(id)));
}
