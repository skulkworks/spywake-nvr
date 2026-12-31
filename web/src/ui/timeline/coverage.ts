import { localDaySpan } from './days';
import { formatDuration, type LocalDayKey } from './timezone';
import { clamp } from './units';
import { timeToX, type TimelineView } from './view';

/** Minimum visible pixel width to show the "No recording · …" gap label (from prototype timeline.js). */
export const GAP_LABEL_MIN_WIDTH_PX = 120;

export type StreamKind = 'main' | 'sub';

/** Matches SummaryRun from GET /coverage (docs/api.md). */
export interface CoverageSummaryRun {
  readonly start_us: number;
  readonly end_us: number;
  readonly recorded_us: number;
}

/** Matches StreamCoverage from GET /coverage (docs/api.md). */
export interface StreamCoverageInput {
  readonly stream: StreamKind;
  readonly earliest_us?: number | null;
  readonly runs: readonly CoverageSummaryRun[];
}

/** Matches StreamFootage from the footage mirror entry (docs/api.md). */
export interface StreamFootageInput {
  readonly earliest_us: number;
  readonly last_end_us?: number | null;
  readonly recording_since_us?: number | null;
  readonly rewrites: number;
}

/** Matches Footage from the footage mirror entry (docs/api.md). */
export interface FootageInput {
  readonly main?: StreamFootageInput | null;
  readonly sub?: StreamFootageInput | null;
}

/** A run that ended between two footage mirror updates, before coverage is refetched. */
export interface EndedStreamRun {
  readonly stream: StreamKind;
  readonly run: CoverageSummaryRun;
}

export interface NormalizedRun {
  readonly startUs: number;
  readonly endUs: number;
  readonly coverageRatio: number;
}

export interface TimeInterval {
  readonly startUs: number;
  readonly endUs: number;
}

export interface GapWithOpenEdges extends TimeInterval {
  readonly openStart: boolean;
  readonly openEnd: boolean;
}

export interface TimelineRegion {
  readonly startUs: number;
  readonly endUs: number;
  readonly x1: number;
  readonly x2: number;
}

export interface CoverageStretch extends TimelineRegion {
  readonly kind: 'recorded' | 'sub-only';
  readonly coverageRatio: number;
}

export interface GapStretch extends TimelineRegion {
  readonly fullStartUs: number;
  readonly fullEndUs: number;
  /** True when the gap touches an unloaded day on its left edge (true start unknown). */
  readonly openStart: boolean;
  /** True when the gap touches an unloaded day on its right edge (true end unknown). */
  readonly openEnd: boolean;
  /** Null when open on either side; otherwise fullEndUs - fullStartUs. */
  readonly durationUs: number | null;
  readonly label: string;
  readonly showLabel: boolean;
}

export interface CoverageLayout {
  readonly earliestUs: number | null;
  /** True when the camera has no retained footage, no earliest_us, and nothing recording. */
  readonly noFootage: boolean;
  readonly recorded: readonly CoverageStretch[];
  readonly subOnly: readonly CoverageStretch[];
  readonly gaps: readonly GapStretch[];
  readonly beforeOldest: TimelineRegion | null;
  readonly future: TimelineRegion | null;
}

export interface PrepareCoverageInput {
  readonly items: readonly StreamCoverageInput[];
  readonly footage?: FootageInput | null;
  /** Runs that ended since coverage was last fetched (from endedRunsFromFootageTransition). */
  readonly endedRuns?: readonly EndedStreamRun[];
  readonly nowUs: number;
  /** Loaded local day keys (YYYY-MM-DD in timeZone). Unloaded days are never drawn as gaps. */
  readonly loadedDays: ReadonlySet<LocalDayKey>;
  readonly timeZone: string;
}

export interface PreparedCoverage {
  readonly nowUs: number;
  readonly earliestUs: number | null;
  readonly noFootage: boolean;
  readonly loadedWindows: readonly TimeInterval[];
  readonly main: readonly NormalizedRun[];
  readonly subOnly: readonly NormalizedRun[];
  readonly any: readonly TimeInterval[];
  readonly gaps: readonly GapWithOpenEdges[];
}

