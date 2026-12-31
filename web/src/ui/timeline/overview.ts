// The all-cameras timeline's model: its view (a span from 1 h to 24 h ending at now, or panned into
// the past), what it asks the server for (coverage in groups of cameras, activity for the density strips), what a
// row shows at a time, and how the track selects a shared time. Plain TypeScript with no Svelte, DOM or timers.
import type { ActivityBucket } from '../../lib/sw/api';
import type { TypeCounts } from '../events/vehicle-types';
import type { FootageInput, TimeInterval } from './coverage';
import { formatDayLabel, formatTime } from './timezone';
import { clamp, DAY_US, HOUR_US, MIN_US, SEC_US } from './units';

/** The shortest and longest spans the slider and the wheel give (1 h to 24 h). */
export const OVERVIEW_SPAN_MIN_US = HOUR_US;
export const OVERVIEW_SPAN_MAX_US = DAY_US;
/** It opens on the last 24 hours. */
export const OVERVIEW_DEFAULT_SPAN_US = DAY_US;
/** While it follows now the view ends this much of its span past now, so now's line is not on the edge. */
export const OVERVIEW_FUTURE_FRACTION = 0.02;
/** How far back the view pans: the 30 days the camera view's calendar offers. */
export const OVERVIEW_HISTORY_US = 30 * DAY_US;
/** The slider's steps, from 1 h at 0 to 24 h at the end. */
export const OVERVIEW_SLIDER_MAX = 1000;
/** The server's limit on cameras per GET /coverage when /info does not give one (api.md). */
export const COVERAGE_MAX_CAMERAS_DEFAULT = 16;
/** A density bin is never narrower than this on screen. */
export const DENSITY_BIN_PX = 3;
/** Camera rows, time axis and density strip heights in CSS pixels. */
export const OVERVIEW_ROW_PX = 22;
export const OVERVIEW_AXIS_PX = 18;
export const OVERVIEW_DENSITY_PX = 4;
/** The brighter band along the bottom of a row's footage, under the event strip. */
export const OVERVIEW_EDGE_PX = 2;
/** The spans offered by the span label's menu. */
export const OVERVIEW_PRESETS_US: readonly number[] = [1, 6, 12, 24].map((hours) => hours * HOUR_US);
/** The distance a press can move before a drag begins. */
export const OVERVIEW_DRAG_SLOP_PX = { mouse: 4, touch: 8 } as const;

export type OverviewView = {
  readonly spanUs: number;
  /** The time at the right edge, or null while the view follows now. */
  readonly endUs: number | null;
};

export type OverviewRange = { readonly startUs: number; readonly endUs: number };

export function clampOverviewSpan(spanUs: number): number {
  return clamp(Number.isFinite(spanUs) ? spanUs : OVERVIEW_DEFAULT_SPAN_US, OVERVIEW_SPAN_MIN_US, OVERVIEW_SPAN_MAX_US);
}

/** The view's right edge while it follows now. */
function liveEndUs(spanUs: number, nowUs: number): number {
  return nowUs + spanUs * OVERVIEW_FUTURE_FRACTION;
}

/** The interval the view shows at `nowUs`. */
export function overviewRange(view: OverviewView, nowUs: number): OverviewRange {
  const spanUs = clampOverviewSpan(view.spanUs);
  const endUs = view.endUs ?? liveEndUs(spanUs, nowUs);
  return { startUs: endUs - spanUs, endUs };
}

/** A view whose end is kept inside the history and stops following nothing: at or past now's edge it follows now. */
function settle(spanUs: number, endUs: number | null, nowUs: number): OverviewView {
  const span = clampOverviewSpan(spanUs);
  if (endUs === null) return { spanUs: span, endUs: null };
  const live = liveEndUs(span, nowUs);
  if (endUs >= live) return { spanUs: span, endUs: null };
  return { spanUs: span, endUs: Math.max(endUs, nowUs - OVERVIEW_HISTORY_US + span) };
}

