// Coverage for the all-cameras timeline: one GET /coverage per group of cameras (at most `coverage_max_cameras` in
// each) for the window the view needs, kept current from the footage mirror, asked again when the view leaves what
// was loaded or a camera's footage is rewritten. Each row reads a CoverageHistory for its camera.
// Plain TypeScript with no Svelte, DOM or global timers.
import {
  endedRunsFromFootageTransition,
  prepareCoverageHistory,
  type CoverageHistory,
  type EndedStreamRun,
  type FootageInput,
  type StreamCoverageInput,
} from './coverage';
import type { Clock, CoverageSummaryFetcher } from './coverage-loader';
import { daysInInterval } from './days';
import { cameraGroups, coverageWindowFor, OVERVIEW_HISTORY_US, windowServes, type CoverageWindow, type OverviewRange } from './overview';
import { DAY_US } from './units';

/** A new window is asked for once the view has been still this long, so a drag asks once, not at every move. */
export const OVERVIEW_SETTLE_MS = 250;
/** Windows kept per group, most recently used first, so going back to one asks nothing. */
export const OVERVIEW_CACHED_WINDOWS = 4;
const BACKOFF_BASE_MS = 250;
const BACKOFF_CAP_MS = 10_000;

export type OverviewCoverageOptions = {
  readonly fetchSummary: CoverageSummaryFetcher;
  readonly clock: Clock;
  readonly timeZone: string;
  /** `/info.limits.coverage_max_cameras` (16 when absent). */
  readonly maxCameras?: number | null;
  /** `/info.limits.coverage_max_buckets`. */
  readonly maxBuckets?: number | null;
  readonly random?: () => number;
};

type Loaded = CoverageWindow & { readonly reachesNow: boolean };

/** One reply: its window, each camera's coverage in it, and the mirror's sequence when it was asked for. */
interface Entry {
  readonly window: Loaded;
  readonly items: ReadonlyMap<string, readonly StreamCoverageInput[]>;
  readonly seq: number;
}

interface Group {
  readonly key: string;
  readonly ids: readonly string[];
  /** The window the rows show. */
  current: Entry | null;
  /** Recent replies, most recently used first (the current one among them), at most OVERVIEW_CACHED_WINDOWS. */
  cache: Entry[];
  /** `refresh`: asked because what was loaded went stale (a rewrite, a reload), so it replaces the cache. */
  out: { controller: AbortController; window: CoverageWindow; reachesNow: boolean; seq: number; refresh: boolean } | null;
  /** A wait before asking again for a window that failed; dropped when the view no longer wants that window. */
  retry: { readonly cancel: () => void; readonly window: Loaded } | null;
  /** Whether this group has ever been asked for: only its first request goes at once, any replacement settles first. */
  asked: boolean;
  /**
   * The server's Retry-After for this group, as a clock time: nothing is asked for it before then, for any window. Kept
   * through suspend() and reload() (a resnapshot), unlike the retry, which belongs to the window that failed.
   */
  notBefore: number;
  /** The timer that asks again once `notBefore` has passed, while the view wants something. */
  wait: (() => void) | null;
  failures: number;
  /** Refused by the server (404, 4xx): not asked again until reload() or the cameras change. */
  refused: boolean;
  /** Asked again even though the window serves (a rewrite, a reload). */
  stale: boolean;
}

interface Row {
  footage: FootageInput | null;
  ended: { entry: EndedStreamRun; seq: number }[];
  history: CoverageHistory | null;
  /** The reply the history was built from. */
  historyOf: Entry | null;
  /** How many local days the history covers. */
  historyDays: number;
  /** The history holds the loaded days up to here; a later now prepares it again. */
  daysUntilUs: number;
}

/**
 * The oldest time a row keeps anything for: the 30 days the sheet pans back to, and a day more for the local day the
 * oldest view starts in. While the sheet follows now no reply comes in to replace its window, so without this the
 * ended runs and the history's days would grow for as long as it stays open.
 */
/** The streams every coverage request asks for. */
const OVERVIEW_STREAMS: readonly string[] = ['main', 'sub'];

