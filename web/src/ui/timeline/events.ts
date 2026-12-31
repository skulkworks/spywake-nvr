import { timelineSizes, type PointerKind } from './sizes';
import { clamp } from './units';
import {
  FIXED_PLAYHEAD_FRACTION,
  MOVING_LIVE_FUTURE_FRACTION,
  TRACK_FIT_MARGIN,
  createTimelineView,
  timeToX,
  type TimelineView,
} from './view';
import { SPAN_MIN_US, clampSpanUs } from './zoom';

export type PrimaryEventClass = 'person' | 'vehicle' | 'animal';
/** Any class that draws as a full mark (known primary classes, left/removed objects, camera-reported events, and unknown/other object classes). */
export type MarkEventClass = PrimaryEventClass | 'left_object' | 'camera' | 'unknown';
export type EventClass = MarkEventClass | 'motion';

/** Plain motion display setting: faint ticks not listed (default), ticks and listed, or hidden. */
export type PlainMotionSetting = 'faint' | 'listed' | 'hidden';

/** Minimum number of touching marks that collapse into a cluster pill. */
export const CLUSTER_MIN_COUNT = 3;
/** Maximum pixel gap between drawn marks that counts as touching for clustering (from prototype timeline.js). */
export const CLUSTER_TOUCH_GAP_PX = 3;
/** Padding factor when zooming into a tapped cluster pill (from prototype timeline.js). */
export const CLUSTER_ZOOM_PADDING = 1.4;
/** Height of plain motion ticks along the bottom of the well. */
export const MOTION_TICK_HEIGHT_PX = 3;
/** Minimum drawn width of a plain motion tick (from prototype timeline.js). */
export const MOTION_MIN_WIDTH_PX = 2;

const OFFSCREEN_CLUSTER_MARGIN_PX = 40;
/** Display and priority order for primary classes on marks, stripes and cluster segments. */
export const PRIMARY_CLASS_ORDER: readonly PrimaryEventClass[] = ['person', 'vehicle', 'animal'];
/** Display and priority order for all mark classes (known primaries first, left/removed objects, camera events, unknown/other last). */
export const MARK_CLASS_ORDER: readonly MarkEventClass[] = ['person', 'vehicle', 'animal', 'left_object', 'camera', 'unknown'];

export interface TimelineEvent {
  readonly id: string;
  readonly startUs: number;
  readonly endUs: number;
  readonly classes: readonly EventClass[];
  /** Someone riding is in it (a cyclist or motorcyclist): drawn as a person, counted as a vehicle too. */
  readonly rider?: boolean;
  readonly active?: boolean;
  readonly headline?: string;
  /** In an area search: where it opens, a moment before it reached the area. Absent, it opens at its start. */
  readonly opensUs?: number;
  /** For a step in an area search, whose start is where the event opens: the event itself. */
  readonly stepOf?: TimelineEvent;
}

export interface MotionTick {
  readonly event: TimelineEvent;
  readonly startUs: number;
  readonly endUs: number;
  readonly x1: number;
  readonly x2: number;
  readonly heightPx: number;
}

export interface EventMark {
  readonly type: 'event';
  readonly event: TimelineEvent;
  readonly startUs: number;
  readonly endUs: number;
  readonly active: boolean;
  readonly primaryClass: MarkEventClass;
  readonly secondaryClass: MarkEventClass | null;
  readonly x1: number;
  readonly x2: number;
  readonly heightPx: number;
}

export interface ClusterSegment {
  readonly cls: MarkEventClass;
  readonly count: number;
  readonly fraction: number;
  readonly x1: number;
  readonly x2: number;
}

export interface ClusterPill {
  readonly type: 'cluster';
  readonly events: readonly TimelineEvent[];
  readonly count: number;
  /** Events per class for the card: an event with several classes, or a rider, is counted under each of person, vehicle and animal it has. `segments` count each event once. */
  readonly counts: Readonly<Record<PrimaryEventClass, number> & { readonly left_object?: number; readonly camera?: number; readonly unknown?: number }>;
  readonly segments: readonly ClusterSegment[];
  readonly startUs: number;
  readonly endUs: number;
  readonly x1: number;
  readonly x2: number;
  readonly heightPx: number;
}

export type TrackItem = EventMark | ClusterPill;

export interface HitZone {
  readonly hitX1: number;
  readonly hitX2: number;
}

export type TrackItemWithHitZone = TrackItem & HitZone;

