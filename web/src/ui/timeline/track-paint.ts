/**
 * Paints a track scene (track-scene.ts) onto a 2D canvas. Fills and lines are placed in device pixels with the
 * canvas transform left at identity, so every edge lands on a whole device pixel (track-pixels.ts). Colours and sizes
 * come from the design tokens (track-tokens.ts); nothing here works out a time or a position of its own.
 */
import { MOTION_MIN_WIDTH_PX, type ClusterPill, type EventMark, type MarkEventClass } from './events';
import { hairlineDevicePx, lineDevicePx, snapLine, snapSpan } from './track-pixels';
import { PULSE_STEADY_ALPHA } from './track-redraw';
import type { SceneLabelledSpan, SceneSpan, TrackScene } from './track-scene';
import type { TrackColours, TrackTokens } from './track-tokens';

/** The loading hatch moves this many CSS pixels a second (the prototype's speed). */
export const HATCH_SPEED_PX_PER_S = 25;

/** The part of a 2D context the painter uses, so it can be tested with a recording stand-in. */
export type PaintContext = Pick<
  CanvasRenderingContext2D,
  | 'setTransform'
  | 'clearRect'
  | 'fillRect'
  | 'beginPath'
  | 'closePath'
  | 'rect'
  | 'moveTo'
  | 'lineTo'
  | 'arc'
  | 'arcTo'
  | 'fill'
  | 'stroke'
  | 'clip'
  | 'save'
  | 'restore'
  | 'fillText'
  | 'measureText'
  | 'fillStyle'
  | 'strokeStyle'
  | 'lineWidth'
  | 'font'
  | 'textAlign'
  | 'textBaseline'
>;

export interface PaintTarget {
  readonly ctx: PaintContext;
  /** Backing store size in device pixels. */
  readonly width: number;
  readonly height: number;
  /** Device pixels per CSS pixel actually in use (backing width over CSS width). */
  readonly dpr: number;
}

/** A paint target that can blit dirty strips from a cached static canvas (for cheap active pulse repaints). */
export interface StripPaintTarget {
  readonly ctx: PaintContext & Pick<CanvasRenderingContext2D, 'drawImage'>;
  readonly width: number;
  readonly height: number;
  readonly dpr: number;
}

const textWidths = new Map<string, number>();
const MAX_TEXT_WIDTHS = 512;

function textWidth(ctx: PaintContext, text: string): number {
  const key = `${ctx.font}|${text}`;
  let w = textWidths.get(key);
  if (w === undefined) {
    w = ctx.measureText(text).width;
    if (textWidths.size >= MAX_TEXT_WIDTHS) textWidths.clear();
    textWidths.set(key, w);
  }
  return w;
}

function classColour(c: TrackColours, cls: MarkEventClass): string {
  return cls === 'person'
    ? c.person
    : cls === 'vehicle'
      ? c.vehicle
      : cls === 'animal'
        ? c.animal
        : cls === 'left_object'
          ? c.leftObject
          : cls === 'camera'
            ? c.camera
            : c.unknown;
}

const pulseColourCache = new Map<string, Map<number, string>>();
const MAX_PULSE_BASES = 8;
const MAX_PULSE_ALPHAS = 64;

/** Formats a hex or rgb(a) token colour with an explicit alpha for the active edge pulse. */
function withAlpha(colour: string, alpha: number): string {
  const a = Math.max(0, Math.min(1, alpha)).toFixed(3);
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(colour.trim());
  if (hex) {
    const raw = hex[1];
    const r = parseInt(raw.length === 3 ? raw[0] + raw[0] : raw.slice(0, 2), 16);
    const g = parseInt(raw.length === 3 ? raw[1] + raw[1] : raw.slice(2, 4), 16);
    const b = parseInt(raw.length === 3 ? raw[2] + raw[2] : raw.slice(4, 6), 16);
    return `rgba(${r}, ${g}, ${b}, ${a})`;
  }
  const rgb = /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i.exec(colour.trim());
  if (rgb) return `rgba(${rgb[1]}, ${rgb[2]}, ${rgb[3]}, ${a})`;
  return colour;
}