/** The view moved by `deltaUs` (negative into the past). */
export function panOverview(view: OverviewView, deltaUs: number, nowUs: number): OverviewView {
  const range = overviewRange(view, nowUs);
  return settle(view.spanUs, range.endUs + deltaUs, nowUs);
}

/**
 * The view at a new span. Without an anchor it keeps its end (and keeps following now); with one, the time
 * `anchor.timeUs` stays at `anchor.fraction` of the width (the wheel, around the pointer).
 */
export function zoomOverview(view: OverviewView, spanUs: number, nowUs: number, anchor?: { readonly timeUs: number; readonly fraction: number }): OverviewView {
  const span = clampOverviewSpan(spanUs);
  if (!anchor) return settle(span, view.endUs, nowUs);
  const startUs = anchor.timeUs - clamp(anchor.fraction, 0, 1) * span;
  return settle(span, startUs + span, nowUs);
}

/**
 * The slider's position (0 to OVERVIEW_SLIDER_MAX) for a span, on a logarithmic scale. The longest span is at 0, so the
 * slider's right end, beside Zoom in, is the closest view.
 */
export function overviewSpanToSlider(spanUs: number): number {
  const ratio = Math.log(clampOverviewSpan(spanUs) / OVERVIEW_SPAN_MIN_US) / Math.log(OVERVIEW_SPAN_MAX_US / OVERVIEW_SPAN_MIN_US);
  return OVERVIEW_SLIDER_MAX - Math.round(ratio * OVERVIEW_SLIDER_MAX);
}

export function overviewSliderToSpan(position: number): number {
  const p = 1 - clamp(Number.isFinite(position) ? position : 0, 0, OVERVIEW_SLIDER_MAX) / OVERVIEW_SLIDER_MAX;
  return clampOverviewSpan(OVERVIEW_SPAN_MIN_US * Math.pow(OVERVIEW_SPAN_MAX_US / OVERVIEW_SPAN_MIN_US, p));
}

/** "Yesterday 12:28 – now", or with the end's own day and time once panned. */
export function overviewRangeLabel(range: OverviewRange, following: boolean, nowUs: number, timeZone: string): string {
  const at = (t: number) => `${formatDayLabel(t, nowUs, timeZone)} ${formatTime(t, timeZone)}`;
  return `${at(range.startUs)} – ${following ? 'now' : at(range.endUs)}`;
}

/**
 * The time whose day the day button names: the selected time while it is in view, now while the view follows it, else
 * the middle of the view. Only a label: a picked day keeps the time of day the grid is at.
 */
export function overviewDayUs(range: OverviewRange, following: boolean, selectedUs: number | null, nowUs: number): number {
  if (selectedUs !== null && range.startUs <= selectedUs && selectedUs <= range.endUs) return selectedUs;
  if (following) return nowUs;
  return Math.round(Math.min(nowUs, (range.startUs + range.endUs) / 2));
}

// ---- What is asked of the server ----

/** The rows' cameras in groups of at most `max` (GET /coverage's `coverage_max_cameras`), in order. */
export function cameraGroups<T>(ids: readonly T[], max: number | null | undefined): T[][] {
  const size = max != null && Number.isFinite(max) && max >= 1 ? Math.floor(max) : COVERAGE_MAX_CAMERAS_DEFAULT;
  const out: T[][] = [];
  for (let i = 0; i < ids.length; i += size) out.push(ids.slice(i, i + size));
  return out;
}

/** Coverage resolutions the view asks at, so zooming a little does not ask again. */
const COVERAGE_STEPS_US: readonly number[] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600].map((s) => s * SEC_US);

/** About a pixel of time: the coarsest step no coarser than a pixel, never finer than a second (GET /coverage's floor). */
export function coverageResolutionUs(spanUs: number, widthPx: number): number {
  if (!(widthPx > 0)) return COVERAGE_STEPS_US[0];
  const perPx = spanUs / widthPx;
  let chosen = COVERAGE_STEPS_US[0];
  for (const step of COVERAGE_STEPS_US) if (step <= perPx) chosen = step;
  return chosen;
}

