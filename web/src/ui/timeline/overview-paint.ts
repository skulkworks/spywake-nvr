// Drawing the all-cameras timeline: what each row shows as fills on whole device pixels (a scene, built and tested
// without a canvas), then painted onto the sheet's one canvas. Coverage reads as on the camera's track (recorded a
// grey band, sub stream only amber, each with a brighter edge along its bottom, before the oldest footage darkened, the
// future darker, not yet loaded hatched), with an offline tail in red and, with analysis, an event strip just above that
// edge.
import type { TimeInterval } from './coverage';
import type { DensityClass, OverviewRange, RowStretches } from './overview';
import { densityAlpha } from './overview';
import { timelineTicks } from './ticks';
import { hairlineDevicePx, lineDevicePx, snapLine, snapSpan } from './track-pixels';
import type { TrackColours } from './track-tokens';
import type { TimelineView } from './view';

export type OverviewColours = Pick<
  TrackColours,
  | 'well' | 'coverage' | 'coverageEdge' | 'coverageSub' | 'coverageSubEdge' | 'playhead' | 'beforeOldest' | 'future' | 'loadingHatch' | 'midnightLine' | 'tick'
  | 'tickLabel' | 'tickLabelMidnight' | 'live' | 'hoverLine' | 'person' | 'vehicle' | 'animal' | 'unknown' | 'accent'
> & { readonly bad: string };

export type OverviewFont = { readonly family: string; readonly sizePx: number; readonly weightMedium: string; readonly weightBold: string };

export type OverviewRowInput = RowStretches & {
  /** Where the offline tail starts, or null for none. */
  readonly offlineFromUs: number | null;
  /** A Disabled camera's row: drawn as any row, faded. */
  readonly faded?: boolean;
  /** A divider between the camera list's groups: a 1 px line across the row's middle, and nothing else. */
  readonly divider?: boolean;
};

/** How much of its ink a Disabled camera's row keeps. */
export const OVERVIEW_FADED_ALPHA = 0.4;

export type OverviewSceneInput = {
  readonly range: OverviewRange;
  readonly nowUs: number;
  readonly selectedUs?: number | null;
  /** The playhead is being dragged: only then is it orange. */
  readonly dragging?: boolean;
  readonly widthPx: number;
  readonly dpr: number;
  readonly rowHeightPx: number;
  readonly axisPx: number;
  readonly densityPx: number;
  readonly edgePx: number;
  readonly hatchPx: number;
  readonly timeZone: string;
  readonly rows: readonly OverviewRowInput[];
  readonly hoverRow: number | null;
  readonly hoverX: number | null;
  readonly colours: OverviewColours;
  readonly font: OverviewFont;
};

/** One fill in device pixels. `kind` names what it is, for tests. */
export type OverviewFill = {
  readonly kind: 'hover' | 'well' | 'before-oldest' | 'recorded' | 'sub-only' | 'edge' | 'loading' | 'density' | 'offline' | 'tick' | 'midnight' | 'future' | 'now' | 'playhead' | 'hover-line' | 'divider';
  readonly row: number | null;
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
  readonly fill: string;
  readonly alpha: number;
  readonly cls?: DensityClass;
};

export type OverviewLabel = { readonly x: number; readonly y: number; readonly text: string; readonly font: string; readonly fill: string };

export type OverviewScene = {
  /** Backing store size in device pixels. */
  readonly width: number;
  readonly height: number;
  readonly fills: readonly OverviewFill[];
  readonly labels: readonly OverviewLabel[];
};

/** The well inside a row: 2 px clear above and below, so rows read apart. */
export const OVERVIEW_ROW_PAD_PX = 2;

/** CSS height of the canvas for `rows` rows. */
export function overviewHeightPx(rows: number, rowHeightPx: number, axisPx: number): number {
  return axisPx + rows * rowHeightPx;
}

