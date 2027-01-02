import type { TextOverlayStyle } from './api';
import { BOX_FONT, type BoxPainter, type Rect } from './box-paint';
import type { CanvasContext } from './decoder';
import { hasRounded, ROUNDED, textFonts, weightOf } from './text-font';
import { expandText, type TextConfig, type TextFrame, type TextRun } from './text-overlay-format';

/** `letters`: how far a capital reaches above and below the line's middle, where it is written. */
type Metrics = { font: string; width: (text: string) => number; letters?: readonly [number, number] };
/** `letters`: what one sees of the line, from where to where: its capitals and digits, or its background. */
type TextLine = { rect: Rect; letters: readonly [number, number]; runs: (TextRun & { advance: number })[]; direction: CanvasDirection; style: TextOverlayStyle; font: string; size: number; pad: number };
type TextLayout = { lines: TextLine[]; rects: Rect[] };
const empty: TextLayout = { lines: [], rects: [] };
const layouts = new WeakMap<CanvasContext, { key: string; layout: TextLayout }>();
/** What the text keeps clear of; `letters` is the height its size goes by, where that isn't the canvas's (a zoomed picture grows, its text doesn't);
 * `rowLeft`, `rowCenter` and `rowRight`: where the first letters at that side begin under a row of buttons over the picture, unless they are further from its edge anyway. */
export type TextInsets = { top: number; right: number; bottom: number; left: number; letters?: number; rowLeft?: number; rowCenter?: number; rowRight?: number };

const graphemes = new Intl.Segmenter('en', { granularity: 'grapheme' });

function elide(runs: TextRun[], max: number, width: Metrics['width']): [TextRun[], number] | null {
  const measure = (parts: TextRun[]) => parts.reduce((sum, { text }) => sum + width(text), 0);
  const full = measure(runs);
  if (full <= max) return [runs, full];
  const ellipsis = width('…');
  if (ellipsis > max) return null;
  const kept: TextRun[] = [];
  let used = 0;
  for (const run of runs) {
    const advance = width(run.text);
    if (used + advance + ellipsis <= max) {
      kept.push(run);
      used += advance;
      continue;
    }
    let prefix = '';
    if (!run.dot) for (const { segment } of graphemes.segment(run.text)) {
      if (used + width(prefix + segment) + ellipsis > max) break;
      prefix += segment;
    }
    if (prefix) { kept.push({ text: prefix }); used += width(prefix); }
    break;
  }
  const last = kept.at(-1);
  if (last && !last.dot) kept[kept.length - 1] = { text: last.text + '…' };
  else kept.push({ text: '…' });
  return [kept, Math.min(max, measure(kept))];
}

function expandedRows(config: TextConfig, frame: TextFrame) {
  return config.rows.filter(({ enabled }) => enabled).map(({ anchor, margin_pct, style, template }) =>
    ({ anchor, margin_pct, style, runs: expandText(template, config, frame) }));
}

export function layoutText(config: TextConfig, frame: TextFrame, visible: Rect,
  measure: (style: TextOverlayStyle, size: number) => Metrics, insets?: TextInsets): TextLine[] {
  return placeText(config.style, expandedRows(config, frame), visible, measure, insets);
}