export interface MotionTickWithHitZone extends MotionTick, HitZone {
  readonly type: 'motion';
}

export type TrackHit = TrackItemWithHitZone | MotionTickWithHitZone;

export interface TrackItemsLayout {
  readonly items: readonly TrackItemWithHitZone[];
  readonly motionTicks: readonly MotionTickWithHitZone[];
}

export function isPlainMotion(event: TimelineEvent): boolean {
  return event.classes.length === 0 || event.classes.every((c) => c === 'motion');
}

export function effectiveEventEndUs(event: TimelineEvent, nowUs: number): number {
  if (event.active) return Math.max(event.endUs, nowUs);
  return Math.max(event.startUs, Math.min(event.endUs, nowUs));
}

function primaryAndSecondaryClass(
  classes: readonly EventClass[],
): { primary: MarkEventClass; secondary: MarkEventClass | null } {
  let primary: MarkEventClass | null = null;
  let secondary: MarkEventClass | null = null;
  for (const cls of MARK_CLASS_ORDER) {
    if (!classes.includes(cls)) continue;
    if (primary === null) primary = cls;
    else {
      secondary = cls;
      break;
    }
  }
  return { primary: primary ?? 'unknown', secondary };
}

interface HitTargetBox {
  readonly x1: number;
  readonly x2: number;
  readonly startUs: number;
}

function applyHitZones<T extends HitTargetBox>(
  items: readonly T[],
  minHitW: number,
): Array<T & HitZone> {
  const sorted = [...items].sort(
    (a, b) => a.x1 - b.x1 || a.x2 - b.x2 || a.startUs - b.startUs,
  );

  const zones = sorted.map((item) => {
    const w = item.x2 - item.x1;
    const pad = Math.max(0, (minHitW - w) / 2);
    return {
      hitX1: item.x1 - pad,
      hitX2: item.x2 + pad,
    };
  });

  for (let i = 0; i < sorted.length; i++) {
    const left = sorted[i];
    for (let j = i + 1; j < sorted.length; j++) {
      const right = sorted[j];
      // Once right's drawn box is beyond left's padded zone + minHitW, no later item can overlap left's zone.
      if (right.x1 >= zones[i].hitX2 + minHitW) break;
      // Only split padding between items whose drawn boxes do not overlap.
      if (left.x2 > right.x1) continue;
      if (zones[i].hitX2 <= zones[j].hitX1) continue;

      const mid = (left.x2 + right.x1) / 2;
      const split = clamp(mid, zones[j].hitX1, zones[i].hitX2);
      zones[i].hitX2 = Math.max(left.x2, Math.min(zones[i].hitX2, split));
      zones[j].hitX1 = Math.min(right.x1, Math.max(zones[j].hitX1, split));
    }
  }

  return sorted.map((item, idx) => ({
    ...item,
    hitX1: zones[idx].hitX1,
    hitX2: zones[idx].hitX2,
  }));
}

function hitTestBoxes<T extends HitTargetBox & HitZone>(
  items: readonly T[],
  x: number,
): T | null {
  let bestDirect: T | null = null;
  let bestDirectWidth = Infinity;
  let bestDirectStart = -Infinity;

  for (const item of items) {
    if (x < item.x1 || x > item.x2) continue;
    const width = item.x2 - item.x1;
    if (
      width < bestDirectWidth ||
      (width === bestDirectWidth && item.startUs > bestDirectStart)
    ) {
      bestDirect = item;
      bestDirectWidth = width;
      bestDirectStart = item.startUs;
    }
  }
  if (bestDirect) return bestDirect;

  let bestPadded: T | null = null;
  let bestDist = Infinity;
  let bestWidth = Infinity;
  let bestStart = -Infinity;

  for (const item of items) {
    if (x < item.hitX1 || x > item.hitX2) continue;
    const dist = Math.max(0, item.x1 - x, x - item.x2);
    const width = item.x2 - item.x1;
    if (
      dist < bestDist ||
      (dist === bestDist && width < bestWidth) ||
      (dist === bestDist && width === bestWidth && item.startUs > bestStart)
    ) {
      bestPadded = item;
      bestDist = dist;
      bestWidth = width;
      bestStart = item.startUs;
    }
  }

  return bestPadded;
}

/**
 * Widens each item's hit zone to the pointer-appropriate minimum (--sw-event-hit: 28 px mouse,
 * 44 px touch). Between items whose drawn boxes do not overlap, overlapping padding is split
 * at the midpoint between their drawn edges without ever cutting into either item's own drawn box.
 */