/** Cached rgba string for `(colour, alpha)` so pulse ticks allocate nothing after warming up. */
function pulseColour(colour: string, alpha: number): string {
  let byAlpha = pulseColourCache.get(colour);
  if (!byAlpha) {
    if (pulseColourCache.size >= MAX_PULSE_BASES) pulseColourCache.clear();
    byAlpha = new Map();
    pulseColourCache.set(colour, byAlpha);
  }
  let cached = byAlpha.get(alpha);
  if (cached === undefined) {
    cached = withAlpha(colour, alpha);
    if (byAlpha.size >= MAX_PULSE_ALPHAS) byAlpha.clear();
    byAlpha.set(alpha, cached);
  }
  return cached;
}

function roundedRect(ctx: PaintContext, x: number, y: number, w: number, h: number, r: number): void {
  const radius = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.arcTo(x + w, y, x + w, y + h, radius);
  ctx.arcTo(x + w, y + h, x, y + h, radius);
  ctx.arcTo(x, y + h, x, y, radius);
  ctx.arcTo(x, y, x + w, y, radius);
  ctx.closePath();
}

/** Adds one device-pixel rectangle per span to the current path; skips spans that round to nothing. */
function addSpans(ctx: PaintContext, spans: readonly SceneSpan[], dpr: number, y: number, h: number, minPx: number): void {
  for (const s of spans) {
    const run = snapSpan(s.x1, s.x2, dpr, minPx);
    if (run.size > 0) ctx.rect(run.start, y, run.size, h);
  }
}

function fillSpans(
  ctx: PaintContext,
  spans: readonly SceneSpan[],
  colour: string,
  dpr: number,
  y: number,
  h: number,
  minPx = 0,
): void {
  if (spans.length === 0) return;
  ctx.fillStyle = colour;
  ctx.beginPath();
  addSpans(ctx, spans, dpr, y, h, minPx);
  ctx.fill();
}

/**
 * Writes each span's label centred on the visible part of its stretch, only where the measured text and `pad` (CSS
 * pixels) each side fit inside that part; otherwise the label is left out.
 */
function wellLabels(
  ctx: PaintContext,
  spans: readonly SceneLabelledSpan[],
  dpr: number,
  y: number,
  widthPx: number,
  pad: number,
): void {
  for (const s of spans) {
    if (!s.label) continue;
    const room = (Math.min(s.x2, widthPx) - Math.max(s.x1, 0)) * dpr;
    if (textWidth(ctx, s.label) + 2 * pad * dpr > room) continue;
    ctx.fillText(s.label, s.labelX * dpr, y);
  }
}

/** Device-pixel rectangle of an active mark's pulsing right edge. */
function activePulseRect(
  mark: EventMark,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  top: number,
  bottom: number,
  grown: boolean,
): { readonly x: number; readonly y: number; readonly w: number; readonly h: number } | null {
  const z = tokens.sizes;
  const run = snapSpan(mark.x1, mark.x2, dpr);
  if (run.size <= 0) return null;
  const pulseW = lineDevicePx(z.markPulseWidth, dpr);
  const x = run.start + run.size - pulseW;
  const markTopDev = Math.round(scene.markTop * dpr);
  const markBottomDev = Math.round((scene.markTop + scene.markHeight) * dpr);
  const grow = grown ? Math.round(z.markGrow * dpr) : 0;
  const pad = lineDevicePx(2, dpr);
  const y = Math.max(top, markTopDev - grow - pad);
  const h = Math.min(bottom, markBottomDev + grow + pad) - y;
  if (h <= 0) return null;
  return { x, y, w: pulseW, h };
}