export type CoverageWindow = { readonly startUs: number; readonly endUs: number; readonly resolutionUs: number };

/**
 * What one coverage request covers for a view: the view and half its span either side, ending no later than now,
 * aligned to the resolution so the same view asks the same thing. When that would be more buckets than the server
 * takes (`coverage_max_buckets`) the resolution is raised until it is not.
 */
export function coverageWindowFor(range: OverviewRange, spanUs: number, widthPx: number, nowUs: number, maxBuckets: number | null | undefined): CoverageWindow {
  const limit = maxBuckets != null && maxBuckets >= 1 ? maxBuckets : Infinity;
  let resolutionUs = coverageResolutionUs(spanUs, widthPx);
  for (;;) {
    const room = Math.floor(limit) * resolutionUs - (range.endUs - range.startUs);
    if (room >= 0) {
      // Half a span either side (the right side no later than now); past the server's limit both margins shrink alike.
      const right = Math.max(0, Math.min(spanUs / 2, nowUs - range.endUs));
      const left = spanUs / 2;
      const scale = Math.min(1, room / Math.max(1, left + right));
      let startUs = Math.floor((range.startUs - left * scale) / resolutionUs) * resolutionUs;
      let endUs = Math.ceil(Math.min(range.endUs + right * scale, Math.max(nowUs, range.startUs)) / resolutionUs) * resolutionUs;
      if (endUs <= startUs) endUs = startUs + resolutionUs;
      while ((endUs - startUs) / resolutionUs > limit && startUs + resolutionUs <= range.startUs) startUs += resolutionUs;
      if ((endUs - startUs) / resolutionUs <= limit) return { startUs, endUs, resolutionUs };
    }
    const next = COVERAGE_STEPS_US.find((step) => step > resolutionUs);
    resolutionUs = next ?? Math.max(2 * resolutionUs, Math.ceil((range.endUs - range.startUs) / limit / SEC_US) * SEC_US);
  }
}

/**
 * Whether coverage already loaded still serves a view: as fine as the view wants, and covering it. A window that
 * reached now (`reachesNow`) covers everything after its start, since the footage mirror grows the newest footage.
 */
export function windowServes(loaded: CoverageWindow & { readonly reachesNow: boolean }, range: OverviewRange, wantedResolutionUs: number): boolean {
  if (loaded.resolutionUs > wantedResolutionUs) return false;
  if (range.startUs < loaded.startUs) return false;
  return loaded.reachesNow || range.endUs <= loaded.endUs;
}

/** Activity resolutions: whole minutes GET /activity takes (at least 60 s). */
const ACTIVITY_STEPS_US: readonly number[] = [1, 2, 5, 10, 15, 30, 60].map((m) => m * MIN_US);

/** The density bins' length: the finest step at which a bin is at least DENSITY_BIN_PX wide, up to an hour. */
export function activityResolutionUs(spanUs: number, widthPx: number): number {
  if (!(widthPx > 0)) return ACTIVITY_STEPS_US[ACTIVITY_STEPS_US.length - 1];
  const wanted = (DENSITY_BIN_PX * spanUs) / widthPx;
  return ACTIVITY_STEPS_US.find((step) => step >= wanted) ?? ACTIVITY_STEPS_US[ACTIVITY_STEPS_US.length - 1];
}

// ---- Density strips ----

export type DensityClass = 'person' | 'vehicle' | 'animal' | 'unknown';
/** On a tie the more important class wins: the order marks, rows and tiles use. */
const DENSITY_ORDER: readonly DensityClass[] = ['person', 'vehicle', 'animal', 'unknown'];

/** How strongly a bin is drawn: one incident faint, two stronger, three or more full. */
export function densityAlpha(count: number): number {
  if (!(count > 0)) return 0;
  if (count === 1) return 0.55;
  if (count === 2) return 0.8;
  return 1;
}