export function computeHitZones(
  items: readonly TrackItem[],
  pointer: PointerKind,
): TrackItemWithHitZone[] {
  return applyHitZones(items, timelineSizes(pointer)['--sw-event-hit']);
}

/**
 * Computes hit zones for plain motion ticks according to the plain-motion setting:
 * - `'listed'`: widened to `--sw-event-hit` (28 px mouse, 44 px touch) with midpoint splits.
 * - `'faint'` (default) / `'hidden'`: no widened event zone — only the tick's drawn extent
 *   (at least `--sw-mark-min-w`: 8 px mouse, 10 px touch), so taps near faint ticks still seek.
 */
export function computeMotionHitZones(
  ticks: readonly MotionTick[],
  pointer: PointerKind,
  plainMotion: PlainMotionSetting = 'faint',
): MotionTickWithHitZone[] {
  const sizes = timelineSizes(pointer);
  const minHitW = plainMotion === 'listed' ? sizes['--sw-event-hit'] : sizes['--sw-mark-min-w'];
  return applyHitZones(
    ticks.map((tick) => ({ ...tick, type: 'motion' as const })),
    minHitW,
  );
}

/**
 * Hit-tests an x coordinate against track items with precomputed hit zones.
 * - Any drawn box containing x wins over padded zones; when drawn boxes overlap,
 *   the narrowest box (drawn on top) wins, with ties broken by later startUs.
 * - Outside all drawn boxes, the padded zone whose drawn box edge is nearest wins
 *   (ties broken by narrowest box, then later startUs).
 */
export function hitTestTrackItems(
  items: readonly TrackItemWithHitZone[],
  x: number,
): TrackItemWithHitZone | null {
  return hitTestBoxes(items, x);
}

/**
 * Hit-tests an x coordinate against a built track layout: marks and cluster pills
 * always take priority over plain motion ticks drawn underneath them.
 */
export function hitTestTrackLayout(
  layout: TrackItemsLayout,
  x: number,
): TrackHit | null {
  return hitTestTrackItems(layout.items, x) ?? hitTestBoxes(layout.motionTicks, x);
}

let trackItemsBuildCount = 0;

/** Total `buildTrackItems` calls since module load (for verifying hover/tick paths do not rebuild layout). */
export function trackItemsBuilds(): number {
  return trackItemsBuildCount;
}

/**
 * Builds drawn event marks, cluster pills (3+ touching marks when span > 5 min),
 * midpoint-split hit zones, and plain motion ticks for a view.
 */