function paintMark(
  ctx: PaintContext,
  mark: EventMark,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  hair: number,
  top: number,
  bottom: number,
  hovered: boolean,
  selected: boolean,
): void {
  const c = tokens.colours;
  const z = tokens.sizes;
  const run = snapSpan(mark.x1, mark.x2, dpr);
  if (run.size <= 0) return;
  const grow = hovered || selected ? Math.round(z.markGrow * dpr) : 0;
  const ry = Math.max(top, Math.round(scene.markTop * dpr) - grow);
  const ry2 = Math.min(bottom, Math.round((scene.markTop + scene.markHeight) * dpr) + grow);
  const rh = ry2 - ry;
  if (rh <= 0) return;
  const rx = run.start;
  const rw = run.size;
  const r = z.markRadius * dpr;

  ctx.fillStyle = classColour(c, mark.primaryClass);
  roundedRect(ctx, rx, ry, rw, rh, r);
  ctx.fill();

  if (mark.secondaryClass !== null) {
    const stripeH = lineDevicePx(z.markStripe, dpr);
    ctx.save();
    roundedRect(ctx, rx, ry, rw, rh, r);
    ctx.clip();
    ctx.fillStyle = classColour(c, mark.secondaryClass);
    ctx.fillRect(rx, ry2 - stripeH, rw, stripeH);
    ctx.restore();
  }

  const strokeW = selected || hovered ? lineDevicePx(1.5, dpr) : hair;
  const inset = strokeW / 2;
  ctx.strokeStyle = selected ? c.markBorderSelected : hovered ? c.markBorderHover : c.markBorder;
  ctx.lineWidth = strokeW;
  roundedRect(ctx, rx + inset, ry + inset, Math.max(0, rw - strokeW), Math.max(0, rh - strokeW), Math.max(0, r - inset));
  ctx.stroke();
}

function paintClusterPill(
  ctx: PaintContext,
  pill: ClusterPill,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  hair: number,
  hovered: boolean,
): void {
  const c = tokens.colours;
  const z = tokens.sizes;
  const f = tokens.fonts;
  const run = snapSpan(pill.x1, pill.x2, dpr);
  if (run.size <= 0) return;
  const rx = run.start;
  const rw = run.size;
  const ry = Math.round(scene.markTop * dpr);
  const rh = Math.round((scene.markTop + scene.markHeight) * dpr) - ry;
  if (rh <= 0) return;
  // The same corners as a single event's: the number says it is a group.
  const r = z.markRadius * dpr;

  ctx.save();
  roundedRect(ctx, rx, ry, rw, rh, r);
  ctx.clip();
  let cursor = rx;
  for (let i = 0; i < pill.segments.length; i++) {
    const seg = pill.segments[i];
    const segEnd = i === pill.segments.length - 1 ? rx + rw : Math.round(seg.x2 * dpr);
    const segW = segEnd - cursor;
    if (segW > 0) {
      ctx.fillStyle = classColour(c, seg.cls);
      ctx.fillRect(cursor, ry, segW, rh);
      cursor = segEnd;
    }
  }
  ctx.restore();

  const strokeW = hovered ? lineDevicePx(1.5, dpr) : hair;
  const inset = strokeW / 2;
  ctx.strokeStyle = hovered ? c.markBorderSelected : c.markBorder;
  ctx.lineWidth = strokeW;
  roundedRect(ctx, rx + inset, ry + inset, Math.max(0, rw - strokeW), Math.max(0, rh - strokeW), Math.max(0, r - inset));
  ctx.stroke();

  if (rw >= 16 * dpr) {
    ctx.fillStyle = c.clusterInk;
    ctx.font = `${f.weightBold} ${z.clusterLabelSize * dpr}px ${f.family}`;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText(String(pill.count), rx + rw / 2, ry + rh / 2);
  }
}