export type CoveragePointState =
  | { readonly kind: 'future' }
  | { readonly kind: 'no-footage' }
  | { readonly kind: 'before-oldest'; readonly earliestUs: number }
  | { readonly kind: 'loading' }
  | { readonly kind: 'recorded' }
  | { readonly kind: 'sub-only' }
  | {
      readonly kind: 'gap';
      readonly startUs: number;
      readonly endUs: number;
      readonly openStart: boolean;
      readonly openEnd: boolean;
    };

function normalizeRuns(runs: readonly CoverageSummaryRun[]): NormalizedRun[] {
  const valid = runs
    .filter((r) => r.end_us > r.start_us)
    .map((r) => ({
      startUs: r.start_us,
      endUs: r.end_us,
      recordedUs: clamp(r.recorded_us, 0, r.end_us - r.start_us),
    }))
    .sort((a, b) => a.startUs - b.startUs || a.endUs - b.endUs);

  const merged: Array<{ startUs: number; endUs: number; recordedUs: number }> = [];
  for (const r of valid) {
    const prev = merged[merged.length - 1];
    if (!prev || r.startUs > prev.endUs) {
      merged.push({ ...r });
      continue;
    }
    if (r.endUs <= prev.endUs) {
      prev.recordedUs = Math.min(prev.endUs - prev.startUs, Math.max(prev.recordedUs, r.recordedUs));
      continue;
    }
    const addedSpan = r.endUs - prev.endUs;
    const rRatio = r.recordedUs / (r.endUs - r.startUs);
    prev.endUs = r.endUs;
    prev.recordedUs = Math.min(prev.endUs - prev.startUs, prev.recordedUs + addedSpan * rRatio);
  }

  return merged.map((m) => ({
    startUs: m.startUs,
    endUs: m.endUs,
    coverageRatio: clamp(m.recordedUs / (m.endUs - m.startUs), 0, 1),
  }));
}

function mergeIntervals(intervals: readonly TimeInterval[]): TimeInterval[] {
  const sorted = intervals
    .filter((i) => i.endUs > i.startUs)
    .sort((a, b) => a.startUs - b.startUs || a.endUs - b.endUs);
  const out: Array<{ startUs: number; endUs: number }> = [];
  for (const iv of sorted) {
    const prev = out[out.length - 1];
    if (!prev || iv.startUs > prev.endUs) {
      out.push({ startUs: iv.startUs, endUs: iv.endUs });
    } else if (iv.endUs > prev.endUs) {
      prev.endUs = iv.endUs;
    }
  }
  return out;
}

/**
 * The parts of `source` that no interval of `mask` covers. Both lists are sorted and disjoint (as normalizeRuns and
 * mergeIntervals leave them), so one walk through each does it: a mask that ends before a run starts can end before
 * no later run either, and is passed for good.
 */
function subtractRuns(
  source: readonly NormalizedRun[],
  mask: readonly TimeInterval[],
): NormalizedRun[] {
  const out: NormalizedRun[] = [];
  let first = 0;
  for (const s of source) {
    while (first < mask.length && mask[first].endUs <= s.startUs) first++;
    let cursor = s.startUs;
    for (let i = first; i < mask.length; i++) {
      const m = mask[i];
      if (m.endUs <= cursor) continue;
      if (m.startUs >= s.endUs) break;
      if (m.startUs > cursor) {
        out.push({ startUs: cursor, endUs: m.startUs, coverageRatio: s.coverageRatio });
      }
      cursor = Math.max(cursor, m.endUs);
    }
    if (cursor < s.endUs) {
      out.push({ startUs: cursor, endUs: s.endUs, coverageRatio: s.coverageRatio });
    }
  }
  return out;
}

