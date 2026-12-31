/**
 * What the timeline track draws for one view, worked out from the timeline model and nothing else: every position is
 * in CSS pixels from the track's left edge, and every time and label comes from the model's own functions.
 * The painter (track-paint.ts) turns a scene into pixels; this file never touches a canvas.
 */
import {
  buildCoverageLayout,
  coverageAtTime,
  GAP_LABEL_MIN_WIDTH_PX,
  type PreparedCoverage,
} from './coverage';
import { loadingStretches } from './days';
import {
  buildTrackItems,
  effectiveEventEndUs,
  hitTestTrackItems,
  isPlainMotion,
  MOTION_MIN_WIDTH_PX,
  type MotionTickWithHitZone,
  type PlainMotionSetting,
  type TimelineEvent,
  type TrackItemWithHitZone,
} from './events';
import { timelineSizes, type PointerKind } from './sizes';
import { timelineTicks } from './ticks';
import { formatDayLabel, formatTime, localDayKeyOf, type LocalDayKey } from './timezone';
import { playheadX, timeToX, type TimelineView } from './view';

const EMPTY_EVENTS: readonly TimelineEvent[] = [];
const EMPTY_ORDER: readonly number[] = [];

function computeItemDrawOrder(
  items: readonly TrackItemWithHitZone[],
  selectedEventId: string | null,
  hoveredItemIndex: number | null,
): readonly number[] {
  if (items.length === 0) return EMPTY_ORDER;
  const order = items.map((_, i) => i);
  if (order.length > 1) {
    order.sort((ai, bi) => {
      const a = items[ai];
      const b = items[bi];
      const aSel = a.type === 'event' && a.event.id === selectedEventId ? 2 : ai === hoveredItemIndex ? 1 : 0;
      const bSel = b.type === 'event' && b.event.id === selectedEventId ? 2 : bi === hoveredItemIndex ? 1 : 0;
      if (aSel !== bSel) return aSel - bSel;
      const widthDiff = b.x2 - b.x1 - (a.x2 - a.x1);
      if (widthDiff !== 0) return widthDiff;
      return a.startUs - b.startUs;
    });
  }
  return order;
}

/** Words in the well of a camera that has recorded nothing ("Recording off"). */
export const NOTHING_RECORDED_LABEL = 'Nothing recorded';

export interface SceneSpan {
  readonly x1: number;
  readonly x2: number;
}

/** A stretch of the well that may carry a centred label. */
export interface SceneLabelledSpan extends SceneSpan {
  /** Null when the stretch is too narrow for its label. */
  readonly label: string | null;
  /** Centre of the stretch's visible part. */
  readonly labelX: number;
}

export interface SceneGap extends SceneLabelledSpan {
  /** Where the gap's dash pattern starts (the gap's true start, which may be off the track), so dashes move with time. */
  readonly dashOriginX: number;
}

export interface SceneTick {
  readonly x: number;
  readonly label: string;
  readonly midnight: boolean;
}

/** How the playhead knob is drawn: at rest, grown while pressed, grown again while snapped ("Anatomy"). */
export type KnobState = 'rest' | 'pressed' | 'snapped';

/** The hairline under a hovering mouse. */
export interface SceneHover {
  readonly x: number;
}

export interface ScenePlayhead {
  readonly x: number;
  readonly live: boolean;
  /** At rest when left out. */
  readonly knob?: KnobState;
}

export interface TrackScene {
  readonly widthPx: number;
  readonly wellTop: number;
  readonly wellHeight: number;
  /** Top and height of event marks and cluster pills inside the well, in CSS pixels. */
  readonly markTop: number;
  readonly markHeight: number;
  /** A camera with nothing recorded: the past part of the well, with its label. */
  readonly nothingRecorded: SceneLabelledSpan | null;
  readonly beforeOldest: SceneSpan | null;
  readonly recorded: readonly SceneSpan[];
  readonly subOnly: readonly SceneSpan[];
  readonly gaps: readonly SceneGap[];
  readonly loading: readonly SceneLabelledSpan[];
  readonly future: SceneSpan | null;
  /** Event marks and cluster pills built for the view (with hit zones). */
  readonly items: readonly TrackItemWithHitZone[];
  /** Indices into `items` in back-to-front paint order (wider first, hovered and selected on top). */
  readonly itemDrawOrder: readonly number[];
  /** Plain motion ticks built for the view (drawn along the bottom of the well, under marks). */
  readonly motionTicks: readonly MotionTickWithHitZone[];
  /** Selected event ID, if any; its mark stays highlighted while playing. */
  readonly selectedEventId: string | null;
  /** Selected event bracket in the 16 px head above the well, or null when off-screen or unselected. */
  readonly selectedBracket: SceneSpan | null;
  /** Index into `items` of the mark or cluster pill under a hovering mouse, or null. */
  readonly hoveredItemIndex: number | null;
  readonly ticks: readonly SceneTick[];
  /** x of every local midnight on the track (the model's midnight ticks). */
  readonly midnights: readonly number[];
  /** Null when the playhead is off the track by more than its knob. */
  readonly playhead: ScenePlayhead | null;
  /** The hover hairline, or null when no mouse hovers over empty track. */
  readonly hover: SceneHover | null;
  /**
   * The start of a gap on the track that runs up to now and carries a label with its length, which then grows with
   * now even while now is off the track; null when there is none.
   */
  readonly nowGapStartUs: number | null;
}