function paintMarksAndMotion(
  ctx: PaintContext,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  hair: number,
  top: number,
  bottom: number,
): void {
  const c = tokens.colours;
  const z = tokens.sizes;

  // Plain motion ticks: faint 3 px ticks along the bottom of the well, above the coverage edge and under marks.
  if (scene.motionTicks.length > 0) {
    const edge = lineDevicePx(z.edge, dpr);
    const gap = lineDevicePx(1, dpr);
    const motionH = lineDevicePx(z.motionHeight, dpr);
    const motionY = Math.max(top, bottom - edge - gap - motionH);
    const minW = lineDevicePx(MOTION_MIN_WIDTH_PX, dpr);
    fillSpans(ctx, scene.motionTicks, c.motion, dpr, motionY, motionH, minW);
  }

  if (scene.items.length === 0) return;

  for (const idx of scene.itemDrawOrder) {
    const item = scene.items[idx];
    const hovered = idx === scene.hoveredItemIndex;
    if (item.type === 'event') {
      const selected = item.event.id === scene.selectedEventId;
      paintMark(ctx, item, scene, tokens, dpr, hair, top, bottom, hovered, selected);
    } else {
      paintClusterPill(ctx, item, scene, tokens, dpr, hair, hovered);
    }
  }
}

function paintActivePulses(
  ctx: PaintContext,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  top: number,
  bottom: number,
  pulseAlpha: number,
): void {
  const colour = pulseColour(tokens.colours.markPulse, pulseAlpha);
  for (let i = 0; i < scene.items.length; i++) {
    const item = scene.items[i];
    if (item.type !== 'event' || !item.active) continue;
    const grown = i === scene.hoveredItemIndex || item.event.id === scene.selectedEventId;
    const rect = activePulseRect(item, scene, tokens, dpr, top, bottom, grown);
    if (!rect) continue;
    ctx.fillStyle = colour;
    ctx.fillRect(rect.x, rect.y, rect.w, rect.h);
  }
}

function paintHoverLine(
  ctx: PaintContext,
  scene: TrackScene,
  tokens: TrackTokens,
  width: number,
  dpr: number,
  top: number,
  wellH: number,
): void {
  if (!scene.hover) return;
  const run = snapLine(scene.hover.x, lineDevicePx(tokens.sizes.hoverLineWidth, dpr), dpr);
  // Kept inside the canvas, so a hover at either edge (0 or the full width) still shows its line.
  const start = Math.max(0, Math.min(run.start, width - run.size));
  ctx.fillStyle = tokens.colours.hoverLine;
  ctx.fillRect(start, top, run.size, wellH);
}

function paintSelectedBracket(
  ctx: PaintContext,
  scene: TrackScene,
  tokens: TrackTokens,
  width: number,
  dpr: number,
  top: number,
): void {
  const b = scene.selectedBracket;
  if (!b) return;
  const z = tokens.sizes;
  const bw = lineDevicePx(z.bracketWidth, dpr);
  const bh = lineDevicePx(z.bracketHeight, dpr);
  const gap = Math.round(z.tickGap * dpr);
  const bracketBottom = top - gap;
  const bracketTop = Math.max(0, bracketBottom - bh);
  const legH = bracketBottom - bracketTop;
  if (legH <= 0) return;

  const span = snapSpan(b.x1, b.x2, dpr, bw * 2);
  const barStart = Math.max(0, span.start);
  const barEnd = Math.min(width, span.start + span.size);
  if (barEnd <= barStart) return;

  ctx.fillStyle = tokens.colours.accent;
  ctx.fillRect(barStart, bracketTop, barEnd - barStart, bw);
  if (span.start >= 0 && span.start + bw <= width) {
    ctx.fillRect(span.start, bracketTop, bw, legH);
  }
  const rightX = span.start + span.size - bw;
  if (rightX >= 0 && rightX + bw <= width) {
    ctx.fillRect(rightX, bracketTop, bw, legH);
  }
}