function placeText(base: TextOverlayStyle, expanded: ReturnType<typeof expandedRows>, visible: Rect,
  measure: (style: TextOverlayStyle, size: number) => Metrics, insets?: TextInsets): TextLine[] {
  const [x, y, w, h] = visible;
  const left = x + (insets?.left ?? 0), right = x + w - (insets?.right ?? 0);
  const top = y + (insets?.top ?? 0), bottom = y + h - (insets?.bottom ?? 0);
  const letters = insets?.letters ?? h;
  const stacks = new Map<string, typeof expanded[number][]>();
  for (const row of expanded) {
    const stack = stacks.get(row.anchor);
    if (stack) stack.push(row);
    else stacks.set(row.anchor, [row]);
  }
  const ordered = [...stacks].map(([anchor, rows]) => ({
    anchor,
    margin: Math.max(4, ...rows.map((row) => letters * row.margin_pct / 100)),
    rows: rows.flatMap((row) => {
      const style = Object.assign({}, base, Object.fromEntries(Object.entries(row.style ?? {}).filter(([, value]) => value != null)));
      const { runs } = row;
      if (!style.opacity_pct || !runs.some(({ text }) => text.trim())) return [];
      const size = Math.max(12, letters * style.size_pct / 100);
      const edge = style.edge === 'shadow' ? 3 : style.edge === 'outline' ? 1 : 0;
      const pad = edge + (style.background === 'box' ? size * 0.35 : 0);
      const height = size * 1.2 + 2 * (edge + (style.background === 'box' ? size * 0.15 : 0));
      const metrics = measure(style, size), [above, below] = metrics.letters ?? [size * 0.36, size * 0.36];
      const seen = style.background === 'box' ? [0, height] as const : [height / 2 - above, height / 2 + below] as const;
      return [{ style, runs, size, pad, height, ...metrics, seen, order: expanded.indexOf(row) }];
    }),
  })).filter(({ rows }) => rows.length).sort((a, b) => a.rows[0].order - b.rows[0].order);
  const result: TextLine[] = [];
  for (const { anchor, margin, rows } of ordered) {
    const [vertical, horizontal] = anchor.split('_');
    const row = vertical !== 'top' ? undefined : horizontal === 'left' ? insets?.rowLeft : horizontal === 'right' ? insets?.rowRight : insets?.rowCenter;
    const low = row !== undefined ? Math.max(top + margin, y + row - rows[0].seen[0]) : top + margin, high = bottom - margin;
    const start = left + margin, end = right - margin, center = (start + end) / 2;
    for (let count = rows.length; count > 0; count--) {
      const prefix = rows.slice(0, count);
      const height = prefix.reduce((sum, row) => sum + row.height, 4 * (count - 1));
      if (height > high - low || end <= start) continue;
      let cursor = vertical === 'top' ? low : vertical === 'middle' ? (low + high - height) / 2 : high;
      const stack: TextLine[] = [];
      for (const row of prefix) {
        const lineTop = vertical === 'bottom' ? cursor - row.height : cursor;
        cursor += (vertical === 'bottom' ? -1 : 1) * (row.height + 4);
        let a = start, b = end;
        const point = horizontal === 'center' ? center : horizontal === 'left' ? start : end;
        for (const { rect: [x, y, w, h] } of result) {
          if (y >= lineTop + row.height || y + h <= lineTop) continue;
          if (x + w <= point) a = Math.max(a, x + w);
          else if (x >= point) b = Math.min(b, x);
          else { a = b; break; }
        }
        const span = horizontal === 'center' ? 2 * Math.min(center - a, b - center) : b - a;
        const fits = elide(row.runs, span - 2 * row.pad, row.width);
        if (!fits) break;
        const [runs, ink] = fits, width = ink + 2 * row.pad;
        const x = horizontal === 'left' ? start : horizontal === 'right' ? end - width : center - width / 2;
        const firstLetter = runs.map(({ text }) => text).join('').match(/\p{L}/u)?.[0] ?? '';
        const rtl = /[\p{Script=Arabic}\p{Script=Hebrew}\p{Script=Syriac}\p{Script=Thaana}\p{Script=Nko}]/u.test(firstLetter);
        stack.push({ ...row, direction: rtl ? 'rtl' : 'ltr', rect: [x, lineTop, width, row.height], letters: [lineTop + row.seen[0], lineTop + row.seen[1]],
          runs: (rtl ? [...runs].reverse() : runs).map((run) => ({ ...run, advance: row.width(run.text) })) });
      }
      if (stack.length === count) { result.push(...stack); break; }
    }
  }
  return result;
}

