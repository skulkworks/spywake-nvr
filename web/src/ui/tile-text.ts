// The camera's text on a grid tile: which part of the tile it may use, and a canvas of its own over whatever picture the
// tile shows (live, recorded or a still), as in the Mac app (`GridTileText.swift`). The media worker paints a picture up to
// 30 times a second; the text on it changes once a second at most, so it is drawn here, only when what it says or where it
// goes changes, and its canvas is no larger than the words.
import type { Rect } from '../lib/sw/box-paint';
import { expandText, type TextConfig, type TextFrame } from '../lib/sw/text-overlay-format';
import { textFonts } from '../lib/sw/text-font';
import { linesOf, paintText } from '../lib/sw/text-overlays';
import type { PictureBox } from './tile-picture';

/** How often the tiles look whether their text has changed. */
export const TILE_TEXT_MS = 500;
/** Kept free at a tile's top while something stands there, in CSS px. */
export const TILE_TEXT_BAND = 26;
/** Around the words, for their shadow. */
const EDGE = 5;

/** Where the text goes on a tile of `w` by `h` whose picture is at `picture`: on the picture, clear of the tile's own marks. `top` and `bottom`: how far in those there reach. */
export function tileTextArea(picture: PictureBox, w: number, h: number, top: number, bottom = 0): Rect {
  const left = Math.max(0, picture.left), right = Math.min(w, picture.left + picture.width);
  const from = Math.max(0, picture.top, top), to = Math.min(h - bottom, picture.top + picture.height);
  return [left, from, Math.max(0, right - left), Math.max(0, to - from)];
}

/** How far down the badge of what is going on starts, so that it is under the text in the tile's top left corner and the text stays where it is: 0 with none there. */
export function underText(rects: readonly Rect[]): number {
  let under = 0;
  for (const [x, y, , h] of [...rects].sort((a, b) => a[1] - b[1])) if (x < 100 && y < under + TILE_TEXT_BAND) under = Math.max(under, y + h);
  return under;
}

/** From the badges in an open camera's row of buttons to the letters under them, and from those to the labels under the row, in CSS px. The same in the apps (`zoomed-picture.json`). */
export const BADGE_GAP = 20;
/** How tall a badge in that row is (`.chip`), in CSS px. */
const BADGE_HEIGHT = 30;
/** How tall the group of tools in the bar over that picture is drawn (`WindowBar`), in CSS px. */
export const TOOLS_HEIGHT_PX = 32;
/** Where the row's badges end: they stand in the middle of its `height`, which begins at `top`, or alone on its second line (`lines`). */
export const badgesEnd = (top: number, height: number, lines: boolean): number => top + (lines ? height : (height + BADGE_HEIGHT) / 2);

/** The widest label at an open camera's top right (the zoom's), in CSS px. */
const LABEL_WIDTH = 170;
/**
 * Where the zoom's label goes under the text in the top right corner of an open camera's picture, which stays where it is, in
 * the middle between the label and the row's badges: 0 with none there. `picture` is where the picture is, `lines` its text's.
 */
export function underCorner(lines: readonly { readonly rect: Rect; readonly letters: readonly [number, number] }[], [x, y, w, h]: Rect): number {
  return Math.max(0, ...lines.filter(({ rect: [left, top, width, height] }) => left + width > x + w - LABEL_WIDTH && top + height / 2 < y + h / 2)
    .map(({ letters }) => letters[1] + BADGE_GAP));
}

const looks = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;
/** Calls `look` now and then twice a second, with every other tile's on one timer, until the returned function is called. */
export function everyLook(look: () => void): () => void {
  looks.add(look);
  look();
  timer ??= setInterval(() => { for (const each of looks) each(); }, TILE_TEXT_MS);
  return () => {
    looks.delete(look);
    if (looks.size) return;
    clearInterval(timer);
    timer = undefined;
  };
}

/** One tile's text on its canvas. */
export class TileText {
  private drawn = '';
  /** Where the text in the top left corner ends (`underText`). */
  under = 0;

  constructor(private readonly canvas: HTMLCanvasElement) {}

  /** Draws the text of `frame` in `area`, if that isn't what the canvas shows. */
  draw(config: TextConfig | null, frame: TextFrame | null, area: Rect, ratio: number): void {
    const rows = config && frame && area[2] > 0 && area[3] > 0
      ? config.rows.filter(({ enabled }) => enabled).map((row) => [row, expandText(row.template, config, frame)]) : [];
    const key = rows.length ? JSON.stringify([rows, config!.style, area, ratio, textFonts()]) : '';
    if (key === this.drawn) return;
    this.drawn = key;
    this.under = 0;
    const { canvas } = this;
    const context = canvas.getContext('2d');
    const layout = key && context ? linesOf(context, config!, frame!, area) : null;
    canvas.hidden = !layout?.lines.length;
    if (!context || !layout?.lines.length) return;
    this.under = underText(layout.rects);
    const left = Math.floor(Math.min(...layout.rects.map(([x]) => x))) - EDGE;
    const top = Math.floor(Math.min(...layout.rects.map(([, y]) => y))) - EDGE;
    const width = Math.ceil(Math.max(...layout.rects.map(([x, , w]) => x + w))) + EDGE - left;
    const height = Math.ceil(Math.max(...layout.rects.map(([, y, , h]) => y + h))) + EDGE - top;
    const wide = Math.round(width * ratio), high = Math.round(height * ratio);
    // A new size makes a new, clear canvas. The same one is cleared: a clock keeps its size from one second to the next.
    if (canvas.width !== wide || canvas.height !== high) {
      canvas.width = wide;
      canvas.height = high;
    } else {
      context.setTransform(1, 0, 0, 1, 0, 0);
      context.clearRect(0, 0, wide, high);
    }
    Object.assign(canvas.style, { left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px` });
    context.translate(-left * ratio, -top * ratio);
    paintText(context, layout, ratio);
  }
}