export function buildOverviewScene(input: OverviewSceneInput): OverviewScene {
  const { range, nowUs, widthPx, dpr, rowHeightPx, axisPx, colours } = input;
  const span = Math.max(1, range.endUs - range.startUs);
  const X = (t: number) => ((t - range.startUs) / span) * widthPx;
  const clipX = (t: number) => Math.min(widthPx, Math.max(0, X(t)));
  const width = Math.max(1, Math.round(widthPx * dpr));
  const height = Math.max(1, Math.round(overviewHeightPx(input.rows.length, rowHeightPx, axisPx) * dpr));
  const fills: OverviewFill[] = [];
  const labels: OverviewLabel[] = [];
  const rowsTop = Math.round(axisPx * dpr);
  const rowsBottom = height;
  const span2 = (kind: OverviewFill['kind'], row: number | null, from: number, to: number, y: number, h: number, fill: string, alpha = 1, cls?: DensityClass, minPx = 0) => {
    const a = clipX(from);
    const b = clipX(to);
    if (b <= a && minPx <= 0) return;
    const run = snapSpan(a, Math.max(a, b), dpr, minPx);
    if (run.size <= 0) return;
    fills.push({ kind, row, x: run.start, y, w: run.size, h, fill, alpha, ...(cls ? { cls } : {}) });
  };
  const nowClip = Math.min(nowUs, range.endUs);

  const paintRow = (row: OverviewRowInput, i: number) => {
    const top = Math.round((axisPx + i * rowHeightPx) * dpr);
    const bottom = Math.round((axisPx + (i + 1) * rowHeightPx) * dpr);
    if (row.divider) {
      const line = hairlineDevicePx(dpr);
      fills.push({ kind: 'divider', row: i, x: 0, y: Math.round((top + bottom) / 2 - line / 2), w: width, h: line, fill: colours.tick, alpha: 1 });
      return;
    }
    const wellTop = top + Math.round(OVERVIEW_ROW_PAD_PX * dpr);
    const wellBottom = bottom - Math.round(OVERVIEW_ROW_PAD_PX * dpr);
    const wellH = Math.max(1, wellBottom - wellTop);
    if (input.hoverRow === i) fills.push({ kind: 'hover', row: i, x: 0, y: top, w: width, h: bottom - top, fill: colours.accent, alpha: 0.1 });
    fills.push({ kind: 'well', row: i, x: 0, y: wellTop, w: width, h: wellH, fill: colours.well, alpha: 1 });
    if (row.noAccess) return;
    for (const iv of row.unread) span2('loading', i, iv.startUs, iv.endUs, wellTop, wellH, colours.loadingHatch);
    for (const iv of row.beforeOldest) span2('before-oldest', i, iv.startUs, iv.endUs, wellTop, wellH, colours.beforeOldest);
    const edge = lineDevicePx(input.edgePx, dpr);
    const footage = (kind: 'recorded' | 'sub-only', part: TimeInterval, fill: string, edgeFill: string) => {
      span2(kind, i, part.startUs, part.endUs, wellTop, wellH, fill, 1, undefined, 1);
      span2('edge', i, part.startUs, part.endUs, wellBottom - edge, edge, edgeFill, 1, undefined, 1);
    };
    for (const iv of row.recorded) footage('recorded', iv, colours.coverage, colours.coverageEdge);
    for (const iv of row.subOnly) footage('sub-only', iv, colours.coverageSub, colours.coverageSubEdge);
    if (row.offlineFromUs !== null && row.offlineFromUs < nowClip) {
      const line = lineDevicePx(2, dpr);
      span2('offline', i, row.offlineFromUs, nowClip, Math.round((wellTop + wellBottom) / 2 - line / 2), line, colours.bad, 0.6);
    }
    const strip = lineDevicePx(input.densityPx, dpr);
    for (const bin of row.bins) {
      span2('density', i, bin.startUs, bin.endUs, wellBottom - edge - strip, strip, colours[bin.cls], densityAlpha(bin.count), bin.cls, 1);
    }
  };
  input.rows.forEach((row, i) => {
    const first = fills.length;
    paintRow(row, i);
    if (row.faded) for (let k = first; k < fills.length; k++) fills[k] = { ...fills[k], alpha: fills[k].alpha * OVERVIEW_FADED_ALPHA };
  });

  // The time axis: labels above the rows, faint lines through them, local midnights stronger.
  const view: TimelineView = { model: 'moving', playheadUs: nowUs, spanUs: span, widthPx: Math.max(1, widthPx), startUs: range.startUs, endUs: range.endUs };
  const hair = hairlineDevicePx(dpr);
  const font = (weight: string) => `${weight} ${input.font.sizePx}px ${input.font.family}`;
  for (const tick of timelineTicks(view, input.timeZone)) {
    const line = snapLine(tick.x, hair, dpr);
    fills.push({
      kind: tick.isMidnight ? 'midnight' : 'tick', row: null, x: line.start, y: rowsTop, w: line.size, h: rowsBottom - rowsTop,
      fill: tick.isMidnight ? colours.midnightLine : colours.tick, alpha: tick.isMidnight ? 1 : 0.45,
    });
    // A label that would run off either end is left out, as the camera's track does: moved in, it would cover its
    // neighbour. Its line stays.
    const half = tick.label.length * input.font.sizePx * 0.3;
    if (tick.x - half < 0 || tick.x + half > widthPx) continue;
    labels.push({
      x: tick.x, y: axisPx / 2, text: tick.label,
      font: font(tick.isMidnight ? input.font.weightBold : input.font.weightMedium),
      fill: tick.isMidnight ? colours.tickLabelMidnight : colours.tickLabel,
    });
  }
  // The future, darker, and now's line in the live green.
  if (nowUs < range.endUs) {
    span2('future', null, Math.max(nowUs, range.startUs), range.endUs, rowsTop, rowsBottom - rowsTop, colours.future);
    if (nowUs >= range.startUs) {
      const line = snapLine(X(nowUs), lineDevicePx(2, dpr), dpr);
      fills.push({ kind: 'now', row: null, x: line.start, y: rowsTop - Math.round(2 * dpr), w: line.size, h: rowsBottom - rowsTop + Math.round(2 * dpr), fill: colours.live, alpha: 1 });
    }
  }
  if (input.hoverX !== null && input.hoverRow !== null) {
    const line = snapLine(input.hoverX, hair, dpr);
    fills.push({ kind: 'hover-line', row: null, x: line.start, y: rowsTop, w: line.size, h: rowsBottom - rowsTop, fill: colours.hoverLine, alpha: 1 });
  }
  const selected = input.selectedUs;
  if (selected != null && range.startUs <= selected && selected <= range.endUs) {
    const line = snapLine(X(selected), lineDevicePx(2, dpr), dpr);
    const top = rowsTop - Math.round(4 * dpr);
    fills.push({ kind: 'playhead', row: null, x: line.start, y: top, w: line.size, h: rowsBottom - top, fill: input.dragging ? colours.accent : colours.playhead, alpha: 1 });
  }
  return { width, height, fills, labels };
}