/** Whether a reply has a run the mirror saw end: asked for after it ended, for an interval and stream covering it. */
function replyHas(entry: Entry, ended: { entry: EndedStreamRun; seq: number }): boolean {
  const { run, stream } = ended.entry;
  return ended.seq <= entry.seq && OVERVIEW_STREAMS.includes(stream) &&
    entry.window.startUs <= run.start_us && run.end_us <= entry.window.endUs;
}

const horizonUs = (nowUs: number) => nowUs - OVERVIEW_HISTORY_US - DAY_US;

const sameStream = (a: FootageInput['main'], b: FootageInput['main']) =>
  (a ?? null) === (b ?? null) || (!!a && !!b && a.earliest_us === b.earliest_us && (a.last_end_us ?? null) === (b.last_end_us ?? null) &&
    (a.recording_since_us ?? null) === (b.recording_since_us ?? null) && a.rewrites === b.rewrites);
const sameFootage = (a: FootageInput | null, b: FootageInput | null) => a === b || (sameStream(a?.main, b?.main) && sameStream(a?.sub, b?.sub));
const rewritten = (a: FootageInput | null, b: FootageInput | null) =>
  !!a && !!b && ((a.main?.rewrites ?? 0) !== (b.main?.rewrites ?? 0) || (a.sub?.rewrites ?? 0) !== (b.sub?.rewrites ?? 0));

export class OverviewCoverage {
  private readonly options: OverviewCoverageOptions;
  private readonly random: () => number;
  private readonly listeners = new Set<() => void>();
  private groups: Group[] = [];
  private readonly rows = new Map<string, Row>();
  private view: { range: OverviewRange; spanUs: number; widthPx: number; nowUs: number } | null = null;
  private cancelSettle: (() => void) | null = null;
  private seq = 0;
  private started = 0;
  private disposed = false;
  private held = false;
  private stoppedValue = false;
  private failedValue: ReadonlySet<string> = new Set();

  constructor(options: OverviewCoverageOptions) {
    this.options = options;
    this.random = options.random ?? Math.random;
  }

  /** Requests started, for tests and the page's counters. */
  get requests(): number {
    return this.started;
  }

  get inFlight(): number {
    return this.groups.filter((group) => group.out).length;
  }

  /** The server said this sign-in is over (401): nothing more is asked; the session makes a new loader. */
  get stopped(): boolean {
    return this.stoppedValue;
  }