export function buildTrackItems(
  events: readonly TimelineEvent[],
  view: TimelineView,
  pointer: PointerKind,
  nowUs: number,
  plainMotion: PlainMotionSetting = 'faint',
): TrackItemsLayout {
  trackItemsBuildCount++;
  const sizes = timelineSizes(pointer);
  const markH = sizes['--sw-mark-h'];
  const markMinW = sizes['--sw-mark-min-w'];
  const clusterMinW = sizes['--sw-cluster-min-w'];

  const marks: EventMark[] = [];
  const motionTicks: MotionTick[] = [];

  for (const event of events) {
    const endUs = effectiveEventEndUs(event, nowUs);
    const x1 = timeToX(view, event.startUs);
    const rawX2 = timeToX(view, endUs);

    if (isPlainMotion(event)) {
      const x2 = Math.max(x1 + MOTION_MIN_WIDTH_PX, rawX2);
      if (x2 <= 0 || x1 >= view.widthPx) continue;
      motionTicks.push({
        event,
        startUs: event.startUs,
        endUs,
        x1,
        x2,
        heightPx: MOTION_TICK_HEIGHT_PX,
      });
      continue;
    }

    const x2 = Math.max(x1 + markMinW, rawX2);
    if (x2 < -OFFSCREEN_CLUSTER_MARGIN_PX || x1 > view.widthPx + OFFSCREEN_CLUSTER_MARGIN_PX) {
      continue;
    }
    const { primary, secondary } = primaryAndSecondaryClass(event.classes);
    marks.push({
      type: 'event',
      event,
      startUs: event.startUs,
      endUs,
      active: Boolean(event.active),
      primaryClass: primary,
      secondaryClass: secondary,
      x1,
      x2,
      heightPx: markH,
    });
  }

  marks.sort(
    (a, b) => a.x1 - b.x1 || a.startUs - b.startUs || a.event.id.localeCompare(b.event.id),
  );
  motionTicks.sort((a, b) => a.x1 - b.x1 || a.startUs - b.startUs);

  // At the shortest span (5 min) there is no clustering.
  const canCluster = view.spanUs > SPAN_MIN_US;
  const rawItems: TrackItem[] = [];
  let run: EventMark[] = [];
  let runMaxX2 = -Infinity;

  const flush = (): void => {
    if (run.length === 0) return;
    if (canCluster && run.length >= CLUSTER_MIN_COUNT) {
      let x1 = Infinity;
      let maxX2 = -Infinity;
      let startUs = Infinity;
      let endUs = -Infinity;
      const counts: Record<PrimaryEventClass, number> & { left_object?: number; camera?: number; unknown?: number } = {
        person: 0,
        vehicle: 0,
        animal: 0,
      };
      const drawn = { person: 0, vehicle: 0, animal: 0 };
      let leftObjectCount = 0;
      let cameraCount = 0;
      let unknownCount = 0;

      for (const m of run) {
        if (m.x1 < x1) x1 = m.x1;
        if (m.x2 > maxX2) maxX2 = m.x2;
        if (m.startUs < startUs) startUs = m.startUs;
        if (m.endUs > endUs) endUs = m.endUs;
        if (m.primaryClass === 'unknown') unknownCount++;
        else if (m.primaryClass === 'left_object') leftObjectCount++;
        else if (m.primaryClass === 'camera') cameraCount++;
        else {
          drawn[m.primaryClass]++;
          for (const cls of PRIMARY_CLASS_ORDER) {
            if (m.event.classes.includes(cls) || (cls === 'vehicle' && m.event.rider)) counts[cls]++;
          }
        }
      }
      if (leftObjectCount > 0) counts.left_object = leftObjectCount;
      if (cameraCount > 0) counts.camera = cameraCount;
      if (unknownCount > 0) counts.unknown = unknownCount;

      const x2 = Math.max(maxX2, x1 + clusterMinW);
      const pillW = x2 - x1;
      const total = run.length;
      const segments: ClusterSegment[] = [];
      let cursor = x1;
      for (const cls of MARK_CLASS_ORDER) {
        const count = cls === 'unknown' ? unknownCount : cls === 'left_object' ? leftObjectCount : cls === 'camera' ? cameraCount : drawn[cls];
        if (count === 0) continue;
        const fraction = count / total;
        const segW = fraction * pillW;
        segments.push({
          cls,
          count,
          fraction,
          x1: cursor,
          x2: cursor + segW,
        });
        cursor += segW;
      }

      rawItems.push({
        type: 'cluster',
        events: run.map((m) => m.event),
        count: total,
        counts,
        segments,
        startUs,
        endUs,
        x1,
        x2,
        heightPx: markH,
      });
    } else {
      for (const m of run) rawItems.push(m);
    }
    run = [];
    runMaxX2 = -Infinity;
  };

  for (const m of marks) {
    if (run.length > 0 && m.x1 > runMaxX2 + CLUSTER_TOUCH_GAP_PX) {
      flush();
    }
    run.push(m);
    if (m.x2 > runMaxX2) runMaxX2 = m.x2;
  }
  flush();

  const visibleItems = rawItems.filter((item) => item.x2 > 0 && item.x1 < view.widthPx);
  return {
    items: computeHitZones(visibleItems, pointer),
    motionTicks: computeMotionHitZones(motionTicks, pointer, plainMotion),
  };
}

/**
 * The view a tap on a cluster pill goes to ("Picking and opening events"): the playhead on the start
 * of the cluster's first event, and the view fitted to the cluster the way a pick fits its row. The span is the
 * cluster's with its padding (CLUSTER_ZOOM_PADDING), widened until the whole cluster is in view with the playhead
 * where the track model puts it (fixed: three quarters along, so the cluster must fit in the quarter to its right, less
 * TRACK_FIT_MARGIN; moving: the cluster centred). While the cluster is still one pill the view zooms in further, never
 * below the shortest span (SPAN_MIN_US, where there is no clustering): first to the fit, then, if it is still one pill
 * there (marks that touch at any width of the cluster), on in until the marks in view separate, the first at the
 * playhead and the rest running on to the right.
 */