/** The parts of `source` inside `windows`, in order. Both lists are sorted and disjoint, as for subtractRuns. */
function intersectRuns(
  source: readonly NormalizedRun[],
  windows: readonly TimeInterval[],
): NormalizedRun[] {
  const out: NormalizedRun[] = [];
  let first = 0;
  for (const s of source) {
    while (first < windows.length && windows[first].endUs <= s.startUs) first++;
    for (let i = first; i < windows.length && windows[i].startUs < s.endUs; i++) {
      const w = windows[i];
      const startUs = Math.max(s.startUs, w.startUs);
      const endUs = Math.min(s.endUs, w.endUs);
      if (endUs > startUs) {
        out.push({ startUs, endUs, coverageRatio: s.coverageRatio });
      }
    }
  }
  return out;
}

/** The parts of [domainStartUs, domainEndUs) that `covered` (sorted and disjoint) leaves out, looking from `from` on. */
function complementIntervals(
  domainStartUs: number,
  domainEndUs: number,
  covered: readonly TimeInterval[],
  from = 0,
): TimeInterval[] {
  if (domainEndUs <= domainStartUs) return [];
  const gaps: TimeInterval[] = [];
  let cursor = domainStartUs;
  for (let i = from; i < covered.length; i++) {
    const c = covered[i];
    if (c.endUs <= cursor) continue;
    if (c.startUs >= domainEndUs) break;
    if (c.startUs > cursor) {
      gaps.push({ startUs: cursor, endUs: c.startUs });
    }
    cursor = Math.max(cursor, c.endUs);
  }
  if (cursor < domainEndUs) {
    gaps.push({ startUs: cursor, endUs: domainEndUs });
  }
  return gaps;
}

function streamEarliestUs(
  stream: StreamKind,
  items: readonly StreamCoverageInput[],
  footage?: FootageInput | null,
): number | null {
  const mirror = footage?.[stream];
  if (mirror) return mirror.earliest_us;

  let earliest: number | null = null;
  for (const item of items) {
    if (item.stream !== stream) continue;
    if (item.earliest_us !== null && item.earliest_us !== undefined) {
      earliest = earliest === null ? item.earliest_us : Math.min(earliest, item.earliest_us);
    }
  }
  return earliest;
}

function resolveEarliestUs(
  items: readonly StreamCoverageInput[],
  footage?: FootageInput | null,
): number | null {
  const candidates: number[] = [];
  const mainEarliest = streamEarliestUs('main', items, footage);
  const subEarliest = streamEarliestUs('sub', items, footage);
  if (mainEarliest !== null) candidates.push(mainEarliest);
  if (subEarliest !== null) candidates.push(subEarliest);

  if (candidates.length > 0) return Math.min(...candidates);

  let fallbackEarliest: number | null = null;
  for (const item of items) {
    for (const r of item.runs) {
      if (r.end_us > r.start_us && (fallbackEarliest === null || r.start_us < fallbackEarliest)) {
        fallbackEarliest = r.start_us;
      }
    }
  }
  if (footage?.main?.recording_since_us != null && (fallbackEarliest === null || footage.main.recording_since_us < fallbackEarliest)) {
    fallbackEarliest = footage.main.recording_since_us;
  }
  if (footage?.sub?.recording_since_us != null && (fallbackEarliest === null || footage.sub.recording_since_us < fallbackEarliest)) {
    fallbackEarliest = footage.sub.recording_since_us;
  }
  return fallbackEarliest;
}

/**
 * Derives any run that ended on main and/or sub between two footage mirror entries so the
 * closed tail [old recording_since_us, new last_end_us) stays drawn without refetching coverage.
 * Handles both recording -> stopped and a stop followed by a new start between two entries.
 */
export function endedRunsFromFootageTransition(
  previous: FootageInput | null | undefined,
  next: FootageInput | null | undefined,
): EndedStreamRun[] {
  const ended: EndedStreamRun[] = [];
  for (const stream of ['main', 'sub'] as const) {
    const prev = previous?.[stream];
    const curr = next?.[stream];
    if (!prev || !curr) continue;
    const prevSince = prev.recording_since_us;
    const nextEnd = curr.last_end_us;
    if (prevSince == null || nextEnd == null || nextEnd <= prevSince) continue;

    const stopped = curr.recording_since_us == null;
    const restarted =
      curr.recording_since_us != null &&
      curr.recording_since_us !== prevSince &&
      nextEnd !== prev.last_end_us &&
      nextEnd <= curr.recording_since_us;

    if (stopped || restarted) {
      ended.push({
        stream,
        run: {
          start_us: prevSince,
          end_us: nextEnd,
          recorded_us: nextEnd - prevSince,
        },
      });
    }
  }
  return ended;
}