function paintPlayhead(
  ctx: PaintContext,
  scene: TrackScene,
  tokens: TrackTokens,
  dpr: number,
  hair: number,
  bottom: number,
): void {
  if (!scene.playhead) return;
  const c = tokens.colours;
  const z = tokens.sizes;
  const colour = scene.playhead.live ? c.live : c.playhead;
  const line = snapLine(scene.playhead.x, lineDevicePx(z.playheadWidth, dpr), dpr);
  const knob =
    scene.playhead.knob === 'snapped'
      ? z.knobSnapped
      : scene.playhead.knob === 'pressed'
        ? z.knobPressed
        : z.knob;
  const { y: knobY, radius } = knobPlace(scene.wellTop, knob, dpr);
  const lineTop = Math.round(knobY);
  ctx.fillStyle = colour;
  ctx.fillRect(line.start, lineTop, line.size, bottom + Math.round(2 * z.tickGap * dpr) - lineTop);
  const cx = line.start + line.size / 2;
  ctx.beginPath();
  ctx.arc(cx, knobY, radius, 0, Math.PI * 2);
  ctx.fill();
  // The ring lies inside the knob's edge, so the knob is as wide as its token, ring and all.
  ctx.beginPath();
  ctx.arc(cx, knobY, radius - hair / 2, 0, Math.PI * 2);
  ctx.strokeStyle = c.playheadRing;
  ctx.lineWidth = hair;
  ctx.stroke();
}