export type DensityBin = {
  readonly startUs: number;
  readonly endUs: number;
  readonly count: number;
  readonly cls: DensityClass;
  readonly byClass: Readonly<Partial<Record<DensityClass, number>>>;
  /** The bucket's counts per class code, from a server that gives them. */
  readonly byType?: TypeCounts;
};

/** The bins to draw from one camera's buckets: those with an incident, coloured by their busiest class. */
export function densityBins(
  buckets: readonly (ActivityBucket & { readonly startUs: number; readonly endUs: number })[],
  classOf: (code: number) => DensityClass,
): DensityBin[] {
  const out: DensityBin[] = [];
  for (const bucket of buckets) {
    if (!(bucket.count > 0)) continue;
    const byClass: Partial<Record<DensityClass, number>> = {};
    for (const [code, n] of Object.entries(bucket.by_class)) {
      if (!(n > 0)) continue;
      const each = classOf(Number(code));
      byClass[each] = (byClass[each] ?? 0) + n;
    }
    if (!Object.keys(byClass).length) byClass.unknown = bucket.count;
    const cls = DENSITY_ORDER.reduce((most, each) => ((byClass[each] ?? 0) > (byClass[most] ?? 0) ? each : most));
    out.push({ startUs: bucket.startUs, endUs: bucket.endUs, count: bucket.count, cls, byClass, byType: bucket.by_type });
  }
  return out;
}

// ---- Pointing and opening ----

export type OverviewLayout = {
  readonly widthPx: number;
  readonly rowHeightPx: number;
  /** The time axis above the first row. */
  readonly axisPx: number;
  readonly rows: number;
};

/** The row and the time under a point in the track's own coordinates, or null off the rows. */
export function overviewHit(x: number, y: number, layout: OverviewLayout, range: OverviewRange): { row: number; timeUs: number } | null {
  if (x < 0 || x > layout.widthPx || layout.widthPx <= 0) return null;
  const row = Math.floor((y - layout.axisPx) / layout.rowHeightPx);
  if (y < layout.axisPx || row < 0 || row >= layout.rows) return null;
  return { row, timeUs: range.startUs + (x / layout.widthPx) * (range.endUs - range.startUs) };
}

/** Read the scrub from the last painted axis, snapping the last two pixels (at least 1.5 s) to live. */
export function overviewTimeAt(x: number, range: OverviewRange, nowUs: number, widthPx: number): number | null {
  if (widthPx <= 0) return null;
  const spanUs = range.endUs - range.startUs;
  const timeUs = Math.max(0, Math.round(range.startUs + clamp(x / widthPx, 0, 1) * spanUs));
  return nowUs - timeUs <= Math.max(1_500_000, (2 * spanUs) / widthPx) ? null : timeUs;
}

// ---- What a row shows ----

export type RowCoverage = 'recorded' | 'sub-only' | 'none' | 'before-oldest' | 'future' | 'loading' | 'retrying' | 'unavailable' | 'no-access';

/** What is known of a row's footage and events (`rowStretches` says what of it is in view). */
export type RowFootage = {
  readonly main: readonly TimeInterval[];
  readonly subOnly: readonly TimeInterval[];
  readonly earliestUs: number | null;
  /** The loaded coverage: from (null for nothing yet) and until (Infinity once it reached now). */
  readonly loadedFromUs: number | null;
  readonly loadedUntilUs: number | null;
  /** Density bins, or null when the strips are not drawn. */
  readonly bins: readonly DensityBin[] | null;
  /** No playback grant, or the server refused the row's coverage: the row's well only. */
  readonly noAccess: boolean;
};

export type RowStretches = {
  readonly recorded: readonly TimeInterval[];
  readonly subOnly: readonly TimeInterval[];
  /** The hours the server has not answered for yet, so they never look like hours without footage. */
  readonly unread: readonly TimeInterval[];
  readonly beforeOldest: readonly TimeInterval[];
  readonly bins: readonly DensityBin[];
  readonly noAccess: boolean;
};

const NOTHING: RowStretches = { recorded: [], subOnly: [], unread: [], beforeOldest: [], bins: [], noAccess: true };