export function viewForClusterTap(
  cluster: ClusterPill,
  currentView: TimelineView,
  pointer: PointerKind,
  nowUs: number,
): TimelineView {
  const playheadUs = cluster.startUs;
  const clusterSpanUs = Math.max(0, cluster.endUs - cluster.startUs);
  const midUs = (cluster.startUs + cluster.endUs) / 2;
  const fixed = currentView.model === 'fixed';
  const fitUs = clampSpanUs(Math.ceil(
    clusterSpanUs / (fixed ? 1 - FIXED_PLAYHEAD_FRACTION - TRACK_FIT_MARGIN : 1 - 2 * TRACK_FIT_MARGIN),
  ));

  const viewAt = (spanUs: number): TimelineView => fixed
    ? createTimelineView({ model: 'fixed', playheadUs, spanUs, widthPx: currentView.widthPx })
    : createTimelineView({
      model: 'moving',
      playheadUs,
      spanUs,
      widthPx: currentView.widthPx,
      viewEndUs: Math.min(midUs + spanUs / 2, nowUs + spanUs * MOVING_LIVE_FUTURE_FRACTION),
    });
  // The cluster's marks in view are still drawn as one pill.
  const onePill = (view: TimelineView): boolean => {
    const { items } = buildTrackItems(cluster.events, view, pointer, nowUs);
    return items.length === 1 && items[0].type === 'cluster';
  };

  let spanUs = Math.max(clampSpanUs(Math.round(clusterSpanUs * CLUSTER_ZOOM_PADDING)), fitUs);
  let view = viewAt(spanUs);
  while (spanUs > SPAN_MIN_US && onePill(view)) {
    spanUs = clampSpanUs(spanUs > fitUs ? Math.max(fitUs, Math.round(spanUs / 2)) : Math.round(spanUs / 2));
    view = viewAt(spanUs);
  }
  return view;
}

/**
 * Picks the event under the playhead during a drag or scrub, for the preview card:
 * 1. An event the playhead is snapped to.
 * 2. The narrowest non-motion event whose time range spans `timeUs`.
 * 3. The narrowest drawn `EventMark` whose visual box contains `playheadXPx`.
 * 4. The narrowest plain-motion event spanning `timeUs` (or drawn motion tick containing `playheadXPx`).
 */
export function eventAtScrubTime(
  events: readonly TimelineEvent[],
  layout: TrackItemsLayout,
  timeUs: number,
  playheadXPx: number,
  nowUs: number,
  snappedEvent: TimelineEvent | null = null,
): TimelineEvent | null {
  if (snappedEvent) return snappedEvent;

  let bestObj: TimelineEvent | null = null;
  let bestObjDur = Infinity;
  let bestObjStart = -Infinity;
  for (const e of events) {
    if (isPlainMotion(e)) continue;
    if (e.startUs > timeUs) continue;
    const endUs = effectiveEventEndUs(e, nowUs);
    if (timeUs > endUs) continue;
    const dur = endUs - e.startUs;
    if (dur < bestObjDur || (dur === bestObjDur && e.startUs > bestObjStart)) {
      bestObj = e;
      bestObjDur = dur;
      bestObjStart = e.startUs;
    }
  }
  if (bestObj) return bestObj;

  let bestMark: EventMark | null = null;
  let bestMarkW = Infinity;
  let bestMarkStart = -Infinity;
  for (const item of layout.items) {
    if (item.type !== 'event') continue;
    if (playheadXPx < item.x1 || playheadXPx > item.x2) continue;
    const w = item.x2 - item.x1;
    if (w < bestMarkW || (w === bestMarkW && item.startUs > bestMarkStart)) {
      bestMark = item;
      bestMarkW = w;
      bestMarkStart = item.startUs;
    }
  }
  if (bestMark) return bestMark.event;

  let bestMotion: TimelineEvent | null = null;
  let bestMotionDur = Infinity;
  let bestMotionStart = -Infinity;
  for (const e of events) {
    if (!isPlainMotion(e)) continue;
    if (e.startUs > timeUs) continue;
    const endUs = effectiveEventEndUs(e, nowUs);
    if (timeUs > endUs) continue;
    const dur = endUs - e.startUs;
    if (dur < bestMotionDur || (dur === bestMotionDur && e.startUs > bestMotionStart)) {
      bestMotion = e;
      bestMotionDur = dur;
      bestMotionStart = e.startUs;
    }
  }
  if (bestMotion) return bestMotion;

  for (const tick of layout.motionTicks) {
    if (playheadXPx >= tick.x1 && playheadXPx <= tick.x2) return tick.event;
  }

  return null;
}