function paintBase(
  target: PaintTarget,
  scene: TrackScene,
  tokens: TrackTokens,
  hatchPhase: number,
  pulseAlpha: number | null,
  includeOverlay: boolean,
): void {
  const { ctx, width, height, dpr } = target;
  const c = tokens.colours;
  const z = tokens.sizes;
  const f = tokens.fonts;
  const hair = hairlineDevicePx(dpr);

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, width, height);

  const top = Math.round(scene.wellTop * dpr);
  const bottom = Math.round((scene.wellTop + scene.wellHeight) * dpr);
  const wellH = bottom - top;
  const radius = z.radius * dpr;

  // The well, and everything inside it clipped to its rounded corners.
  ctx.fillStyle = c.well;
  roundedRect(ctx, 0, top, width, wellH, radius);
  ctx.fill();
  ctx.save();
  roundedRect(ctx, 0, top, width, wellH, radius);
  ctx.clip();

  if (scene.beforeOldest) fillSpans(ctx, [scene.beforeOldest], c.beforeOldest, dpr, top, wellH);
  if (scene.nothingRecorded) fillSpans(ctx, [scene.nothingRecorded], c.beforeOldest, dpr, top, wellH);

  // Footage: a light band with a brighter edge along the bottom; at least one CSS pixel wide so short runs still show.
  const minRun = lineDevicePx(1, dpr);
  const edge = lineDevicePx(z.edge, dpr);
  fillSpans(ctx, scene.recorded, c.coverage, dpr, top, wellH, minRun);
  fillSpans(ctx, scene.recorded, c.coverageEdge, dpr, bottom - edge, edge, minRun);
  fillSpans(ctx, scene.subOnly, c.coverageSub, dpr, top, wellH, minRun);
  fillSpans(ctx, scene.subOnly, c.coverageSubEdge, dpr, bottom - edge, edge, minRun);

  // Gaps: a dashed baseline whose dashes start at the gap's true start, so they travel with time.
  if (scene.gaps.length > 0) {
    const period = z.dash + z.dashGap;
    const row = Math.round((scene.wellTop + scene.wellHeight - z.tickGap) * dpr);
    ctx.fillStyle = c.gapLine;
    ctx.beginPath();
    for (const g of scene.gaps) {
      const from = Math.max(g.x1, 0);
      const to = Math.min(g.x2, scene.widthPx);
      for (let k = Math.floor((from - g.dashOriginX) / period); ; k++) {
        const a = g.dashOriginX + k * period;
        if (a >= to) break;
        const run = snapSpan(Math.max(a, from), Math.min(a + z.dash, to), dpr);
        if (run.size > 0) ctx.rect(run.start, row, run.size, hair);
      }
    }
    ctx.fill();
  }

  // Days still loading: diagonal hatch on a fixed grid across the track, moved along by the phase.
  if (scene.loading.length > 0) {
    ctx.strokeStyle = c.loadingHatch;
    ctx.lineWidth = z.hatchWidth * dpr;
    const rise = scene.wellHeight;
    for (const s of scene.loading) {
      const run = snapSpan(s.x1, s.x2, dpr);
      if (run.size <= 0) continue;
      ctx.save();
      ctx.beginPath();
      ctx.rect(run.start, top, run.size, wellH);
      ctx.clip();
      ctx.beginPath();
      const first = Math.floor((s.x1 - rise) / z.hatch) * z.hatch + hatchPhase - z.hatch;
      for (let x = first; x < s.x2 + z.hatch; x += z.hatch) {
        ctx.moveTo(x * dpr, bottom);
        ctx.lineTo((x + rise) * dpr, top);
      }
      ctx.stroke();
      ctx.restore();
    }
  }

  if (scene.future) fillSpans(ctx, [scene.future], c.future, dpr, top, wellH);

  // Words in the well, still clipped to it: gap lengths, days loading, nothing recorded.
  ctx.font = `${f.weightMedium} ${z.wellLabelSize * dpr}px ${f.family}`;
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  ctx.fillStyle = c.wellLabel;
  const middle = (scene.wellTop + scene.wellHeight / 2) * dpr;
  const labelled = scene.nothingRecorded ? [...scene.gaps, ...scene.loading, scene.nothingRecorded] : [...scene.gaps, ...scene.loading];
  wellLabels(ctx, labelled, dpr, middle, scene.widthPx, z.wellLabelPad);

  // Events: plain motion ticks along the bottom, marks and cluster pills over coverage and gaps.
  paintMarksAndMotion(ctx, scene, tokens, dpr, hair, top, bottom);

  // Local midnights: a hairline across the well, drawn over event marks as the mockup shows.
  if (scene.midnights.length > 0) {
    ctx.fillStyle = c.midnightLine;
    ctx.beginPath();
    for (const x of scene.midnights) {
      const run = snapLine(x, hair, dpr);
      ctx.rect(run.start, top, run.size, wellH);
    }
    ctx.fill();
  }

  if (pulseAlpha !== null) paintActivePulses(ctx, scene, tokens, dpr, top, bottom, pulseAlpha);

  // The hover hairline under a mouse, across the well. Left out of the static base layer so
  // paintTrackOverlay and paintTrackPulseStrip paint it once rather than doubling its alpha.
  if (includeOverlay) paintHoverLine(ctx, scene, tokens, width, dpr, top, wellH);
  ctx.restore();

  // The rim, over the content so the well keeps its edge. Drawn with the overlay so the semi-transparent
  // rim is never doubled over the pulse strip or masked by the hover hairline.
  if (includeOverlay) {
    ctx.strokeStyle = c.wellRim;
    ctx.lineWidth = hair;
    roundedRect(ctx, hair / 2, top + hair / 2, width - hair, wellH - hair, radius);
    ctx.stroke();
  }

  // Ticks under the well and their labels; a label that would run off either end is left out.
  const tickTop = bottom + Math.round(z.tickGap * dpr);
  const labelY = (scene.wellTop + scene.wellHeight + z.labels / 2 + z.tickMidnight / 2) * dpr;
  // Set here, not above: the restore after the well's clip put back the canvas's own alignment.
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  for (const midnight of [false, true]) {
    ctx.fillStyle = midnight ? c.tickMidnight : c.tick;
    const len = Math.round((midnight ? z.tickMidnight : z.tick) * dpr);
    ctx.beginPath();
    for (const t of scene.ticks) {
      if (t.midnight !== midnight) continue;
      const run = snapLine(t.x, hair, dpr);
      ctx.rect(run.start, tickTop, run.size, len);
    }
    ctx.fill();
    ctx.font = `${midnight ? f.weightBold : f.weightMedium} ${z.tickLabelSize * dpr}px ${f.family}`;
    ctx.fillStyle = midnight ? c.tickLabelMidnight : c.tickLabel;
    const margin = z.tickGap * dpr;
    for (const t of scene.ticks) {
      if (t.midnight !== midnight) continue;
      const half = textWidth(ctx, t.label) / 2;
      const x = t.x * dpr;
      if (x - half < margin || x + half > width - margin) continue;
      ctx.fillText(t.label, x, labelY);
    }
  }

  // The selected event bracket in the 16 px head above the well, under the playhead.
  paintSelectedBracket(ctx, scene, tokens, width, dpr, top);

  // The playhead: a line from the knob in the head down through the well, green while live.
  if (includeOverlay) paintPlayhead(ctx, scene, tokens, dpr, hair, bottom);
}