export interface TrackSceneInput {
  readonly view: TimelineView;
  readonly prepared: PreparedCoverage;
  readonly loadedDays: ReadonlySet<LocalDayKey>;
  readonly timeZone: string;
  readonly live: boolean;
  /** How the knob is drawn; at rest when left out. */
  readonly knob?: KnobState;
  /** x of a hovering mouse, in CSS pixels from the track's left edge; null or left out when none. */
  readonly hoverX?: number | null;
  /** Events to draw as marks, cluster pills and plain motion ticks; empty when left out. */
  readonly events?: readonly TimelineEvent[];
  /** Pointer kind for mark, pill and hit sizes; inferred from well height when left out. */
  readonly pointer?: PointerKind;
  /** Currently selected event ID (drawn with a bracket in the head and highlighted mark). */
  readonly selectedEventId?: string | null;
  /** Plain motion setting: `'listed'` widens motion tick hit zones; `'faint'` (default) keeps them tight. */
  readonly plainMotion?: PlainMotionSetting;
  /** Track head and well heights, knob diameter and optional mark height, in CSS pixels (from the tokens). */
  readonly sizes: { readonly head: number; readonly well: number; readonly knob: number; readonly markHeight?: number };
}

function labelled(x1: number, x2: number, widthPx: number, label: string | null): SceneLabelledSpan {
  return { x1, x2, label, labelX: (Math.max(x1, 0) + Math.min(x2, widthPx)) / 2 };
}

function resolveHover(
  items: readonly TrackItemWithHitZone[],
  widthPx: number,
  hoverX: number | null,
): { readonly hover: SceneHover | null; readonly hoveredItemIndex: number | null } {
  if (hoverX === null || hoverX < 0 || hoverX > widthPx) {
    return { hover: null, hoveredItemIndex: null };
  }
  const hit = items.length > 0 ? hitTestTrackItems(items, hoverX) : null;
  if (hit !== null) {
    return { hover: null, hoveredItemIndex: items.indexOf(hit) };
  }
  return { hover: { x: hoverX }, hoveredItemIndex: null };
}

/** Builds the scene for one view. The time of "now" is the prepared coverage's. */
export function buildTrackScene(input: TrackSceneInput): TrackScene {
  const {
    view,
    prepared,
    loadedDays,
    timeZone,
    live,
    sizes,
    knob = 'rest',
    hoverX = null,
    events = EMPTY_EVENTS,
    selectedEventId = null,
    plainMotion = 'faint',
  } = input;
  const width = view.widthPx;
  const pointer: PointerKind = input.pointer ?? (sizes.well >= timelineSizes('touch')['--sw-track-well'] ? 'touch' : 'mouse');
  const markHeight = sizes.markHeight ?? timelineSizes(pointer)['--sw-mark-h'];
  const markTop = sizes.head + Math.round((sizes.well - markHeight) / 2) - 3;
  const layout = buildCoverageLayout(prepared, view);

  let nothingRecorded: SceneLabelledSpan | null = null;
  if (layout.noFootage) {
    const x2 = layout.future ? layout.future.x1 : width;
    if (x2 > 0) {
      nothingRecorded = labelled(0, x2, width, x2 >= GAP_LABEL_MIN_WIDTH_PX ? NOTHING_RECORDED_LABEL : null);
    }
  }

  const loading = layout.noFootage
    ? []
    : loadingStretches(view, timeZone, prepared.nowUs, loadedDays, prepared.earliestUs).map((s) =>
        labelled(s.x1, s.x2, width, s.showLabel ? s.label : null),
      );

  const ticks = timelineTicks(view, timeZone).map((t) => ({ x: t.x, label: t.label, midnight: t.isMidnight }));

  const px = playheadX(view);
  const reach = sizes.knob;
  const playhead = px >= -reach && px <= width + reach ? { x: px, live, knob } : null;

  const trackItems =
    events.length > 0
      ? buildTrackItems(events, view, pointer, prepared.nowUs, plainMotion)
      : { items: [], motionTicks: [] };

  let selectedBracket: SceneSpan | null = null;
  if (selectedEventId !== null && events.length > 0) {
    const sel = events.find((e) => e.id === selectedEventId);
    if (sel) {
      const endUs = effectiveEventEndUs(sel, prepared.nowUs);
      const x1 = timeToX(view, sel.startUs);
      const minW = isPlainMotion(sel) ? MOTION_MIN_WIDTH_PX : timelineSizes(pointer)['--sw-mark-min-w'];
      const x2 = Math.max(x1 + minW, timeToX(view, endUs));
      if (x2 > 0 && x1 < width) selectedBracket = { x1, x2 };
    }
  }

  const { hover, hoveredItemIndex } = resolveHover(trackItems.items, width, hoverX);
  const itemDrawOrder = computeItemDrawOrder(trackItems.items, selectedEventId, hoveredItemIndex);

  return {
    widthPx: width,
    wellTop: sizes.head,
    wellHeight: sizes.well,
    markTop,
    markHeight,
    nothingRecorded,
    beforeOldest: layout.beforeOldest ? { x1: layout.beforeOldest.x1, x2: layout.beforeOldest.x2 } : null,
    recorded: layout.recorded.map((r) => ({ x1: r.x1, x2: r.x2 })),
    subOnly: layout.subOnly.map((r) => ({ x1: r.x1, x2: r.x2 })),
    gaps: layout.gaps.map((g) => ({
      ...labelled(g.x1, g.x2, width, g.showLabel ? g.label : null),
      dashOriginX: timeToX(view, g.fullStartUs),
    })),
    loading,
    future: layout.future ? { x1: layout.future.x1, x2: layout.future.x2 } : null,
    items: trackItems.items,
    itemDrawOrder,
    motionTicks: trackItems.motionTicks,
    selectedEventId,
    selectedBracket,
    hoveredItemIndex,
    ticks,
    midnights: ticks.filter((t) => t.midnight).map((t) => t.x),
    playhead,
    hover,
    nowGapStartUs:
      layout.gaps.find((g) => g.showLabel && g.durationUs !== null && g.fullEndUs === prepared.nowUs)?.fullStartUs ?? null,
  };
}

