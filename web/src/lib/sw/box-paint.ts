import type { CanvasContext, PictureView } from './decoder';
import type { DrawnBox } from './overlays';

// The look of detection boxes: which tier a picture's boxes are drawn at, the
// class colours and their off-white fallback, the dark halo, labels and where they go, minimum sizes, the drawing order,
// dashed and faint lines, and a framed tile's notches. `layoutBoxes` works out everything in CSS pixels and is plain
// arithmetic, tested without a browser; `paintLayout` draws a layout on a canvas in its own pixels. The tokens are
// the ones in tokens.css (`--sw-box-*`): the media worker has no style sheet, so they are written out here as well,
// and a unit test checks the two agree.

export type BoxTier = 's' | 'm' | 'l';
/** Left, top, width, height. */
export type Rect = [number, number, number, number];
/** Red, green, blue (0–255) and alpha (0–1). */
export type Rgba = readonly [number, number, number, number];

/** The box tokens, in CSS pixels. */
export const BOX = {
  /** The narrowest drawn picture with boxes, the narrowest with labels, and the large tier (`--sw-box-tier-*`). */
  tierS: 320, tierM: 480, tierL: 1280,
  stroke: { s: 1.5, m: 2, l: 2.5 },
  /** A box is never drawn smaller than this either way, centred on the object (`--sw-box-min-*`). */
  min: { s: 8, m: 12, l: 14 },
  labelH: { m: 16, l: 18 },
  labelSize: { m: 10.5, l: 11 },
  labelPad: 6,
  /** Letter spacing of the label text, in ems. */
  tracking: 0.06,
  radius: 3,
  /** The dark halo on each side of a line. */
  halo: 1,
  /** An estimated box's dash and gap, times the line width / 2 (the mockup's painter adds 2 and 1 px to them). */
  dash: 5, gap: 4,
  stillAlpha: 0.45,
  hoverFill: 0.10,
  /** A framed tile's mark on its edge for a tracked object wholly outside the frame: this thick, `notchLength` long. */
  notch: 3, notchLength: 24,
  /** A box's mark when no place for its label fits: this wide and tall, at its top left. */
  stubW: 8, stubH: 4,
  /** A label goes inside a box only in a box at least this many labels tall. */
  insideLabels: 1.6,
  /** CSS px more a box needs, past `insideLabels`, before a stub goes back to an inside label (no flip at the edge). */
  stubRoom: 2,
  /** An estimated box's label ink is at this opacity. */
  estimatedInk: 0.7,
} as const;

/** The class colours (`--sw-person`, `--sw-vehicle`, `--sw-animal`), left/removed object (`--sw-left-object`), off-white for any other class, the halo and the label ink. */
export const BOX_COLOUR = {
  person: [255, 116, 0, 1],
  vehicle: [79, 134, 198, 1],
  animal: [63, 169, 164, 1],
  leftObject: [176, 124, 198, 1],
  unknown: [242, 241, 238, 0.8],
  halo: [0, 0, 0, 0.55],
  ink: [26, 15, 6, 1],
} as const satisfies Record<string, Rgba>;

/** `--sw-font`: the system font. */
export const BOX_FONT = '-apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, "Segoe UI", Roboto, "Helvetica Neue", sans-serif';

/** The tier for a picture whose whole width is drawn `drawnWidth` CSS px wide (zoomed: the level times the box), or null: no boxes. */
export function boxTier(drawnWidth: number): BoxTier | null {
  if (!(drawnWidth >= BOX.tierS)) return null;
  return drawnWidth < BOX.tierM ? 's' : drawnWidth < BOX.tierL ? 'm' : 'l';
}

/**
 * Whether boxes carry labels, and at which size: from the medium tier, and only where the part of the picture that
 * shows is at least 480 CSS px wide (a framed tile draws a large picture through a narrow window; a zoomed phone draws
 * a large picture in a 390 px box). Null: no labels, except on a box under the pointer or selected (at the medium size).
 */
export function labelTier(tier: BoxTier | null, shownWidth: number): 'm' | 'l' | null {
  if (tier === null || tier === 's') return null;
  return shownWidth >= BOX.tierM ? tier : null;
}

/** A box's colour: `--sw-left-object` for a left/removed object region, else its top-level class colour. */
export function boxColour(box: Pick<DrawnBox, 'parent' | 'eventRegion'>): Rgba {
  return box.eventRegion ? BOX_COLOUR.leftObject : classColour(box.parent);
}
/** A box's colour from its top-level class: person, vehicle, animal; anything else, or a class not known, off-white. */
export function classColour(parent: number): Rgba {
  return parent === 1 ? BOX_COLOUR.person : parent === 2 ? BOX_COLOUR.vehicle : parent === 3 ? BOX_COLOUR.animal : BOX_COLOUR.unknown;
}

export function cssColour([r, g, b, a]: Rgba, times = 1) {
  return `rgba(${r}, ${g}, ${b}, ${+(a * times).toFixed(4)})`;
}

/**
 * The label's word: the class's name from `/info.classes` (PERSON, VEHICLE, ANIMAL, a species such as DEER, PACKAGE),
 * OBJECT for a class with no name.
 */
export function labelWord(box: Pick<DrawnBox, 'className'>): string {
  const name = box.className && box.className !== 'unknown' ? box.className : 'object';
  return name.replace(/[_-]+/g, ' ').trim().toUpperCase();
}