/**
 * Paints `scene` onto `target`. `hatchPhase` is how far the loading hatch has moved, in CSS pixels (0 to stand still).
 * `pulseAlpha` is the opacity of active event marks' pulsing right edge. The whole backing store is cleared first;
 * the canvas transform is left at identity.
 */
export function paintTrack(
  target: PaintTarget,
  scene: TrackScene,
  tokens: TrackTokens,
  hatchPhase: number,
  pulseAlpha = PULSE_STEADY_ALPHA,
): void {
  paintBase(target, scene, tokens, hatchPhase, pulseAlpha, true);
}

/**
 * Paints the static part of `scene` (everything except active edge pulses, the hover hairline, the well rim and the
 * playhead) onto a cached base canvas, so subsequent pulse frames only repaint the small strip around each active
 * mark's right edge.
 */
export function paintTrackStatic(
  target: PaintTarget,
  scene: TrackScene,
  tokens: TrackTokens,
  hatchPhase: number,
): void {
  paintBase(target, scene, tokens, hatchPhase, null, false);
}

/** Paints active edge pulses, the hover hairline, the well rim and the playhead over the already-blitted static base. */
export function paintTrackOverlay(
  target: PaintTarget,
  scene: TrackScene,
  tokens: TrackTokens,
  pulseAlpha: number,
): void {
  const { ctx, width, dpr } = target;
  const hair = hairlineDevicePx(dpr);
  const top = Math.round(scene.wellTop * dpr);
  const bottom = Math.round((scene.wellTop + scene.wellHeight) * dpr);
  const wellH = bottom - top;
  const radius = tokens.sizes.radius * dpr;

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.save();
  roundedRect(ctx, 0, top, width, wellH, radius);
  ctx.clip();
  paintActivePulses(ctx, scene, tokens, dpr, top, bottom, pulseAlpha);
  paintHoverLine(ctx, scene, tokens, width, dpr, top, wellH);
  ctx.restore();

  ctx.strokeStyle = tokens.colours.wellRim;
  ctx.lineWidth = hair;
  roundedRect(ctx, hair / 2, top + hair / 2, width - hair, wellH - hair, radius);
  ctx.stroke();

  paintPlayhead(ctx, scene, tokens, dpr, hair, bottom);
}

/**
 * Repaints only the pulsing right edge of each visible active event mark by restoring its small strip from `base`
 * and drawing the pulse (and any overlapping hover line, rim or playhead) clipped to that strip.
 */