/** Coverage as fetched: what prepareCoverage takes, less the time of now, the loaded days and the zone. */
export type CoverageSource = Pick<PrepareCoverageInput, 'items' | 'footage' | 'endedRuns'>;

/** What prepareCoverage works out from the data alone, whatever the time of now. */
interface CoverageData {
  /** Every run as fetched, and the runs that ended since, in order of start. */
  readonly mainRaw: readonly CoverageSummaryRun[];
  readonly subRaw: readonly CoverageSummaryRun[];
  readonly mainSinceUs: number | null;
  readonly subSinceUs: number | null;
  readonly earliestUs: number | null;
  /** The main stream's oldest footage alone (the footage mirror's, else coverage's), for clips of the main stream. */
  readonly mainEarliestUs: number | null;
  /** The loaded days from the oldest footage on, merged, not yet cut at now. */
  readonly dayWindows: readonly TimeInterval[];
}

const byStart = (a: CoverageSummaryRun, b: CoverageSummaryRun) => a.start_us - b.start_us || a.end_us - b.end_us;

function coverageData(input: Omit<PrepareCoverageInput, 'nowUs'>): CoverageData {
  const { items, footage, endedRuns, loadedDays, timeZone } = input;
  const mainRaw: CoverageSummaryRun[] = [];
  const subRaw: CoverageSummaryRun[] = [];
  for (const item of items) {
    const target = item.stream === 'main' ? mainRaw : subRaw;
    for (const run of item.runs) target.push(run);
  }
  for (const ended of endedRuns ?? []) (ended.stream === 'main' ? mainRaw : subRaw).push(ended.run);
  mainRaw.sort(byStart);
  subRaw.sort(byStart);
  const earliestUs = resolveEarliestUs(items, footage);
  const days: TimeInterval[] = [];
  for (const key of loadedDays) {
    const span = localDaySpan(key, timeZone);
    const startUs = earliestUs !== null ? Math.max(span.startUs, earliestUs) : span.startUs;
    if (span.endUs > startUs) days.push({ startUs, endUs: span.endUs });
  }
  return {
    mainRaw,
    subRaw,
    mainSinceUs: footage?.main?.recording_since_us ?? null,
    subSinceUs: footage?.sub?.recording_since_us ?? null,
    earliestUs,
    mainEarliestUs: streamEarliestUs('main', items, footage),
    dayWindows: mergeIntervals(days),
  };
}