/** How long a box's object has been seen, as m:ss, for the label of the box under the pointer or selected. */
export function seenFor(us: number): string {
  const seconds = Math.max(0, Math.floor(us / 1_000_000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

/**
 * Viewing's choices for boxes, including labels on objects that aren't moving. One set for the page's media worker
 * (`setBoxStyle`); the box lab passes its own.
 */
export type BoxStyle = {
  readonly still: 'faint' | 'shown' | 'hidden';
  readonly stillLabels: 'off' | 'on';
  readonly label: 'class' | 'confidence';
  readonly tiles: 'from-320' | 'never';
};
export const DEFAULT_BOX_STYLE: BoxStyle = { still: 'faint', stillLabels: 'off', label: 'class', tiles: 'from-320' };
let style: BoxStyle = DEFAULT_BOX_STYLE;
export function setBoxStyle(next: Partial<BoxStyle> | null | undefined) { style = { ...DEFAULT_BOX_STYLE, ...next }; }

/**
 * Where a canvas's boxes go: its size in device pixels and how many device pixels a CSS pixel is; the part of the
 * picture it draws (a zoom, a cropped grid tile) or null for the whole; for a camera in Fill, the part of the canvas that
 * shows (as fractions of the canvas, which holds the whole picture there), else null; and whether it is a tile.
 */
export type BoxSurface = {
  /** The canvas in device pixels: where boxes are drawn. */
  readonly width: number;
  readonly height: number;
  readonly ratio: number;
  /**
   * The canvas in CSS px as measured, unrounded: the tier and the 480 px label rule come from it. Without it, the
   * device pixels over the ratio (which rounding can move across a threshold).
   */
  readonly css?: { readonly width: number; readonly height: number } | null;
  readonly view: PictureView | null;
  readonly shown: PictureView | null;
  readonly tile: boolean;
};

/**
 * The box under the pointer or selected (the box lab shows it): a fill, a full label, a thicker
 * line when selected. `pts`, the picture's time, for how long the object has been seen; the painter fills it in from
 * the picture it draws when the focus has none.
 */
export type BoxFocus = { readonly identity: string; readonly selected: boolean; readonly pts?: number; readonly zone?: string };

/** Whether two focuses draw the same: the same box, selected or not, zone and time. */
export function sameFocus(a: BoxFocus | null, b: BoxFocus | null): boolean {
  return a === b || (!!a && !!b && a.identity === b.identity && a.selected === b.selected && a.zone === b.zone && a.pts === b.pts);
}

export type LabelSide = 'above' | 'above-right' | 'inside' | 'below';
/** The order a label's places are tried in, after the one it had on the last picture. */
export const LABEL_SIDES: readonly LabelSide[] = ['above', 'above-right', 'inside', 'below'];

/** A label tab: its text, place and size, its ink's opacity, and the opacity the whole tab is drawn at (faint like its box). */
export type LaidLabel = { readonly text: string; readonly side: LabelSide; readonly rect: Rect; readonly size: number; readonly ink: number; readonly alpha: number };
export type Notch = { readonly edge: 'left' | 'right' | 'top' | 'bottom'; readonly rect: Rect };
/** One box as laid out, in CSS px from the canvas's top left. */
export type LaidBox = {
  readonly box: DrawnBox;
  readonly rect: Rect;
  readonly colour: Rgba;
  /** Line width, CSS px. */
  readonly line: number;
  readonly alpha: number;
  readonly faint: boolean;
  /** In the events player, a track that is not the event's: faint and unlabelled (unless under the pointer). */
  readonly other: boolean;
  readonly dashed: boolean;
  readonly focused: boolean;
  readonly selected: boolean;
  label: LaidLabel | null;
  stub: Rect | null;
  readonly notch: Notch | null;
  /**
   * Wholly outside the part that shows (a framed tile's window, or the canvas): no label, fill, halo or line, so a
   * snapped line cannot reach into a frame and nothing is spent on a box a zoom leaves off the canvas.
   */
  readonly outside: boolean;
};
export type BoxLayout = {
  readonly tier: BoxTier | null;
  /** The label size, or null when only a focused box is labelled. */
  readonly labels: 'm' | 'l' | null;
  /** In drawing order: the largest first, so a small far object is drawn over a large near one. */
  readonly items: LaidBox[];
  /** Each labelled box's label place, or its stub, by identity, for the next picture. */
  readonly sides: Map<string, LabelSide | 'stub'>;
};

const EMPTY = (tier: BoxTier | null): BoxLayout => ({ tier, labels: null, items: [], sides: new Map() });
const area = (rect: Rect) => rect[2] * rect[3];
const overlap = (a: Rect, b: Rect) => a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3];

/** Text width at `size` CSS px, bold, without letter spacing. */
export type Measure = (text: string, size: number) => number;

export type LayoutOptions = {
  readonly exclude?: readonly Rect[];
  readonly style?: BoxStyle;
  /**
   * Each box's label place on the last picture, or its stub: a place is kept while it still fits, and a stub needs
   * `stubRoom` more before its label goes inside, so labels do not flip back and forth.
   */
  readonly previous?: ReadonlyMap<string, LabelSide | 'stub'>;
  readonly focus?: BoxFocus | null;
  /**
   * The events player's event: its tracks by ID. Any other track's box is drawn faint (45 %, a line
   * 1 px thinner) and unlabelled unless it is under the pointer. Null or absent: every box as usual.
   */
  readonly event?: ReadonlySet<string> | null;
};

/**
 * Every box's place, colour, line, label, stub and notch for one picture on one canvas.
 *
 * - The tier comes from the width the whole picture is drawn at (the canvas's CSS width over the view's width); none
 *   under 320 px, and none in a tile when the owner chose "never in the grid".
 * - Boxes of objects not moving are faint (45 %, a line 1 px thinner, their label at the same 45 %), shown as any other, or left out. In the events player, tracks that are not the event's are faint too,
 *   and unlabelled.
 * - A box is never smaller than the tier's minimum either way, centred on the object.
 * - Labels, smallest box first: the place it had on the last picture if it still fits, else above at the left, above at
 *   the right, inside at the top left of the part of the box that shows (when that part is at least 1.6 labels tall),
 *   below at the left; clamped sideways inside the part that shows, never over another label. When none fits, an
 *   8 × 4 px stub at the box's top left.
 * - A number follows the word when two or more labelled objects of one class are on screen (the model's number).
 * - A cropped tile, or a camera in Fill, marks a moving object wholly outside the part in view with a notch on that edge.
 */
export function layoutBoxes(boxes: readonly DrawnBox[], surface: BoxSurface, measure: Measure, options: LayoutOptions = {}): BoxLayout {
  const choice = options.style ?? style;
  const ratio = surface.ratio > 0 ? surface.ratio : 1;
  const cw = surface.width / ratio, ch = surface.height / ratio;
  const view = surface.view ?? { x: 0, y: 0, w: 1, h: 1 };
  if (!(cw > 0) || !(ch > 0) || !(view.w > 0) || !(view.h > 0)) return EMPTY(null);
  const measured = surface.css && surface.css.width > 0 ? surface.css.width : cw;
  const tier = boxTier(measured / view.w);
  if (!tier || !boxes.length || (surface.tile && choice.tiles === 'never')) return EMPTY(tier);
  const shown: Rect = surface.shown
    ? [surface.shown.x * cw, surface.shown.y * ch, surface.shown.w * cw, surface.shown.h * ch]
    : [0, 0, cw, ch];
  // A crop marks what it leaves out; a zoom, which the person chose, doesn't.
  const marksOutside = surface.shown !== null || (surface.tile && surface.view !== null);
  const labels = labelTier(tier, (surface.shown?.w ?? 1) * measured);
  const focus = options.focus ?? null;
  const minimum = BOX.min[tier];
  const stroke = BOX.stroke[tier];

  const items: LaidBox[] = [];
  for (const box of boxes) {
    if (box.still && choice.still === 'hidden') continue;
    const other = !!options.event && !options.event.has(box.identity) && !options.event.has(box.trackId);
    const faint = (box.still && choice.still === 'faint') || other;
    let x = (box.x - view.x) / view.w * cw, y = (box.y - view.y) / view.h * ch;
    let w = box.width / view.w * cw, h = box.height / view.h * ch;
    // Outside or not is the detection's own rectangle, before the minimum size: padding never brings a box wholly
    // outside the part that shows into it, and its notch is where the object is. Only a box at
    // least partly shown gets the minimum size; one wholly outside keeps its own rectangle for layout and the sort.
    const own: Rect = [x, y, w, h];
    const outside = !overlap(own, shown);
    if (!outside && w < minimum) { x -= (minimum - w) / 2; w = minimum; }
    if (!outside && h < minimum) { y -= (minimum - h) / 2; h = minimum; }
    const rect: Rect = [x, y, w, h];
    const focused = focus?.identity === box.identity;
    const selected = focused && focus!.selected;
    items.push({
      box, rect, colour: boxColour(box), line: (faint ? Math.max(1, stroke - 1) : stroke) + (selected ? 1 : 0),
      alpha: box.opacity * (faint ? BOX.stillAlpha : 1), faint, other, dashed: box.dashed, focused, selected,
      label: null, stub: null, notch: marksOutside && !box.still && outside ? notchFor(own, shown) : null,
      outside,
    });
  }
  // Larger first, smaller on top; the identity settles ties so the order never depends on the model's.
  items.sort((a, b) => area(b.rect) - area(a.rect) || (a.box.identity < b.box.identity ? -1 : a.box.identity > b.box.identity ? 1 : 0));

  // Focus lets a still box or another event's track show its label.
  const labelled = items.filter((item) => !item.outside
    && (item.focused || (!item.other && (!item.box.still || choice.stillLabels === 'on'))));

  const sides = new Map<string, LabelSide | 'stub'>();
  const size = tier === 'l' ? 'l' : 'm';
  const lh = BOX.labelH[size], fs = BOX.labelSize[size];
  const tabWidth = (text: string) => measure(text, fs) + fs * BOX.tracking * text.length + 2 * BOX.labelPad;
  const placed: Rect[] = [...options.exclude ?? []];
  const order = labelled.filter((item) => labels !== null || item.focused).reverse();
  // Numbers go on while two or more of a class may be labelled; those left with fewer drawn lose them afterwards.
  const perClass = new Map<number, number>();
  for (const item of order) perClass.set(item.box.classCode, (perClass.get(item.box.classCode) ?? 0) + 1);
  const numbered: { item: LaidBox; text: string; rectFor: (side: LabelSide, width: number) => Rect }[] = [];
  for (const item of order) {
    const { box } = item;
    const [x, y, w, h] = item.rect;
    const word = labelWord(box);
    let rest = '';
    if (choice.label === 'confidence' && !box.eventRegion) rest += ` ${Math.round(box.confidence * 100)}%`;
    if (item.focused) {
      if (focus?.pts !== undefined) rest += ` · ${seenFor(focus.pts - box.firstUs)}`;
      if (focus?.zone) rest += ` · ${focus.zone}`;
    }
    const withNumber = (perClass.get(box.classCode) ?? 0) > 1;
    const text = withNumber ? `${word} ${box.number}${rest}` : `${word}${rest}`;
    const tw = tabWidth(text);
    // Inside goes at the top left of the part of the box that shows: zoomed in close, a box can be larger than the
    // view, and its name stays at the top of what shows rather than above it, out of sight.
    const top = Math.max(y, shown[1]);
    const visibleHeight = Math.min(y + h, shown[1] + shown[3]) - top;
    /** A tab `width` wide at `side`, clamped sideways inside the part that shows. */
    const rectFor = (side: LabelSide, width: number): Rect => {
      const lx = side === 'above-right' ? x + w - width : side === 'inside' ? Math.max(x, shown[0]) : x;
      const ly = side === 'above' || side === 'above-right' ? y - lh : side === 'inside' ? top : y + h;
      return [Math.max(shown[0], Math.min(shown[0] + shown[2] - width, lx)), ly, width, lh];
    };
    const before = options.previous?.get(box.identity);
    const inside = lh * BOX.insideLabels + (before === 'stub' ? BOX.stubRoom : 0);
    const fits = (side: LabelSide, rect: Rect) => rect[0] >= shown[0] - 1e-6 && rect[1] >= shown[1] - 1e-6 &&
      rect[0] + rect[2] <= shown[0] + shown[2] + 1e-6 && rect[1] + rect[3] <= shown[1] + shown[3] + 1e-6 &&
      (side !== 'inside' || visibleHeight >= inside) && !placed.some((other) => overlap(other, rect));
    let label: LaidLabel | null = null;
    for (const side of before && before !== 'stub' ? [before, ...LABEL_SIDES] : LABEL_SIDES) {
      const rect = rectFor(side, tw);
      if (fits(side, rect)) {
        // Under the pointer or selected, a faint box's label is drawn at full strength, so the expanded text reads.
        label = { text, side, rect, size: fs, ink: box.dashed ? BOX.estimatedInk : 1, alpha: item.focused ? box.opacity : item.alpha };
        break;
      }
    }
    if (label) {
      item.label = label;
      placed.push(label.rect);
      sides.set(box.identity, label.side);
      if (withNumber) numbered.push({ item, text: `${word}${rest}`, rectFor });
    } else {
      sides.set(box.identity, 'stub');
      const stub: Rect = [
        Math.max(shown[0], Math.min(shown[0] + shown[2] - BOX.stubW, x)),
        Math.max(shown[1], Math.min(shown[1] + shown[3] - BOX.stubH, y)),
        BOX.stubW, BOX.stubH,
      ];
      if (!options.exclude?.some((rect) => overlap(rect, stub))) item.stub = stub;
    }
  }
  // A number shows only where two or more labels of its class are drawn (17.2), and stays the track's own: a label
  // left alone in its class loses it, its tab shorter from the side it is anchored at (so it covers no more).
  const drawn = new Map<number, number>();
  for (const item of order) if (item.label) drawn.set(item.box.classCode, (drawn.get(item.box.classCode) ?? 0) + 1);
  for (const { item, text, rectFor } of numbered) {
    if ((drawn.get(item.box.classCode) ?? 0) > 1) continue;
    item.label = { ...item.label!, text, rect: rectFor(item.label!.side, tabWidth(text)) };
  }
  return { tier, labels, items, sides };
}

/** How far past a box's line a press still hits it, in CSS px: a mouse or pen, and a finger. */
export const HIT_PAD = { mouse: 6, touch: 10 } as const;

/**
 * The box a press at `x`, `y` (CSS px from the canvas's top left) is for, or null: a label or stub
 * first, the one drawn on top; then a box the point is inside, the smallest if several (the one drawn on top on a
 * tie); only then a box whose padding (`pad` CSS px round its line) the point is in, the nearest (the smallest on a
 * tie), so a press inside one box never goes to a neighbour's padding. A box wholly outside the part that shows takes
 * no press.
 */
export function hitBox(layout: BoxLayout, x: number, y: number, pad: number): LaidBox | null {
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  const within = ([rx, ry, rw, rh]: Rect, by = 0) => x >= rx - by && x <= rx + rw + by && y >= ry - by && y <= ry + rh + by;
  const items = layout.items.filter((item) => !item.outside);
  // Labels and stubs are drawn over every box, later ones over earlier ones.
  for (let i = items.length - 1; i >= 0; i--) {
    const { label, stub } = items[i];
    if ((label && within(label.rect)) || (stub && within(stub))) return items[i];
  }
  let inside: LaidBox | null = null;
  for (const item of items) if (within(item.rect) && (!inside || area(item.rect) <= area(inside.rect))) inside = item;
  if (inside) return inside;
  let near: LaidBox | null = null;
  let nearest = Infinity;
  for (const item of items) {
    if (!within(item.rect, pad)) continue;
    const [rx, ry, rw, rh] = item.rect;
    const distance = Math.hypot(Math.max(rx - x, 0, x - rx - rw), Math.max(ry - y, 0, y - ry - rh));
    if (distance > pad) continue;
    if (distance < nearest || (distance === nearest && near && area(item.rect) < area(near.rect))) {
      near = item;
      nearest = distance;
    }
  }
  return near;
}

/**
 * What a press on a box found: the track's identity (its first ID), the ID it has at this picture, and the picture's
 * time when the view knows it.
 */
/** A canvas as the page saw it at a press: its size in CSS px and the part of the picture it showed (a zoom), or null. */
export type HitGeometry = { readonly width: number; readonly height: number; readonly view: PictureView | null };

/** Whether a drawing was made at `geometry`: its size within a CSS pixel (canvas pixels are whole), the same view. */
export function sameGeometry(drawn: HitGeometry, geometry: HitGeometry): boolean {
  if (Math.abs(drawn.width - geometry.width) > 1 || Math.abs(drawn.height - geometry.height) > 1) return false;
  const a = drawn.view, b = geometry.view;
  if (!a || !b) return a === b;
  return Math.abs(a.x - b.x) < 1e-6 && Math.abs(a.y - b.y) < 1e-6 && Math.abs(a.w - b.w) < 1e-6 && Math.abs(a.h - b.h) < 1e-6;
}

export type BoxHit = { readonly identity: string; readonly trackId: string; readonly ptsUs?: number | null };

/**
 * What the media worker says of a press: the box it is on, a confirmed miss (the drawing on screen
 * at the press had no box there), or unanswered (no answer in time, the lane or view closed, the drawing on screen at
 * the press no longer kept, or the press made at another size or view than that drawing).
 */
export type HitAnswer =
  | { readonly kind: 'box'; readonly hit: BoxHit }
  | { readonly kind: 'miss' }
  | { readonly kind: 'unanswered' };

export const HIT_MISS: HitAnswer = { kind: 'miss' };
export const HIT_UNANSWERED: HitAnswer = { kind: 'unanswered' };

/** How many drawings of a canvas are kept for presses made before the latest one. */
export const KEPT_DRAWINGS = 16;

/**
 * The time a press or a drawing is stamped with: ms since the epoch, as `performance.timeOrigin + performance.now()`,
 * which the page and the media worker read alike (a pointer event's is `performance.timeOrigin + event.timeStamp`).
 */
export function sharedNow(): number {
  return performance.timeOrigin + performance.now();
}

/** The notch on a framed tile's edge for a box wholly outside the part that shows, or null when any of it shows. */
export function notchFor(rect: Rect, shown: Rect): Notch | null {
  const [x, y, w, h] = rect;
  const [sx, sy, sw, sh] = shown;
  const along = (centre: number, from: number, length: number) =>
    Math.max(from, Math.min(from + length - BOX.notchLength, centre - BOX.notchLength / 2));
  if (x + w <= sx) return { edge: 'left', rect: [sx, along(y + h / 2, sy, sh), BOX.notch, BOX.notchLength] };
  if (x >= sx + sw) return { edge: 'right', rect: [sx + sw - BOX.notch, along(y + h / 2, sy, sh), BOX.notch, BOX.notchLength] };
  if (y + h <= sy) return { edge: 'top', rect: [along(x + w / 2, sx, sw), sy, BOX.notchLength, BOX.notch] };
  if (y >= sy + sh) return { edge: 'bottom', rect: [along(x + w / 2, sx, sw), sy + sh - BOX.notch, BOX.notchLength, BOX.notch] };
  return null;
}

/**
 * An edge in device pixels, put where a line `line` device px wide covers whole pixels: on a pixel's centre for an odd
 * width (1, 3, 5 px; 1.5 px at 1×), on a pixel boundary for an even one. The pixel the edge falls in is then covered
 * whole by the line, so the line is crisp and the probe knows exactly which pixel carries it.
 */
export function snapEdge(edge: number, line: number) {
  return Math.floor(line) % 2 === 1 ? Math.floor(edge) + 0.5 : Math.round(edge);
}

/** What was drawn on one picture, for the view's counters. */
export type BoxCounts = {
  drawn: number; faint: number; dashed: number; labels: number; stubs: number; notches: number;
  /** The tier the picture's boxes are drawn at, or null when it draws none. */
  tier: BoxTier | null;
};
export const NO_BOXES: BoxCounts = { drawn: 0, faint: 0, dashed: 0, labels: 0, stubs: 0, notches: 0, tier: null };
/** What `BoxPainter.draw` drew: its counts, and the boxes as laid out (`drawnOf` tells which reached the canvas). */
export type BoxDrawing = BoxCounts & { readonly items: readonly LaidBox[] };

/**
 * Whether two layouts put the same thing on the canvas: the same boxes, places, lines, labels and notches, leaving out
 * what is wholly outside the part that shows and has no notch (nothing of it is drawn).
 */
export function sameDrawing(a: readonly LaidBox[], b: readonly LaidBox[]) {
  const shows = (items: readonly LaidBox[]) => JSON.stringify(items.filter((item) => !item.outside || item.notch));
  return a === b || shows(a) === shows(b);
}

/** The boxes of a drawing that reached the canvas (not wholly outside the part that shows), by track ID, and faint or not. */
export function drawnOf(items: readonly LaidBox[]): { id: string; faint: boolean }[] {
  return items.filter((item) => !item.outside).map((item) => ({ id: item.box.trackId, faint: item.faint }));
}

/**
 * One box as drawn, for tests (the probe): where it is in the picture (fractions: left, top, width, height) and on the
 * canvas (device pixels, as snapped), its line width and halo (device px), corner radius, opacity, colour, dash and
 * gap (device px) when estimated; its label tab, stub and notch on the canvas, each with the pixel the probe reads.
 */
export type DrawnBoxPlace = {
  identity: string;
  picture: Rect;
  canvas: Rect;
  line: number;
  halo: number;
  radius: number;
  alpha: number;
  colour: Rgba;
  dashed: boolean;
  dash: [number, number] | null;
  /** Its tab: text, side, place, the pixel the probe reads, and the opacity it was drawn at. */
  label: { text: string; side: LabelSide; canvas: Rect; point: [number, number]; alpha: number } | null;
  stub: Rect | null;
  notch: { edge: Notch['edge']; canvas: Rect; point: [number, number] } | null;
  /** Whether its line was drawn: not for a box wholly outside the part that shows. */
  outline: boolean;
};

function roundedRect(context: CanvasContext, x: number, y: number, w: number, h: number, r: number) {
  context.beginPath();
  context.moveTo(x + r, y);
  context.arcTo(x + w, y, x + w, y + h, r);
  context.arcTo(x + w, y + h, x, y + h, r);
  context.arcTo(x, y + h, x, y, r);
  context.arcTo(x, y, x + w, y, r);
  context.closePath();
}

/** A label tab joined to its box: square on the side that meets the box, rounded on the other. */
function tabPath(context: CanvasContext, [x, y, w, h]: Rect, side: LabelSide, r: number) {
  context.beginPath();
  if (side === 'above' || side === 'above-right') {
    context.moveTo(x, y + h);
    context.arcTo(x, y, x + w, y, r);
    context.arcTo(x + w, y, x + w, y + h, r);
    context.lineTo(x + w, y + h);
  } else if (side === 'below') {
    context.moveTo(x, y);
    context.lineTo(x + w, y);
    context.arcTo(x + w, y + h, x, y + h, r);
    context.arcTo(x, y + h, x, y, r);
  } else {
    // Inside, at the top left: the box's own corner, and the far bottom corner rounded.
    context.moveTo(x, y);
    context.lineTo(x + w, y);
    context.arcTo(x + w, y + h, x, y + h, r);
    context.lineTo(x, y + h);
  }
  context.closePath();
}

const snapRect = ([x, y, w, h]: Rect, ratio: number): Rect => {
  const x0 = Math.round(x * ratio), y0 = Math.round(y * ratio);
  return [x0, y0, Math.round((x + w) * ratio) - x0, Math.round((y + h) * ratio) - y0];
};

/**
 * Draws a layout on the canvas, in the canvas's own pixels (`ratio` device px a CSS px), and puts the context back:
 * every box's halo and line, largest first, with its notch; then the labels and stubs over them all. `places`, when
 * given, is filled with each box drawn.
 */
export function paintLayout(context: CanvasContext, layout: BoxLayout, ratio: number, places?: DrawnBoxPlace[]) {
  if (places) places.length = 0;
  if (!layout.items.length) return;
  const k = ratio > 0 ? ratio : 1;
  const halo = cssColour(BOX_COLOUR.halo);
  for (const item of layout.items) {
    const L = item.line * k;
    const x0 = snapEdge(item.rect[0] * k, L), y0 = snapEdge(item.rect[1] * k, L);
    const x1 = Math.max(x0 + 1, snapEdge((item.rect[0] + item.rect[2]) * k, L));
    const y1 = Math.max(y0 + 1, snapEdge((item.rect[1] + item.rect[3]) * k, L));
    const w = x1 - x0, h = y1 - y0;
    const r = Math.min(BOX.radius * k, w / 2, h / 2);
    const dash: [number, number] | null = item.dashed ? [(BOX.dash * item.line / 2 + 2) * k, (BOX.gap * item.line / 2 + 1) * k] : null;
    context.globalAlpha = item.alpha;
    if (!item.outside) {
      if (item.focused) {
        context.fillStyle = cssColour(item.colour, BOX.hoverFill);
        roundedRect(context, x0, y0, w, h, r);
        context.fill();
      }
      context.setLineDash(dash ?? []);
      context.lineWidth = L + 2 * BOX.halo * k;
      context.strokeStyle = halo;
      roundedRect(context, x0, y0, w, h, r);
      context.stroke();
      context.lineWidth = L;
      context.strokeStyle = cssColour(item.colour);
      context.stroke();
      if (dash) context.setLineDash([]);
    }
    let notch: DrawnBoxPlace['notch'] = null;
    if (item.notch) {
      const [nx, ny, nw, nh] = snapRect(item.notch.rect, k);
      const edge = Math.max(1, Math.round(BOX.halo * k));
      context.globalAlpha = item.box.opacity;
      context.fillStyle = halo;
      context.fillRect(nx - edge, ny - edge, nw + 2 * edge, nh + 2 * edge);
      context.fillStyle = cssColour(item.colour);
      context.fillRect(nx, ny, nw, nh);
      notch = { edge: item.notch.edge, canvas: [nx, ny, nw, nh], point: [Math.floor(nx + nw / 2), Math.floor(ny + nh / 2)] };
    }
    places?.push({
      identity: item.box.identity, picture: [item.box.x, item.box.y, item.box.width, item.box.height], canvas: [x0, y0, w, h],
      line: L, halo: BOX.halo * k, radius: r, alpha: item.alpha, colour: item.colour, dashed: item.dashed, dash, label: null, stub: null, notch,
      outline: !item.outside,
    });
  }
  const placeOf = new Map(places?.map((place) => [place.identity, place]));
  context.textBaseline = 'middle';
  const spacing = 'letterSpacing' in context;
  for (const item of layout.items) {
    const place = placeOf.get(item.box.identity);
    context.globalAlpha = item.alpha;
    if (item.stub) {
      const stub = snapRect(item.stub, k);
      context.fillStyle = cssColour(item.colour);
      context.fillRect(...stub);
      if (place) place.stub = stub;
    }
    const label = item.label;
    if (!label) continue;
    const rect = snapRect(label.rect, k);
    context.globalAlpha = label.alpha;
    context.fillStyle = cssColour(item.colour);
    tabPath(context, rect, label.side, BOX.radius * k);
    context.fill();
    context.fillStyle = cssColour(BOX_COLOUR.ink, label.ink);
    context.font = `700 ${label.size * k}px ${BOX_FONT}`;
    if (spacing) context.letterSpacing = `${(label.size * BOX.tracking * k).toFixed(2)}px`;
    context.fillText(label.text, rect[0] + BOX.labelPad * k, rect[1] + rect[3] / 2 + 0.5 * k);
    if (place) {
      // Between the tab's edge and its text, half-way down: the tab's colour alone.
      place.label = { text: label.text, side: label.side, canvas: rect, point: [Math.floor(rect[0] + BOX.labelPad * k / 2), Math.floor(rect[1] + rect[3] / 2)], alpha: label.alpha };
    }
  }
  if (spacing) context.letterSpacing = '0px';
  context.globalAlpha = 1;
}

/** Counts a layout for the view's counters. */
export function countLayout(layout: BoxLayout): BoxCounts {
  const counts: BoxCounts = { ...NO_BOXES, tier: layout.tier };
  for (const item of layout.items) {
    counts.drawn++;
    if (item.faint) counts.faint++;
    if (item.dashed) counts.dashed++;
    if (item.label) counts.labels++;
    if (item.stub) counts.stubs++;
    if (item.notch) counts.notches++;
  }
  return counts;
}

/** One drawing a canvas keeps for presses: when it was drawn, its layout (null: cleared), size, view and picture time. */
type KeptDrawing = {
  readonly at: number;
  readonly layout: BoxLayout | null;
  readonly width: number;
  readonly height: number;
  readonly view: PictureView | null;
  readonly pts: number | null;
};

/** The drawing on the canvas at `at`: the latest drawn at or before it, or undefined. */
function drawingAt(drawings: readonly KeptDrawing[], at: number): KeptDrawing | undefined {
  for (let index = drawings.length - 1; index >= 0; index--) if (drawings[index].at <= at) return drawings[index];
  return undefined;
}

/**
 * The boxes of one canvas: where it is (its device pixel ratio, the part a framed tile shows, whether it is a tile) and
 * its labels' places on the last picture, which the next picture keeps while they fit. One per canvas.
 */
export class BoxPainter {
  ratio = 1;
  /** The canvas's measured size in CSS px, for the tier and the label rule; null: its pixels over the ratio. */
  css: { width: number; height: number } | null = null;
  shown: PictureView | null = null;
  tile = false;
  /** No box is drawn, whatever the settings say: an enhanced picture is over this one, or compared with it. */
  hidden = false;
  focus: BoxFocus | null = null;
  /** The events player's event, by its tracks' IDs: other tracks faint and unlabelled. Null: every box as usual. */
  event: ReadonlySet<string> | null = null;
  private sides = new Map<string, LabelSide | 'stub'>();
  /**
   * The last `KEPT_DRAWINGS` drawings, oldest first, for presses (`hit`): each one's layout (null for a canvas cleared,
   * `forget`), its canvas in CSS px, the view it was drawn through, its picture's time, and when it was drawn.
   */
  private drawings: KeptDrawing[] = [];
  /** A drawing was let go for a newer one: a press before the oldest kept is not known. */
  private dropped = false;
  /** The clock drawings are stamped with (`sharedNow`); tests set their own. */
  now: () => number = sharedNow;
  private readonly widths = new Map<string, number>();

  /**
   * Lays out and draws `boxes` on the canvas through `view`; `places`, when given, is filled with each box drawn.
   * `pts`, the picture's time, for how long a focused box's object has been seen.
   */
  draw(context: CanvasContext, boxes: readonly DrawnBox[], view: PictureView | null = null, places?: DrawnBoxPlace[], options: { style?: BoxStyle; pts?: number; exclude?: readonly Rect[] } = {}): BoxDrawing {
    const { width, height } = context.canvas;
    const layout = this.layout(context, boxes, view, options);
    this.sides = layout.sides;
    const ratio = this.ratio > 0 ? this.ratio : 1;
    this.keep({ at: this.now(), layout, width: width / ratio, height: height / ratio, view: view && { ...view }, pts: options.pts ?? null });
    paintLayout(context, layout, this.ratio, places);
    return { ...countLayout(layout), items: layout.items };
  }

  /**
   * The boxes `draw` would lay out for `boxes` now, as `BoxDrawing.items`, with nothing drawn or kept: `sameDrawing`
   * tells whether they would change what is on the canvas.
   */
  laidOut(context: CanvasContext, boxes: readonly DrawnBox[], view: PictureView | null = null, options: { style?: BoxStyle; pts?: number; exclude?: readonly Rect[] } = {}): readonly LaidBox[] {
    return this.layout(context, boxes, view, options).items;
  }

  private layout(context: CanvasContext, boxes: readonly DrawnBox[], view: PictureView | null, options: { style?: BoxStyle; pts?: number; exclude?: readonly Rect[] }) {
    const { width, height } = context.canvas;
    const surface: BoxSurface = { width, height, ratio: this.ratio, css: this.css, view, shown: this.shown, tile: this.tile };
    const focus = this.focus && this.focus.pts === undefined && options.pts !== undefined ? { ...this.focus, pts: options.pts } : this.focus;
    return layoutBoxes(this.hidden ? [] : boxes, surface, (text, size) => this.measure(context, text, size),
      { style: options.style, previous: this.sides, focus, event: this.event, exclude: options.exclude });
  }

  /**
   * What a press at `x`, `y` (fractions of the canvas, 0 to 1 across and down) is on, in the drawing that was on the
   * canvas at `at` (`sharedNow`'s clock; null: the latest), with `touch` for a finger's wider padding (`hitBox`).
   * `against`, the canvas's size and view as the page saw them at the press. Unanswered when that drawing is no longer
   * kept, or was made at another size or through another view. A canvas
   * cleared, or never drawn before the press, is a miss.
   */
  hit(x: number, y: number, touch: boolean, against: HitGeometry | null = null, at: number | null = null): HitAnswer {
    const drawing = at === null ? this.drawings.at(-1) : drawingAt(this.drawings, at);
    if (!drawing) return at !== null && this.dropped ? HIT_UNANSWERED : HIT_MISS;
    if (!drawing.layout) return HIT_MISS;
    if (against && !sameGeometry(drawing, against)) return HIT_UNANSWERED;
    const item = hitBox(drawing.layout, x * drawing.width, y * drawing.height, touch ? HIT_PAD.touch : HIT_PAD.mouse);
    return item ? { kind: 'box', hit: { identity: item.box.identity, trackId: item.box.trackId, ptsUs: drawing.pts } } : HIT_MISS;
  }
  /** The canvas was cleared: a drawing with no boxes, so a press made after it is a miss until boxes are drawn. */
  forget() {
    this.keep({ at: this.now(), layout: null, width: 0, height: 0, view: null, pts: null });
  }

  private keep(drawing: KeptDrawing) {
    this.drawings.push(drawing);
    if (this.drawings.length > KEPT_DRAWINGS) {
      this.drawings.shift();
      this.dropped = true;
    }
  }


  /**
   * Whether this canvas draws boxes at all through `view`: the whole picture drawn at least 320 CSS px wide (a tier),
   * and not a grid tile while the owner keeps boxes out of the grid. A canvas that draws none holds no live picture.
   */
  drawsAny(canvasWidth: number, view: PictureView | null = null, choice: BoxStyle = style): boolean {
    const ratio = this.ratio > 0 ? this.ratio : 1;
    const measured = this.css && this.css.width > 0 ? this.css.width : canvasWidth / ratio;
    const w = view?.w ?? 1;
    return w > 0 && boxTier(measured / w) !== null && !(this.tile && choice.tiles === 'never');
  }

  /**
   * Takes a canvas's new size: its ratio (kept when not given) and its measured CSS size (none given: its pixels over
   * the ratio). Whether its boxes are drawn differently for it, when its pixels stay the same.
   */
  resized(size: { ratio?: number; css?: { width: number; height: number } }) {
    const ratio = size.ratio ?? this.ratio;
    const css = size.css ?? null;
    const changed = ratio !== this.ratio || css?.width !== this.css?.width || css?.height !== this.css?.height;
    this.ratio = ratio;
    this.css = css ? { width: css.width, height: css.height } : null;
    return changed;
  }

  private measure(context: CanvasContext, text: string, size: number) {
    const key = `${size}|${text}`;
    let width = this.widths.get(key);
    if (width === undefined) {
      const k = this.ratio > 0 ? this.ratio : 1;
      context.font = `700 ${size * k}px ${BOX_FONT}`;
      if ('letterSpacing' in context) context.letterSpacing = '0px';
      width = context.measureText(text).width / k;
      if (this.widths.size > 256) this.widths.clear();
      this.widths.set(key, width);
    }
    return width;
  }
}

/** A place whose drawing was scaled with the canvas's bitmap (`sx`, `sy` times), moved with it. */
export function scalePlace(place: DrawnBoxPlace, sx: number, sy: number) {
  const scale = ([x, y, w, h]: Rect): Rect => [x * sx, y * sy, w * sx, h * sy];
  const point = ([x, y]: [number, number]): [number, number] => [Math.floor(x * sx), Math.floor(y * sy)];
  place.canvas = scale(place.canvas);
  if (place.label) place.label = { ...place.label, canvas: scale(place.label.canvas), point: point(place.label.point) };
  if (place.stub) place.stub = scale(place.stub);
  if (place.notch) place.notch = { ...place.notch, canvas: scale(place.notch.canvas), point: point(place.notch.point) };
}

/** How many pixels that can tell decide a side, the most of them winning. */
const PROBE_VOTES = 3;
/** How many pixels along a side the probe tries before leaving the side out: in practice all of it. */
const PROBE_TRIES = 4096;

/** A pixel the probe reads for one side of a box: under the line, and a little outside and inside it, past the halo. */
export type ProbePoint = { x: number; y: number; outX: number; outY: number; inX: number; inY: number };

/**
 * Where the probe reads each side of a box drawn at `place` (top, right, bottom, left, as the path goes round from the
 * top left corner): a pixel the line covers whole (`snapEdge`), on a solid stretch of a dashed line (the dash runs on
 * round the box from the end of its top left corner, the corners' quarter circles included), as near the middle of the
 * side as that allows and clear of the corners; and pixels just outside and inside the line and its halo, where the
 * canvas must agree with the picture alone. A side with no such pixel has no point.
 */
export function probePoints(place: Pick<DrawnBoxPlace, 'canvas' | 'line' | 'halo' | 'radius' | 'dash'>): (ProbePoint | null)[] {
  return sidePoints(place, 1).map((points) => points[0] ?? null);
}

function sidePoints(place: Pick<DrawnBoxPlace, 'canvas' | 'line' | 'halo' | 'radius' | 'dash'>, most: number): ProbePoint[][] {
  const [x, y, w, h] = place.canvas;
  const { line, halo, radius: r, dash } = place;
  const off = Math.ceil(line / 2 + halo) + 2;
  const arc = Math.PI * r / 2;
  const sw = w - 2 * r, sh = h - 2 * r;
  // Each side: its corner, direction, length, the way out of the box, and how far round the path its straight part starts.
  const sides = [
    { sx: x, sy: y, dx: 1, dy: 0, length: w, ox: 0, oy: -1, from: 0 },
    { sx: x + w, sy: y, dx: 0, dy: 1, length: h, ox: 1, oy: 0, from: sw + arc },
    { sx: x + w, sy: y + h, dx: -1, dy: 0, length: w, ox: 0, oy: 1, from: sw + sh + 2 * arc },
    { sx: x, sy: y + h, dx: 0, dy: -1, length: h, ox: -1, oy: 0, from: 2 * sw + sh + 3 * arc },
  ];
  const margin = Math.max(r, off) + 1;
  return sides.map(({ sx, sy, dx, dy, length, ox, oy, from }) => {
    const points: ProbePoint[] = [];
    const across = Math.floor(dy === 0 ? sy : sx);
    const start = dx ? sx : sy;
    const middle = length / 2;
    for (let step = 0; step <= middle; step++) {
      for (const sign of step ? [1, -1] : [1]) {
        const along = Math.floor(start + (dx + dy) * (middle + sign * step)) + 0.5;
        const t = (along - start) * (dx + dy);
        if (t < margin || t > length - margin) continue;
        if (dash) {
          const phase = (from + t - r) % (dash[0] + dash[1]);
          if (phase < 0.75 || phase > dash[0] - 0.75) continue;
        }
        const px = dy === 0 ? along - 0.5 : across, py = dy === 0 ? across : along - 0.5;
        points.push({ x: px, y: py, outX: px + ox * off, outY: py + oy * off, inX: px - ox * off, inY: py - oy * off });
        if (points.length >= most) return points;
      }
    }
    return points;
  });
}

/** For tests: what `probeBoxes` found. */
export type BoxProbe = {
  width: number; height: number; view: PictureView | null; ptsUs: number | null;
  /** Device pixels a CSS pixel on this canvas: with `width` and `view`, the boxes' tier. */
  ratio: number;
  /**
   * Whether the picture alone was there to compare with. Without it nothing is told (every box's `ink` is empty and
   * its label's and notch's null): ink is unverified, never taken as drawn.
   */
  reference: boolean;
  /**
   * Per box: each side's yes or no, and how many pixels it passed over as unable to tell, by reason (counts only); its
   * label tab's and notch's colour, yes or no, or null where it has none or it cannot be told.
   */
  /** A live grid tile's: the furthest any picture so far was drawn off the proportions its tile gave it, as a fraction. */
  offProportion?: number;
  boxes: (DrawnBoxPlace & { ink: boolean[]; passed: { drawing: number; alike: number }; labelInk: boolean | null; notchInk: boolean | null })[];
};

/**
 * For tests: the boxes last drawn on a canvas, each with whether its line's ink is on the canvas for each side that
 * lies inside it, its label tab's colour and its notch's, told against `under`, the same picture drawn again without
 * its boxes at the canvas's size: the class colour at the line's opacity over the halo over that same pixel of the
 * picture. Each side is read along its length from the middle outwards (`probePoints`), at pixels where the two
 * drawings agree just outside and inside the line and where a missing line would show, and decided by the first
 * `PROBE_VOTES` of them. Without `under` (no frame kept, or its redraw failed) nothing is told. Picture pixels are read
 * here, inside the media worker; only the yes or no answers and counts leave it.
 */
export function probeBoxes(context: CanvasContext, places: readonly DrawnBoxPlace[], view: PictureView | null, ptsUs: number | null,
  under: CanvasContext | null, ratio = 1): BoxProbe {
  const { width, height } = context.canvas;
  if (!under) {
    return { width, height, view, ptsUs, ratio, reference: false, boxes: places.map((place) => ({ ...place, ink: [], passed: { drawing: 0, alike: 0 }, labelInk: null, notchInk: null })) };
  }
  const read = (x: number, y: number) => {
    if (x < 0 || y < 0 || x >= width || y >= height) return null;
    return context.getImageData(x, y, 1, 1).data;
  };
  const alone = (x: number, y: number) => under.getImageData(x, y, 1, 1).data;
  const differ = (a: ArrayLike<number>, b: ArrayLike<number>) => Math.max(Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1]), Math.abs(a[2] - b[2]));
  let passed = { drawing: 0, alike: 0 };
  /** The colour at `alpha` over the halo at `alpha` (none when `haloed` is false) over the picture's own pixel. */
  const expect = (x: number, y: number, colour: Rgba, alpha: number, haloed: boolean) => {
    const picture = alone(x, y);
    const darken = haloed ? 1 - BOX_COLOUR.halo[3] * alpha : 1;
    const a = colour[3] * alpha;
    const below = [picture[0] * darken, picture[1] * darken, picture[2] * darken];
    return { below, expected: below.map((v, i) => colour[i] * a + v * (1 - a)) };
  };
  const tell = (x: number, y: number, colour: Rgba, alpha: number, haloed: boolean): boolean | null => {
    const pixel = read(x, y);
    if (!pixel) return null;
    const { below, expected } = expect(x, y, colour, alpha, haloed);
    // A missing mark would leave the picture's own pixel (or, without its colour, the halo over it): too near the
    // colour to tell it from one.
    if (differ(below, expected) < 20 || differ(alone(x, y), expected) < 20) {
      passed.alike++;
      return null;
    }
    return differ(pixel, expected) <= 8;
  };
  const sideInk = (point: ProbePoint, place: DrawnBoxPlace): boolean | null => {
    const out = read(point.outX, point.outY), inside = read(point.inX, point.inY);
    if (!read(point.x, point.y) || !out || !inside) return null;
    // Where the two drawings of the picture differ just outside or inside the line (the canvas may draw a frame a
    // little differently from a canvas of its own, or another box or label lies there), the line cannot be told either.
    if (differ(out, alone(point.outX, point.outY)) > 6 || differ(inside, alone(point.inX, point.inY)) > 6) {
      passed.drawing++;
      return null;
    }
    return tell(point.x, point.y, place.colour, place.alpha, true);
  };
  const boxes = places.map((place) => {
    passed = { drawing: 0, alike: 0 };
    // Each side by the first `PROBE_VOTES` pixels that can tell, the most of them deciding (all, when fewer can).
    const ink = !place.outline ? [] : sidePoints(place, PROBE_TRIES).map((points) => {
      const votes: boolean[] = [];
      for (const point of points) {
        const found = sideInk(point, place);
        if (found === null) continue;
        votes.push(found);
        if (votes.length === PROBE_VOTES) break;
      }
      if (!votes.length) return null;
      const yes = votes.filter(Boolean).length;
      return votes.length === PROBE_VOTES ? yes * 2 > votes.length : yes === votes.length;
    }).filter((value): value is boolean => value !== null);
    // A label at its own opacity (a faint box's at 45 %); a notch at the box's fade (only a moving box has one).
    const labelInk = place.label ? tell(place.label.point[0], place.label.point[1], place.colour, place.label.alpha, false) : null;
    const notchInk = place.notch ? tell(place.notch.point[0], place.notch.point[1], place.colour, place.alpha, true) : null;
    return { ...place, ink, passed, labelInk, notchInk };
  });
  return { width, height, view, ptsUs, ratio, reference: true, boxes };
}