export function paintTrackPulseStrip(
  target: StripPaintTarget,
  base: CanvasImageSource,
  scene: TrackScene,
  tokens: TrackTokens,
  pulseAlpha: number,
): void {
  const { ctx, width, height, dpr } = target;
  const hair = hairlineDevicePx(dpr);
  const top = Math.round(scene.wellTop * dpr);
  const bottom = Math.round((scene.wellTop + scene.wellHeight) * dpr);
  const wellH = bottom - top;
  const radius = tokens.sizes.radius * dpr;
  const colour = pulseColour(tokens.colours.markPulse, pulseAlpha);

  const rects: Array<{ readonly x: number; readonly y: number; readonly w: number; readonly h: number }> = [];
  for (let i = 0; i < scene.items.length; i++) {
    const item = scene.items[i];
    if (item.type !== 'event' || !item.active) continue;
    const grown = i === scene.hoveredItemIndex || item.event.id === scene.selectedEventId;
    const rect = activePulseRect(item, scene, tokens, dpr, top, bottom, grown);
    if (rect) rects.push(rect);
  }
  if (rects.length === 0) return;

  // Merge overlapping dirty strips so two simultaneous active marks never erase each other's pulse.
  const strips: Array<{ dx: number; dy: number; dx2: number; dy2: number }> = [];
  for (const rect of rects) {
    const dx = Math.max(0, rect.x - 1);
    const dy = Math.max(0, rect.y - 1);
    const dx2 = Math.min(width, rect.x + rect.w + 1);
    const dy2 = Math.min(height, rect.y + rect.h + 1);
    if (dx2 <= dx || dy2 <= dy) continue;
    let merged = false;
    for (const s of strips) {
      if (dx <= s.dx2 && dx2 >= s.dx && dy <= s.dy2 && dy2 >= s.dy) {
        s.dx = Math.min(s.dx, dx);
        s.dy = Math.min(s.dy, dy);
        s.dx2 = Math.max(s.dx2, dx2);
        s.dy2 = Math.max(s.dy2, dy2);
        merged = true;
        break;
      }
    }
    if (!merged) strips.push({ dx, dy, dx2, dy2 });
  }

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  for (const strip of strips) {
    const dw = strip.dx2 - strip.dx;
    const dh = strip.dy2 - strip.dy;
    ctx.save();
    ctx.beginPath();
    ctx.rect(strip.dx, strip.dy, dw, dh);
    ctx.clip();
    ctx.drawImage(base, strip.dx, strip.dy, dw, dh, strip.dx, strip.dy, dw, dh);

    ctx.save();
    roundedRect(ctx, 0, top, width, wellH, radius);
    ctx.clip();
    ctx.fillStyle = colour;
    for (const rect of rects) {
      if (rect.x + rect.w <= strip.dx || rect.x >= strip.dx2) continue;
      ctx.fillRect(rect.x, rect.y, rect.w, rect.h);
    }
    paintHoverLine(ctx, scene, tokens, width, dpr, top, wellH);
    ctx.restore();

    ctx.strokeStyle = tokens.colours.wellRim;
    ctx.lineWidth = hair;
    roundedRect(ctx, hair / 2, top + hair / 2, width - hair, wellH - hair, radius);
    ctx.stroke();

    if (scene.playhead) {
      const px = scene.playhead.x * dpr;
      const reach = (tokens.sizes.knobSnapped / 2 + 2) * dpr;
      if (px + reach >= strip.dx && px - reach <= strip.dx2) {
        paintPlayhead(ctx, scene, tokens, dpr, hair, bottom);
      }
    }
    ctx.restore();
  }
}

/**
 * Where the playhead knob sits, in device pixels: centred in the head, but never so high that its top (the outer
 * edge of its ring) comes within half a CSS pixel of the canvas's top, and with that top on a whole device pixel so
 * the rows above it stay clear.
 */
export function knobPlace(headCss: number, knobCss: number, dpr: number): { y: number; radius: number } {
  const radius = (knobCss / 2) * dpr;
  return { y: Math.max((headCss / 2) * dpr, Math.ceil(0.5 * dpr) + radius), radius };
}