/** Index of the first entry of `list` (sorted and disjoint) that ends at or after `timeUs`. */
function firstEndingFrom(list: readonly TimeInterval[], timeUs: number): number {
  let lo = 0;
  let hi = list.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (list[mid].endUs < timeUs) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** Index of the first run of `runs` (in order of start) that starts at or after `timeUs`. */
function firstStartingFrom(runs: readonly CoverageSummaryRun[], timeUs: number): number {
  let lo = 0;
  let hi = runs.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (runs[mid].start_us < timeUs) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** The entries of `list` (sorted and disjoint) that touch [fromUs, toUs], ends included. */
function touching<T extends TimeInterval>(list: readonly T[], fromUs: number, toUs: number): T[] {
  const out: T[] = [];
  for (let i = firstEndingFrom(list, fromUs); i < list.length && list[i].startUs <= toUs; i++) out.push(list[i]);
  return out;
}

/** The loaded windows at `nowUs`: the loaded days cut at now. Merging and cutting commute, so this is cheap. */
function windowsAt(dayWindows: readonly TimeInterval[], nowUs: number): TimeInterval[] {
  const out: TimeInterval[] = [];
  for (const w of dayWindows) {
    const endUs = Math.min(w.endUs, nowUs);
    if (endUs > w.startUs) out.push(endUs === w.endUs ? w : { startUs: w.startUs, endUs });
  }
  return out;
}

const NO_FOOTAGE = (nowUs: number): PreparedCoverage => ({
  nowUs,
  earliestUs: null,
  noFootage: true,
  loadedWindows: [],
  main: [],
  subOnly: [],
  any: [],
  gaps: [],
});

/** The parts of prepared coverage that are lists of stretches. */
type CoverageLists = Pick<PreparedCoverage, 'main' | 'subOnly' | 'any' | 'gaps'>;

/**
 * The lists of prepared coverage at `nowUs`, from the runs that start at or after `fromUs` and the loaded windows
 * from `fromUs` on. No run may cross `fromUs`; with -Infinity it is the whole of prepareCoverage.
 */
function listsFrom(data: CoverageData, nowUs: number, fromUs: number): CoverageLists {
  const mainRaw: CoverageSummaryRun[] = [];
  const subRaw: CoverageSummaryRun[] = [];

  const pushClipped = (target: CoverageSummaryRun[], r: CoverageSummaryRun): void => {
    if (r.start_us < nowUs) {
      const end = Math.min(r.end_us, nowUs);
      if (end > r.start_us) {
        const ratio = r.end_us > r.start_us ? clamp(r.recorded_us / (r.end_us - r.start_us), 0, 1) : 1;
        target.push({ start_us: r.start_us, end_us: end, recorded_us: (end - r.start_us) * ratio });
      }
    }
  };
  for (let i = firstStartingFrom(data.mainRaw, fromUs); i < data.mainRaw.length; i++) pushClipped(mainRaw, data.mainRaw[i]);
  for (let i = firstStartingFrom(data.subRaw, fromUs); i < data.subRaw.length; i++) pushClipped(subRaw, data.subRaw[i]);

  // While recording_since_us is set on the footage mirror, grow the newest run to nowUs.
  if (data.mainSinceUs !== null && data.mainSinceUs < nowUs) {
    mainRaw.push({ start_us: data.mainSinceUs, end_us: nowUs, recorded_us: nowUs - data.mainSinceUs });
  }
  if (data.subSinceUs !== null && data.subSinceUs < nowUs) {
    subRaw.push({ start_us: data.subSinceUs, end_us: nowUs, recorded_us: nowUs - data.subSinceUs });
  }

  const mainAll = normalizeRuns(mainRaw);
  const subAll = normalizeRuns(subRaw);
  const any = mergeIntervals([...mainAll, ...subAll]);
  const { earliestUs } = data;

  // The loaded windows from fromUs on; a gap's open start is judged by its window's true start.
  const windows: TimeInterval[] = [];
  const trueStarts: number[] = [];
  for (const w of windowsAt(touching(data.dayWindows, fromUs, nowUs), nowUs)) {
    if (w.endUs <= fromUs) continue;
    windows.push(w.startUs >= fromUs ? w : { startUs: fromUs, endUs: w.endUs });
    trueStarts.push(w.startUs);
  }
  const main = intersectRuns(mainAll, windows);
  const subOnly = intersectRuns(subtractRuns(subAll, mainAll), windows);

  const gaps: GapWithOpenEdges[] = [];
  // The windows are sorted and disjoint too: footage that ends before one window starts is passed for good.
  let firstAny = 0;
  windows.forEach((w, i) => {
    while (firstAny < any.length && any[firstAny].endUs <= w.startUs) firstAny++;
    for (const g of complementIntervals(w.startUs, w.endUs, any, firstAny)) {
      const openStart = g.startUs === trueStarts[i] && (earliestUs === null || trueStarts[i] > earliestUs);
      const openEnd = g.endUs === w.endUs && w.endUs < nowUs;
      gaps.push({ startUs: g.startUs, endUs: g.endUs, openStart, openEnd });
    }
  });
  return { main, subOnly, any, gaps };
}

function preparedFrom(data: CoverageData, nowUs: number): PreparedCoverage {
  const lists = listsFrom(data, nowUs, -Infinity);
  if (data.earliestUs === null && lists.any.length === 0) return NO_FOOTAGE(nowUs);
  return {
    nowUs,
    earliestUs: data.earliestUs,
    noFootage: false,
    loadedWindows: windowsAt(data.dayWindows, nowUs),
    ...lists,
  };
}

/**
 * Prepares coverage once from raw coverage items, ended runs, footage mirror, nowUs,
 * loaded local days, and recorder time zone. Pass the result to buildCoverageLayout,
 * coverageAtTime and footageStartTimes to avoid repeating merges.
 * A view that redraws as now moves should hold a CoverageHistory instead (prepareCoverageHistory).
 */
export function prepareCoverage(input: PrepareCoverageInput): PreparedCoverage {
  return preparedFrom(coverageData(input), input.nowUs);
}

/**
 * Coverage prepared once when the data changes, for any time of now from `preparedAtUs` on. Everything that ends
 * before `cutUs` cannot change as now moves forward and is kept as prepared; what can (the newest footage, a recording
 * growing to now, the last loaded window and the gaps in it) is worked out again for each now, from the few runs that
 * start at or after `cutUs`. Build one with prepareCoverageHistory whenever the coverage, the footage mirror, the
 * ended runs or the loaded days change, never because now moved; read it with coverageInRange or coverageAt.
 */
export interface CoverageHistory {
  readonly loadedDays: ReadonlySet<LocalDayKey>;
  readonly timeZone: string;
  readonly earliestUs: number | null;
  /** The main stream's oldest footage alone: a clip, always of the main stream, starts no earlier. */
  readonly mainEarliestUs: number | null;
  /** The time of now it was prepared at; an earlier now is prepared from scratch. */
  readonly preparedAtUs: number;
  /** Where the part that now can change begins. */
  readonly cutUs: number;
  /** The stretches that end at or before `cutUs`, as prepared. */
  readonly settled: CoverageLists;
  readonly data: CoverageData;
}

/** Prepares coverage for every time of now from `input.nowUs` on. */
export function prepareCoverageHistory(input: PrepareCoverageInput): CoverageHistory {
  const data = coverageData(input);
  const nowUs = input.nowUs;
  const whole = preparedFrom(data, nowUs);
  // Now first changes anything at the earliest of: now itself, a recording's start, and the start of any run that
  // runs past now (clipped at now today, longer later).
  let changesFrom = nowUs;
  if (data.mainSinceUs !== null) changesFrom = Math.min(changesFrom, data.mainSinceUs);
  if (data.subSinceUs !== null) changesFrom = Math.min(changesFrom, data.subSinceUs);
  for (const r of data.mainRaw) if (r.end_us > nowUs) changesFrom = Math.min(changesFrom, r.start_us);
  for (const r of data.subRaw) if (r.end_us > nowUs) changesFrom = Math.min(changesFrom, r.start_us);
  // Cut where no run crosses: at the start of the footage that changesFrom falls in, or at the end of the footage
  // before it when it falls in a gap (that gap can grow with now, so it goes after the cut).
  let cutUs = -Infinity;
  for (const iv of whole.any) {
    if (iv.startUs > changesFrom) break;
    cutUs = iv.endUs >= changesFrom ? iv.startUs : iv.endUs;
  }
  const upTo = <T extends TimeInterval>(list: readonly T[]) => {
    const after = list.findIndex((x) => x.endUs > cutUs);
    return after < 0 ? list.slice() : list.slice(0, after);
  };
  return {
    loadedDays: input.loadedDays,
    timeZone: input.timeZone,
    earliestUs: data.earliestUs,
    mainEarliestUs: data.mainEarliestUs,
    preparedAtUs: nowUs,
    cutUs,
    settled: { main: upTo(whole.main), subOnly: upTo(whole.subOnly), any: upTo(whole.any), gaps: upTo(whole.gaps) },
    data,
  };
}

/** The whole prepared coverage at `nowUs`, the same as prepareCoverage gives; its lists are as long as the history. */
export function coverageAt(history: CoverageHistory, nowUs: number): PreparedCoverage {
  if (nowUs < history.preparedAtUs) return preparedFrom(history.data, nowUs);
  const tail = listsFrom(history.data, nowUs, history.cutUs);
  const { settled } = history;
  if (history.earliestUs === null && settled.any.length === 0 && tail.any.length === 0) return NO_FOOTAGE(nowUs);
  return {
    nowUs,
    earliestUs: history.earliestUs,
    noFootage: false,
    loadedWindows: windowsAt(history.data.dayWindows, nowUs),
    main: [...settled.main, ...tail.main],
    subOnly: [...settled.subOnly, ...tail.subOnly],
    any: [...settled.any, ...tail.any],
    gaps: [...settled.gaps, ...tail.gaps],
  };
}

/**
 * Prepared coverage at `nowUs` holding only the stretches that touch [fromUs, toUs]. It draws the same layout as the
 * whole for a view inside that interval and answers coverageAtTime the same for any time in it, at a cost that
 * grows with what is in the interval and the newest footage, not with the history loaded.
 */
export function coverageInRange(history: CoverageHistory, nowUs: number, fromUs: number, toUs: number): PreparedCoverage {
  const pick = (whole: PreparedCoverage): PreparedCoverage =>
    whole.noFootage
      ? whole
      : {
          ...whole,
          loadedWindows: touching(whole.loadedWindows, fromUs, toUs),
          main: touching(whole.main, fromUs, toUs),
          subOnly: touching(whole.subOnly, fromUs, toUs),
          any: touching(whole.any, fromUs, toUs),
          gaps: touching(whole.gaps, fromUs, toUs),
        };
  if (nowUs < history.preparedAtUs) return pick(preparedFrom(history.data, nowUs));
  const tail = listsFrom(history.data, nowUs, history.cutUs);
  const { settled } = history;
  if (history.earliestUs === null && settled.any.length === 0 && tail.any.length === 0) return NO_FOOTAGE(nowUs);
  const both = <T extends TimeInterval>(a: readonly T[], b: readonly T[]) => [...touching(a, fromUs, toUs), ...touching(b, fromUs, toUs)];
  return {
    nowUs,
    earliestUs: history.earliestUs,
    noFootage: false,
    loadedWindows: windowsAt(touching(history.data.dayWindows, fromUs, toUs), nowUs).filter((w) => w.endUs >= fromUs),
    main: both(settled.main, tail.main),
    subOnly: both(settled.subOnly, tail.subOnly),
    any: both(settled.any, tail.any),
    gaps: both(settled.gaps, tail.gaps),
  };
}

/**
 * Projects prepared coverage into drawn stretches, gaps with labels, before-oldest,
 * and future regions clipped to the view.
 */
export function buildCoverageLayout(
  prepared: PreparedCoverage,
  view: TimelineView,
): CoverageLayout {
  const { nowUs, earliestUs, noFootage } = prepared;

  const futureStart = Math.max(view.startUs, nowUs);
  const future: TimelineRegion | null =
    view.endUs > futureStart
      ? {
          startUs: futureStart,
          endUs: view.endUs,
          x1: timeToX(view, futureStart),
          x2: timeToX(view, view.endUs),
        }
      : null;

  if (noFootage) {
    return {
      earliestUs: null,
      noFootage: true,
      recorded: [],
      subOnly: [],
      gaps: [],
      beforeOldest: null,
      future,
    };
  }

  const beforeOldestEnd = earliestUs !== null ? Math.min(view.endUs, earliestUs) : view.startUs;
  const beforeOldest: TimelineRegion | null =
    earliestUs !== null && beforeOldestEnd > view.startUs
      ? {
          startUs: view.startUs,
          endUs: beforeOldestEnd,
          x1: timeToX(view, view.startUs),
          x2: timeToX(view, beforeOldestEnd),
        }
      : null;

  const activeStartUs = earliestUs !== null ? Math.max(view.startUs, earliestUs) : view.startUs;
  const activeEndUs = Math.min(view.endUs, nowUs);

  if (activeEndUs <= activeStartUs) {
    return {
      earliestUs,
      noFootage: false,
      recorded: [],
      subOnly: [],
      gaps: [],
      beforeOldest,
      future,
    };
  }

  const clipToView = (
    runs: readonly NormalizedRun[],
    kind: 'recorded' | 'sub-only',
  ): CoverageStretch[] => {
    const out: CoverageStretch[] = [];
    for (const r of runs) {
      const startUs = Math.max(r.startUs, activeStartUs);
      const endUs = Math.min(r.endUs, activeEndUs);
      if (endUs > startUs) {
        out.push({
          kind,
          startUs,
          endUs,
          x1: timeToX(view, startUs),
          x2: timeToX(view, endUs),
          coverageRatio: r.coverageRatio,
        });
      }
    }
    return out;
  };

  const recorded = clipToView(prepared.main, 'recorded');
  const subOnly = clipToView(prepared.subOnly, 'sub-only');

  const gaps: GapStretch[] = [];
  for (const g of prepared.gaps) {
    const startUs = Math.max(g.startUs, activeStartUs);
    const endUs = Math.min(g.endUs, activeEndUs);
    if (endUs <= startUs) continue;
    const x1 = timeToX(view, startUs);
    const x2 = timeToX(view, endUs);
    const durationUs = g.openStart || g.openEnd ? null : g.endUs - g.startUs;
    gaps.push({
      startUs,
      endUs,
      fullStartUs: g.startUs,
      fullEndUs: g.endUs,
      openStart: g.openStart,
      openEnd: g.openEnd,
      durationUs,
      x1,
      x2,
      label: durationUs !== null ? `No recording · ${formatDuration(durationUs)}` : 'No recording',
      showLabel: x2 - x1 >= GAP_LABEL_MIN_WIDTH_PX,
    });
  }

  return {
    earliestUs,
    noFootage: false,
    recorded,
    subOnly,
    gaps,
    beforeOldest,
    future,
  };
}

/** Returns every merged footage run start time (used for drag snapping). */
export function footageStartTimes(prepared: PreparedCoverage): number[] {
  return prepared.any.map((r) => r.startUs);
}

function intervalContainsTime(iv: TimeInterval, timeUs: number, nowUs: number): boolean {
  return iv.startUs <= timeUs && (timeUs < iv.endUs || (timeUs === nowUs && iv.endUs === nowUs));
}

/** Classifies a single instant against prepared coverage (O(runs) without re-merging or Intl calls). */
export function coverageAtTime(
  prepared: PreparedCoverage,
  timeUs: number,
): CoveragePointState {
  if (timeUs > prepared.nowUs) return { kind: 'future' };
  if (prepared.noFootage) return { kind: 'no-footage' };
  if (prepared.earliestUs !== null && timeUs < prepared.earliestUs) {
    return { kind: 'before-oldest', earliestUs: prepared.earliestUs };
  }

  if (!prepared.loadedWindows.some((w) => intervalContainsTime(w, timeUs, prepared.nowUs))) {
    return { kind: 'loading' };
  }

  if (prepared.main.some((r) => intervalContainsTime(r, timeUs, prepared.nowUs))) {
    return { kind: 'recorded' };
  }
  if (prepared.subOnly.some((r) => intervalContainsTime(r, timeUs, prepared.nowUs))) {
    return { kind: 'sub-only' };
  }

  const hit = prepared.gaps.find((g) => g.startUs <= timeUs && timeUs <= g.endUs);
  if (hit) {
    return {
      kind: 'gap',
      startUs: hit.startUs,
      endUs: hit.endUs,
      openStart: hit.openStart,
      openEnd: hit.openEnd,
    };
  }
  return { kind: 'gap', startUs: timeUs, endUs: timeUs, openStart: false, openEnd: false };
}