/**
 * What a row has in the hours in view up to now, in the stretches the track draws: the footage only inside the hours
 * loaded, the hours not read yet, and none before the oldest footage, where there is nothing to read. The card says
 * what is here at its time, so it cannot say anything else than the track does. Null: a row with nothing to show.
 */
export function rowStretches(row: RowFootage | null, range: OverviewRange, nowUs: number): RowStretches {
  if (!row || row.noAccess) return NOTHING;
  const end = Math.min(range.endUs, nowUs);
  const cut = (list: readonly TimeInterval[], fromUs: number, untilUs: number) => list
    .map((iv) => ({ startUs: Math.max(iv.startUs, fromUs, range.startUs), endUs: Math.min(iv.endUs, untilUs, end) }))
    .filter((iv) => iv.startUs < iv.endUs);
  const oldest = row.earliestUs ?? -Infinity;
  const from = row.loadedFromUs ?? Infinity;
  const until = row.loadedFromUs === null ? Infinity : row.loadedUntilUs ?? -Infinity;
  return {
    recorded: cut(row.main, from, until),
    subOnly: cut(row.subOnly, from, until),
    unread: cut([{ startUs: -Infinity, endUs: from }, { startUs: until, endUs: Infinity }], oldest, Infinity),
    beforeOldest: cut([{ startUs: -Infinity, endUs: oldest }], -Infinity, Infinity),
    bins: (row.bins ?? []).filter((bin) => bin.startUs < end && bin.endUs > range.startUs).map((bin) => (bin.endUs > nowUs ? { ...bin, endUs: nowUs } : bin)),
    noAccess: false,
  };
}

const holds = (list: readonly TimeInterval[], t: number) => list.some((iv) => iv.startUs <= t && t < iv.endUs);

/**
 * What the track shows of a row at `timeUs`, a time in view. Where nothing is read, `pending` says why: still loading,
 * retrying after a failure, or unavailable once the server refused it.
 */
export function rowCoverageAt(row: RowStretches, timeUs: number, nowUs: number,
  pending: 'loading' | 'retrying' | 'unavailable' = 'loading'): { readonly coverage: RowCoverage; readonly bin: DensityBin | null } {
  const coverage: RowCoverage = timeUs >= nowUs ? 'future'
    : row.noAccess ? (pending === 'unavailable' ? 'unavailable' : 'no-access')
    : holds(row.recorded, timeUs) ? 'recorded'
    : holds(row.subOnly, timeUs) ? 'sub-only'
    : holds(row.beforeOldest, timeUs) ? 'before-oldest'
    : holds(row.unread, timeUs) ? pending
    : 'none';
  return { coverage, bin: row.bins.find((bin) => bin.startUs <= timeUs && timeUs < bin.endUs) ?? null };
}

/**
 * Where a camera's offline tail starts: the end of its newest footage, while its state is offline and neither stream
 * records. Null otherwise (live, turned off, recording, or never recorded).
 */
export function offlineTailFrom(footage: FootageInput | null | undefined, offline: boolean): number | null {
  if (!offline || !footage) return null;
  if (footage.main?.recording_since_us != null || footage.sub?.recording_since_us != null) return null;
  const ends = [footage.main?.last_end_us, footage.sub?.last_end_us].filter((t): t is number => t != null);
  return ends.length ? Math.max(...ends) : null;
}

const CLASS_WORDS: Readonly<Record<DensityClass, [string, string]>> = {
  person: ['person', 'people'],
  vehicle: ['vehicle', 'vehicles'],
  animal: ['animal', 'animals'],
  unknown: ['other', 'others'],
};

export type OverviewCard = {
  readonly title: string;
  /** The bin's times under the pointer, or the time under it; the day follows when it is not today. */
  readonly time: string;
  readonly parts: readonly { readonly cls: DensityClass; readonly text: string }[];
  /** What the row has there, in words, when there are no events to count. */
  readonly note: string | null;
};