/** The part of a 2D context the painter uses. */
export type OverviewPaintContext = Pick<
  CanvasRenderingContext2D,
  'setTransform' | 'clearRect' | 'fillRect' | 'save' | 'restore' | 'beginPath' | 'rect' | 'clip' | 'moveTo' | 'lineTo' | 'stroke' |
  'fillText' | 'fillStyle' | 'strokeStyle' | 'lineWidth' | 'globalAlpha' | 'font' | 'textAlign' | 'textBaseline'
>;

/** Paints a scene onto a canvas whose backing store is `scene.width` × `scene.height`. */
export function paintOverviewScene(ctx: OverviewPaintContext, scene: OverviewScene, dpr: number, hatchPx: number): void {
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, scene.width, scene.height);
  for (const fill of scene.fills) {
    ctx.globalAlpha = fill.alpha;
    if (fill.kind === 'loading') {
      // A still diagonal hatch: lines every `hatchPx`, clipped to the fill.
      ctx.save();
      ctx.beginPath();
      ctx.rect(fill.x, fill.y, fill.w, fill.h);
      ctx.clip();
      ctx.strokeStyle = fill.fill;
      ctx.lineWidth = Math.max(1, Math.round(dpr * 2));
      ctx.beginPath();
      const step = Math.max(4, Math.round(hatchPx * dpr));
      for (let x = fill.x - fill.h; x < fill.x + fill.w + step; x += step) {
        ctx.moveTo(x, fill.y + fill.h);
        ctx.lineTo(x + fill.h, fill.y);
      }
      ctx.stroke();
      ctx.restore();
      continue;
    }
    ctx.fillStyle = fill.fill;
    ctx.fillRect(fill.x, fill.y, fill.w, fill.h);
  }
  ctx.globalAlpha = 1;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  for (const label of scene.labels) {
    ctx.font = label.font;
    ctx.fillStyle = label.fill;
    ctx.fillText(label.text, label.x, label.y);
  }
  ctx.setTransform(1, 0, 0, 1, 0, 0);
}