/** Digits of one width, so that a clock keeps still. The apps have Menlo too. */
const STANDARD = 'Menlo, ui-monospace, Consolas, monospace';
const widths = new Map<string, number>();
const heights = new Map<string, readonly [number, number]>();
function metrics(context: CanvasContext, style: TextOverlayStyle, size: number): Metrics {
  const weight = weightOf(style);
  // The widths are kept by the font's name, and the rounded one isn't named before it is there.
  const family = style.font === 'rounded' && hasRounded(weight) ? `${ROUNDED}, ${BOX_FONT}` : STANDARD;
  const font = `${weight} ${size}px ${family}`;
  const width = (text: string) => {
    const key = font + '\0' + text;
    let measured = widths.get(key);
    if (measured === undefined) {
      context.font = font;
      measured = context.measureText(text).width;
      if (widths.size >= 1024) widths.delete(widths.keys().next().value!);
      widths.set(key, measured);
    }
    return measured;
  };
  let letters = heights.get(font);
  if (!letters) {
    context.font = font;
    // As `paintText` writes.
    context.textBaseline = 'middle';
    const { actualBoundingBoxAscent: above, actualBoundingBoxDescent: below } = context.measureText('H');
    if (above > 0) {
      letters = [above, below];
      if (heights.size >= 64) heights.delete(heights.keys().next().value!);
      heights.set(font, letters);
    }
  }
  return { font, width, letters };
}

export function textFor(context: CanvasContext, painter: Pick<BoxPainter, 'ratio' | 'shown'>,
  config: TextConfig | undefined, frame: TextFrame, insets?: TextInsets): TextLayout {
  if (!config) return empty;
  const w = context.canvas.width / painter.ratio, h = context.canvas.height / painter.ratio;
  const shown = painter.shown;
  const rect: Rect = shown ? [w * shown.x, h * shown.y, w * shown.w, h * shown.h] : [0, 0, w, h];
  const rows = expandedRows(config, frame);
  const key = JSON.stringify([rows, config.style, rect, insets, textFonts()]);
  const prior = layouts.get(context);
  if (prior?.key === key) return prior.layout;
  context.save();
  const lines = placeText(config.style, rows, rect, (style, size) => metrics(context, style, size), insets);
  context.restore();
  const layout = { lines, rects: lines.map(({ rect }) => rect) };
  layouts.set(context, { key, layout });
  return layout;
}

/** The lines `config` gives a picture at `visible`, in CSS px: what `paintText` draws. */
export function linesOf(context: CanvasContext, config: TextConfig, frame: TextFrame, visible: Rect, insets?: TextInsets): TextLayout {
  context.save();
  const lines = placeText(config.style, expandedRows(config, frame), visible, (style, size) => metrics(context, style, size), insets);
  context.restore();
  return { lines, rects: lines.map(({ rect }) => rect) };
}

export function paintText(context: CanvasContext, { lines }: TextLayout, ratio: number) {
  if (!lines.length) return;
  context.save();
  context.scale(ratio, ratio);
  context.textBaseline = 'middle';
  context.textAlign = 'left';
  for (const { rect: [x, y, w, h], runs, style, font, size, pad, direction } of lines) {
    context.globalAlpha = style.opacity_pct / 100;
    if (style.background === 'box') {
      context.fillStyle = 'rgba(0,0,0,0.55)';
      context.beginPath();
      context.roundRect(x, y, w, h, size * 0.25);
      context.fill();
    }
    context.font = font;
    context.shadowColor = style.edge === 'shadow' ? '#000' : 'transparent';
    context.shadowBlur = 2 * ratio;
    context.shadowOffsetY = ratio;
    context.strokeStyle = '#000';
    context.lineWidth = 2;
    context.lineJoin = 'round';
    context.direction = direction;
    let cursor = x + pad;
    for (const { text, dot, advance } of runs) {
      context.fillStyle = dot ? '#FF3939' : style.color;
      if (style.edge === 'outline') context.strokeText(text, cursor, y + h / 2);
      context.fillText(text, cursor, y + h / 2);
      cursor += advance;
    }
    context.shadowColor = 'transparent';
  }
  context.restore();
}