export type OverviewCardInput = {
  readonly name: string;
  readonly timeUs: number;
  readonly nowUs: number;
  readonly timeZone: string;
  /** Density strips are drawn: the card counts events. */
  readonly density: boolean;
  /** The density bin under the pointer, if any. */
  readonly bin: DensityBin | null;
  /** The kinds of vehicle in a bin's `byType`, in words (`vehicleTypesText`), or null for none to name. */
  readonly vehicleTypes?: (byType: TypeCounts) => string | null;
  readonly coverage: RowCoverage;
  /** Whether this camera is disabled. */
  readonly disabled?: boolean;
};

const COVERAGE_WORDS: Readonly<Record<RowCoverage, string>> = {
  recorded: 'Recorded',
  'sub-only': 'Recorded at low quality',
  none: 'No recording',
  'before-oldest': 'Before the oldest recording',
  future: 'Later than now',
  loading: 'Loading…',
  retrying: 'Couldn’t load',
  unavailable: 'Couldn’t load',
  'no-access': 'Playback unavailable',
};

/** The card beside the pointer over a row: "Barn · 00:24–00:29 · 2 animals", with the kinds after vehicles: "3 vehicles: 2 cars, 1 cyclist". */
export function overviewCard(input: OverviewCardInput): OverviewCard {
  const { timeZone, nowUs } = input;
  const day = formatDayLabel(input.timeUs, nowUs, timeZone);
  const clock = input.bin
    ? `${formatTime(input.bin.startUs, timeZone)}–${formatTime(Math.min(input.bin.endUs, nowUs), timeZone)}`
    : formatTime(input.timeUs, timeZone);
  const parts = input.density && input.bin
    ? DENSITY_ORDER.filter((cls) => (input.bin!.byClass[cls] ?? 0) > 0).map((cls) => {
        const n = input.bin!.byClass[cls]!;
        const types = cls === 'vehicle' ? input.vehicleTypes?.(input.bin!.byType) : null;
        return { cls, text: `${n} ${CLASS_WORDS[cls][n === 1 ? 0 : 1]}${types ? `: ${types}` : ''}` };
      })
    : [];
  return {
    title: input.disabled ? `${input.name} is disabled` : input.name,
    time: day === 'Today' ? clock : `${clock} · ${day}`,
    parts,
    note: parts.length ? null : COVERAGE_WORDS[input.coverage],
  };
}

export type OverviewCardPlace = { readonly left: number; readonly top: number };

/** From the pointer to the card's side, from the row to the card, and from the card to the sheet's edges. */
const CARD_BESIDE_PX = 10;
const CARD_GAP_PX = 2;
const CARD_EDGE_PX = 4;

/**
 * Where the hover card goes, in the sheet's own coordinates (its padding box, `boundsWidth` by `boundsHeight`): to the
 * right of the pointer, or to its left where the right has no room, so the time pointed at stays in sight; just above
 * its row, or below it for a row too close to the header (`headBottom`), which the card never covers. In a sheet too
 * short for either it stays between the header and the sheet's bottom edge, and one that has no room even there goes
 * above the sheet.
 */
export function placeOverviewCard(input: {
  readonly x: number; readonly rowTop: number; readonly rowBottom: number; readonly headBottom: number;
  readonly width: number; readonly height: number; readonly boundsWidth: number; readonly boundsHeight: number;
}): OverviewCardPlace {
  const { x, rowTop, rowBottom, headBottom, width, height, boundsWidth, boundsHeight } = input;
  const right = x + CARD_BESIDE_PX;
  const left = right + width <= boundsWidth - CARD_EDGE_PX ? right : x - CARD_BESIDE_PX - width;
  const above = rowTop - CARD_GAP_PX - height;
  const top = above >= headBottom ? above : rowBottom + CARD_GAP_PX;
  return {
    left: clamp(left, CARD_EDGE_PX, Math.max(CARD_EDGE_PX, boundsWidth - width - CARD_EDGE_PX)),
    top: headBottom + height > boundsHeight ? -height - CARD_GAP_PX : Math.max(headBottom, Math.min(top, boundsHeight - height - CARD_EDGE_PX)),
  };
}