  /** Cameras whose group the server refused. */
  get failed(): ReadonlySet<string> {
    return this.failedValue;
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** The cameras of the rows, in their order, that may be asked about (those with the playback grant). */
  setCameras(ids: readonly string[]): void {
    if (this.disposed) return;
    const old = new Map(this.groups.map((group) => [group.key, group]));
    const next: Group[] = [];
    for (const groupIds of cameraGroups(ids, this.options.maxCameras)) {
      const key = groupIds.join(',');
      const kept = old.get(key);
      old.delete(key);
      next.push(kept ?? { key, ids: groupIds, current: null, cache: [], out: null, retry: null, asked: false, notBefore: 0, wait: null, failures: 0, refused: false, stale: false });
    }
    for (const gone of old.values()) this.drop(gone);
    this.groups = next;
    const wanted = new Set(ids);
    for (const id of [...this.rows.keys()]) if (!wanted.has(id)) this.rows.delete(id);
    for (const id of ids) if (!this.rows.has(id)) this.rows.set(id, { footage: null, ended: [], history: null, historyOf: null, historyDays: 0, daysUntilUs: 0 });
    this.publishFailed();
    this.pump();
  }

  /** The view shown: its interval, span, width in CSS pixels, and the server's now. */
  setView(range: OverviewRange, spanUs: number, widthPx: number, nowUs: number): void {
    if (this.disposed || this.stoppedValue || !(widthPx > 0)) return;
    const first = this.view === null;
    this.view = { range, spanUs, widthPx, nowUs };
    // Runs that ended before the sheet can reach are let go of; recent ones no reply has yet stay.
    const horizon = horizonUs(nowUs);
    for (const row of this.rows.values()) {
      if (row.ended.length && row.ended[0].entry.run.end_us < horizon) row.ended = row.ended.filter((each) => each.entry.run.end_us >= horizon);
    }
    if (this.held) return;
    // A window held serves the view at once; a request the view no longer needs is let go of.
    let switched = false;
    for (const group of this.groups) {
      if (this.select(group)) switched = true;
      this.release(group);
    }
    if (switched) this.notify();
    if (this.groups.every((group) => this.served(group))) {
      this.cancelSettle?.();
      this.cancelSettle = null;
      return;
    }
    // A group's very first request goes at once; any other, a replacement for one let go of included, waits for the
    // view to settle, so a drag or a zoom asks once where it stops.
    if (first || this.groups.some((group) => !group.asked && !group.refused)) this.pump(true);
    if (this.groups.every((group) => this.served(group))) return;
    this.cancelSettle?.();
    this.cancelSettle = this.options.clock.after(OVERVIEW_SETTLE_MS, () => {
      this.cancelSettle = null;
      this.pump();
    });
  }

  /** The footage mirror's entries by camera (null while not known). */
  setFootage(entries: ReadonlyMap<string, FootageInput | null> | null): void {
    if (this.disposed) return;
    let changed = false;
    for (const [id, row] of this.rows) {
      const next = entries?.get(id) ?? null;
      if (sameFootage(row.footage, next)) continue;
      const previous = row.footage;
      row.footage = next;
      for (const entry of endedRunsFromFootageTransition(previous, next)) row.ended.push({ entry, seq: ++this.seq });
      if (rewritten(previous, next)) {
        const group = this.groups.find((each) => each.ids.includes(id));
        if (group) group.stale = true;
      }
      if (row.history) {
        row.history = null;
        changed = true;
      }
    }
    if (this.groups.some((group) => group.stale)) this.pump();
    if (changed) this.notify();
  }

  /**
   * Asks nothing, and lets go of every request out and every retry, until reload(): after a mirror reset, while the
   * grants are read again, so no request names a camera this person may no longer play back.
   */
  suspend(): void {
    if (this.disposed) return;
    this.held = true;
    this.cancelSettle?.();
    this.cancelSettle = null;
    for (const group of this.groups) this.drop(group);
  }

  /** Ask every group again (a new snapshot of the mirror, or Retry); ends a suspend(). */
  reload(): void {
    if (this.disposed || this.stoppedValue) return;
    this.held = false;
    for (const group of this.groups) {
      group.refused = false;
      group.stale = true;
      group.failures = 0;
      group.retry?.cancel();
      group.retry = null;
    }
    this.publishFailed();
    this.pump();
  }

  /**
   * How a camera's row stands: `loaded` once a window is shown; before that `loading`, `retrying` after a failure
   * (it is asked again after a wait), or `unavailable` when the server refused its group.
   */
  stateOf(id: string): 'loaded' | 'loading' | 'retrying' | 'unavailable' {
    const group = this.groupOf(id);
    if (!group) return 'loading';
    if (group.refused) return 'unavailable';
    if (group.current) return 'loaded';
    return group.failures > 0 ? 'retrying' : 'loading';
  }

  /** Where the loaded coverage of a camera's row starts, or null while nothing is loaded. */
  loadedFrom(id: string): number | null {
    return this.groupOf(id)?.current?.window.startUs ?? null;
  }

  /** Where it ends: Infinity once it reached now (the mirror grows it from there). */
  loadedUntil(id: string): number | null {
    const loaded = this.groupOf(id)?.current?.window;
    return loaded ? (loaded.reachesNow ? Infinity : loaded.endUs) : null;
  }

  /** The coverage of a camera's row for any now from `nowUs` on, or null while nothing is loaded. */
  historyFor(id: string, nowUs = this.view?.nowUs ?? 0): CoverageHistory | null {
    const row = this.rows.get(id);
    const entry = this.groupOf(id)?.current;
    if (!row || !entry) return null;
    const loaded = entry.window;
    if (row.history && row.historyOf === entry && nowUs < row.daysUntilUs) return row.history;
    // The loaded days run from the window's start to a day past now, so the newest footage keeps growing past
    // midnight; the parts the window did not ask for are drawn as not loaded (loadedFrom, loadedUntil).
    const untilUs = Math.max(nowUs, loaded.endUs) + DAY_US;
    const days = daysInInterval(Math.min(Math.max(loaded.startUs, horizonUs(nowUs)), untilUs), untilUs, this.options.timeZone);
    row.history = prepareCoverageHistory({
      items: entry.items.get(id) ?? [],
      footage: row.footage,
      // Runs the reply does not have: those that ended after the request went out, or outside its interval.
      endedRuns: row.ended.filter((each) => !replyHas(entry, each) && each.entry.run.end_us >= horizonUs(nowUs)).map((each) => each.entry),
      nowUs,
      loadedDays: new Set(days.map((day) => day.key)),
      timeZone: this.options.timeZone,
    });
    row.historyOf = entry;
    row.historyDays = days.length;
    row.daysUntilUs = days.length ? days[days.length - 1].endUs : untilUs;
    return row.history;
  }

  /** For tests: what a row holds, the ended runs kept and the days its history covers. */
  retainedFor(id: string): { endedRuns: number; days: number } | null {
    const row = this.rows.get(id);
    return row ? { endedRuns: row.ended.length, days: row.historyDays } : null;
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.cancelSettle?.();
    for (const group of this.groups) this.drop(group);
    this.listeners.clear();
  }

  private groupOf(id: string): Group | undefined {
    return this.groups.find((group) => group.ids.includes(id));
  }

  private wanted(): CoverageWindow | null {
    const view = this.view;
    if (!view) return null;
    return coverageWindowFor(view.range, view.spanUs, view.widthPx, view.nowUs, this.options.maxBuckets);
  }

  /** Whether a window serves the view at the resolution it wants. */
  private serves(window: Loaded): boolean {
    const wanted = this.wanted();
    return !!wanted && !!this.view && windowServes(window, this.view.range, wanted.resolutionUs);
  }

  private served(group: Group): boolean {
    if (!this.wanted() || !this.view || group.refused) return true;
    if (group.stale) return false;
    if (group.out && this.serves({ ...group.out.window, reachesNow: group.out.reachesNow })) return true;
    return group.cache.some((entry) => this.serves(entry.window));
  }

  /** Shows a held window that serves the view when the one shown does not. Whether it changed what is shown. */
  private select(group: Group): boolean {
    if (group.current && this.serves(group.current.window)) return false;
    const found = group.cache.find((entry) => this.serves(entry.window));
    if (!found) return false;
    group.current = found;
    group.cache = [found, ...group.cache.filter((entry) => entry !== found)];
    return true;
  }

  /** Lets go of a request the view no longer needs: one that does not serve it, or one a held window already serves (unless it refreshes stale coverage). */
  private release(group: Group): void {
    if (group.retry && !this.serves(group.retry.window)) {
      group.retry.cancel();
      group.retry = null;
    }
    const out = group.out;
    if (!out) return;
    const needed = this.serves({ ...out.window, reachesNow: out.reachesNow }) &&
      (out.refresh || !group.cache.some((entry) => this.serves(entry.window)));
    if (needed) return;
    out.controller.abort();
    group.out = null;
    if (out.refresh) group.stale = true;
  }

  /** Asks for every group the view is not served by (only those never asked, with `firstOnly`), unless it waits to retry. */
  private pump(firstOnly = false): void {
    if (this.disposed || this.stoppedValue || this.held) return;
    const wanted = this.wanted();
    if (!wanted || !this.view) return;
    const now = this.options.clock.now();
    for (const group of this.groups) {
      if ((firstOnly && group.asked) || this.served(group) || group.retry) continue;
      if (now < group.notBefore) {
        group.wait ??= this.options.clock.after(group.notBefore - now, () => {
          group.wait = null;
          this.pump();
        });
        continue;
      }
      this.ask(group, wanted, this.view.nowUs);
    }
  }

  private ask(group: Group, window: CoverageWindow, nowUs: number): void {
    group.out?.controller.abort();
    const refresh = group.stale;
    group.stale = false;
    group.asked = true;
    const controller = new AbortController();
    const out = { controller, window, reachesNow: window.endUs >= nowUs, seq: this.seq, refresh };
    group.out = out;
    this.started++;
    const query = { cameras: group.ids.join(','), streams: OVERVIEW_STREAMS.join(','), start_us: window.startUs, end_us: window.endUs, resolution_us: window.resolutionUs };
    void this.options.fetchSummary(query, controller.signal).then((result) => {
      if (this.disposed || controller.signal.aborted || group.out !== out) return;
      group.out = null;
      if (result.ok) {
        group.failures = 0;
        const byCamera = new Map<string, StreamCoverageInput[]>(group.ids.map((id) => [id, []]));
        for (const item of result.value.items) byCamera.get(item.camera_id)?.push({ stream: item.stream as StreamCoverageInput['stream'], earliest_us: item.earliest_us, runs: item.runs });
        const entry: Entry = { window: { ...window, reachesNow: out.reachesNow }, items: byCamera, seq: out.seq };
        // A refresh replaces every window held: the footage they describe was rewritten.
        group.cache = [entry, ...(out.refresh ? [] : group.cache)].slice(0, OVERVIEW_CACHED_WINDOWS);
        // Shown only while it serves the view: a reply for a window no longer wanted is kept, not shown, and the
        // view is asked for again if nothing held serves it.
        let shown = false;
        if (!this.view || this.serves(entry.window)) {
          group.current = entry;
          shown = true;
        } else {
          shown = this.select(group);
        }
        this.prune(group);
        this.publishFailed();
        if (shown) this.notify();
        this.pump();
        return;
      }
      const status = result.kind === 'network' ? 0 : result.status ?? 0;
      if (status === 401) {
        this.stoppedValue = true;
        for (const each of this.groups) this.drop(each);
        this.notify();
        return;
      }
      const retry = result.kind === 'network' || status === 0 || status === 429 || status >= 500;
      if (!retry) {
        group.refused = true;
        this.publishFailed();
        this.notify();
        return;
      }
      // As the incident loaders: never sooner than the server's Retry-After.
      const leastMs = result.kind === 'api' && result.retryAfter ? result.retryAfter * 1_000 : 0;
      if (leastMs > 0) group.notBefore = Math.max(group.notBefore, this.options.clock.now() + leastMs);
      const delay = Math.max(leastMs, Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** group.failures) * (0.75 + 0.5 * this.random()));
      group.failures++;
      // A failed refresh is still owed.
      if (out.refresh) group.stale = true;
      // Tied to the window that failed: dropped if the view moves where that window is not wanted.
      const cancel = this.options.clock.after(delay, () => {
        if (group.retry?.cancel !== cancel) return;
        group.retry = null;
        this.pump();
      });
      group.retry = { cancel, window: { ...window, reachesNow: out.reachesNow } };
      // The rows now read as retrying.
      this.notify();
    });
  }

  /**
   * A mirrored run is let go of once every held reply has it: asked for after it ended, for an interval and stream that
   * cover it. A reply for another interval (a week back) says nothing about it.
   */
  private prune(group: Group): void {
    const held = group.current ? [...group.cache, group.current] : group.cache;
    for (const id of group.ids) {
      const row = this.rows.get(id);
      if (row) row.ended = row.ended.filter((each) => !held.every((entry) => replyHas(entry, each)));
    }
  }

  private drop(group: Group): void {
    group.out?.controller.abort();
    group.out = null;
    group.retry?.cancel();
    group.retry = null;
    group.wait?.();
    group.wait = null;
  }

  private publishFailed(): void {
    const failed = new Set<string>();
    for (const group of this.groups) if (group.refused) for (const id of group.ids) failed.add(id);
    const old = this.failedValue;
    if (failed.size !== old.size || [...failed].some((id) => !old.has(id))) this.failedValue = failed;
  }

  private notify(): void {
    for (const listener of [...this.listeners]) listener();
  }
}