/** Updates only the hover hairline and hovered mark on an existing scene, without rebuilding coverage or marks. */
export function sceneWithHover(scene: TrackScene, hoverX: number | null): TrackScene {
  const { hover, hoveredItemIndex } = resolveHover(scene.items, scene.widthPx, hoverX);
  if (
    scene.hoveredItemIndex === hoveredItemIndex &&
    (scene.hover === hover || (scene.hover !== null && hover !== null && scene.hover.x === hover.x))
  ) {
    return scene;
  }
  const itemDrawOrder =
    hoveredItemIndex === scene.hoveredItemIndex
      ? scene.itemDrawOrder
      : computeItemDrawOrder(scene.items, scene.selectedEventId, hoveredItemIndex);
  return { ...scene, hover, hoveredItemIndex, itemDrawOrder };
}

/** Whether any loading stretch is on the track (the hatch then animates). */
export function sceneHasVisibleLoading(scene: TrackScene): boolean {
  return scene.loading.some((s) => s.x2 > 0 && s.x1 < scene.widthPx && s.x2 > s.x1);
}

/** Whether any active event mark's pulsing right edge is visible on the track. */
export function sceneHasVisibleActive(scene: TrackScene): boolean {
  return scene.items.some((item) => item.type === 'event' && item.active && item.x2 > 0 && item.x2 - 2 < scene.widthPx);
}

/** The day of `timeUs` as the text names it: "today", "yesterday", or its weekday and date ("Thu 10 Dec"). */
function dayName(timeUs: number, nowUs: number, timeZone: string): { name: string; relative: boolean } {
  const label = formatDayLabel(timeUs, nowUs, timeZone);
  if (label === 'Today' || label === 'Yesterday') return { name: label.toLowerCase(), relative: true };
  return { name: label, relative: false };
}

const PLAYHEAD_STATE: Record<ReturnType<typeof coverageAtTime>['kind'], string> = {
  recorded: 'recorded footage there',
  'sub-only': 'only the sub stream recorded there',
  gap: 'no recording there',
  loading: 'footage there still loading',
  'before-oldest': 'before the oldest footage',
  'no-footage': 'nothing recorded on this camera',
  future: 'in the future',
};

/**
 * A short text of what the track shows, for a screen reader: the visible interval and what is at the playhead.
 * Examples: "Showing 11:00 to 12:00 today. Playhead at 11:43, live: recorded footage there." Within one day the day
 * comes last ("11:00 to 12:00 on Thu 10"); across midnight each time has its day in front ("today 22:15 to Mon 14
 * 00:15").
 */
export function describeTrack(
  view: TimelineView,
  prepared: PreparedCoverage,
  timeZone: string,
  live: boolean,
): string {
  const now = prepared.nowUs;
  const start = formatTime(view.startUs, timeZone);
  const end = formatTime(view.endUs, timeZone);
  const sameDay = localDayKeyOf(view.startUs, timeZone) === localDayKeyOf(view.endUs, timeZone);
  const startDay = dayName(view.startUs, now, timeZone);
  const interval = sameDay
    ? `${start} to ${end} ${startDay.relative ? startDay.name : `on ${startDay.name}`}`
    : `${startDay.name} ${start} to ${dayName(view.endUs, now, timeZone).name} ${end}`;
  const state = PLAYHEAD_STATE[coverageAtTime(prepared, view.playheadUs).kind];
  const at = formatTime(view.playheadUs, timeZone);
  return `Showing ${interval}. Playhead at ${at}${live ? ', live' : ''}: ${state}.`;
}
