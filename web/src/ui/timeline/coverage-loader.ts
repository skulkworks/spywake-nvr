// Loads one camera's timeline coverage day by day from GET /coverage, keeps it current from the footage mirror entry, and hands out a CoverageHistory. Plain TypeScript with no Svelte, DOM or global timers.
import type { CoverageSummary, CoverageSummaryQuery } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import {
  endedRunsFromFootageTransition,
  prepareCoverageHistory,
  type CoverageHistory,
  type CoverageSummaryRun,
  type EndedStreamRun,
  type FootageInput,
  type StreamCoverageInput,
  type StreamFootageInput,
} from './coverage';
import { daysInInterval, daysToLoadNext, type LocalDaySpan } from './days';
import { localDayKeyOf, type LocalDayKey } from './timezone';
import type { TimelineView } from './view';

/** Finest resolution GET /coverage allows (1 second in microseconds). */
const MIN_RESOLUTION_US = 1_000_000;
/** Maximum number of day requests out at the same time. */
const MAX_IN_FLIGHT = 2;
/** Maximum number of loaded local days retained in memory at once. */
const MAX_LOADED_DAYS = 90;
/** Maximum ended runs waiting on one loaded day before that day is queued for reload to collapse them. */
const MAX_ENDED_RUNS_PER_DAY = 64;
/** Retry backoff base and ceiling matching Backoff in web/src/lib/sw/retry.ts. */
const BACKOFF_BASE_MS = 250;
const BACKOFF_CAP_MS = 10_000;

export type Clock = {
  now(): number;
  /** Runs `run` after `ms`; the returned function cancels it. */
  after(ms: number, run: () => void): () => void;
};

export type CoverageSummaryFetcher = (
  query: CoverageSummaryQuery,
  signal: AbortSignal,
) => Promise<Result<CoverageSummary>>;

export type CoverageStopReason = 'unauthenticated' | 'not_found';

export type CoverageStatus =
  | { readonly kind: 'idle' }
  | { readonly kind: 'loading' }
  | { readonly kind: 'stopped'; readonly reason: CoverageStopReason };

export type CameraCoverageOptions = {
  readonly cameraId: string;
  readonly timeZone: string;
  readonly maxBuckets?: number | null;
  readonly fetchSummary: CoverageSummaryFetcher;
  readonly clock: Clock;
  readonly random?: () => number;
};

const STATUS_IDLE: CoverageStatus = { kind: 'idle' };
const STATUS_LOADING: CoverageStatus = { kind: 'loading' };

interface LoadedDay {
  readonly span: LocalDaySpan;
  readonly mainRuns: readonly CoverageSummaryRun[];
  readonly subRuns: readonly CoverageSummaryRun[];
  readonly mainEarliestUs: number | null;
  readonly subEarliestUs: number | null;
}

interface InFlightRequest {
  readonly key: LocalDayKey;
  readonly span: LocalDaySpan;
  readonly controller: AbortController;
  readonly isReload: boolean;
  readonly epoch: number;
  readonly startedAtSeq: number;
}

interface TrackedEndedRun {
  readonly entry: EndedStreamRun;
  readonly recordedAtSeq: number;
  readonly awaitingDays: Set<LocalDayKey>;
}

interface FetchCandidate {
  readonly span: LocalDaySpan;
  readonly isReload: boolean;
}

function resolutionUsFor(durationUs: number, maxBuckets: number | null | undefined): number {
  if (maxBuckets == null || !Number.isFinite(maxBuckets) || maxBuckets <= 0) {
    return MIN_RESOLUTION_US;
  }
  return Math.max(MIN_RESOLUTION_US, Math.ceil(durationUs / maxBuckets));
}

function sameStreamFootage(
  a: StreamFootageInput | null | undefined,
  b: StreamFootageInput | null | undefined,
): boolean {
  if (a == null && b == null) return true;
  if (a == null || b == null) return false;
  return (
    a.earliest_us === b.earliest_us &&
    (a.last_end_us ?? null) === (b.last_end_us ?? null) &&
    (a.recording_since_us ?? null) === (b.recording_since_us ?? null) &&
    a.rewrites === b.rewrites
  );
}

function sameFootage(a: FootageInput | null, b: FootageInput | null): boolean {
  if (a === b) return true;
  return sameStreamFootage(a?.main, b?.main) && sameStreamFootage(a?.sub, b?.sub);
}

/** True when any footage field read by prepareCoverageHistory changed between two entries. */
function footageAffectsHistory(a: FootageInput | null, b: FootageInput | null): boolean {
  for (const stream of ['main', 'sub'] as const) {
    const sa = a?.[stream] ?? null;
    const sb = b?.[stream] ?? null;
    if ((sa === null) !== (sb === null)) return true;
    if (sa !== null && sb !== null) {
      if (sa.earliest_us !== sb.earliest_us) return true;
      if ((sa.recording_since_us ?? null) !== (sb.recording_since_us ?? null)) return true;
    }
  }
  return false;
}

function shouldReloadForFootageTransition(
  previous: FootageInput | null,
  next: FootageInput | null,
  ended: readonly EndedStreamRun[],
): boolean {
  for (const stream of ['main', 'sub'] as const) {
    const prev = previous?.[stream] ?? null;
    const curr = next?.[stream] ?? null;
    if ((prev === null) !== (curr === null)) return true;
    if (prev !== null && curr !== null) {
      if (curr.rewrites > prev.rewrites) return true;
      const hasEnded = ended.some((e) => e.stream === stream);
      if (
        prev.recording_since_us != null &&
        curr.recording_since_us != null &&
        curr.recording_since_us !== prev.recording_since_us &&
        !hasEnded
      ) {
        return true;
      }
      const prevLastEnd = prev.last_end_us ?? null;
      const currLastEnd = curr.last_end_us ?? null;
      if (currLastEnd !== null && (prevLastEnd === null || currLastEnd > prevLastEnd) && !hasEnded) {
        return true;
      }
    }
  }
  return false;
}

function sameRuns(a: readonly CoverageSummaryRun[], b: readonly CoverageSummaryRun[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].start_us !== b[i].start_us || a[i].end_us !== b[i].end_us || a[i].recorded_us !== b[i].recorded_us) {
      return false;
    }
  }
  return true;
}

function sameLoadedDay(a: LoadedDay, b: LoadedDay): boolean {
  return (
    a.mainEarliestUs === b.mainEarliestUs &&
    a.subEarliestUs === b.subEarliestUs &&
    sameRuns(a.mainRuns, b.mainRuns) &&
    sameRuns(a.subRuns, b.subRuns)
  );
}

function sortedRuns(runs: readonly CoverageSummaryRun[]): CoverageSummaryRun[] {
  return runs.slice().sort((a, b) => a.start_us - b.start_us || a.end_us - b.end_us);
}

function joinStreamRuns(days: readonly LoadedDay[], stream: 'main' | 'sub'): CoverageSummaryRun[] {
  const joined: CoverageSummaryRun[] = [];
  for (const day of days) {
    const runs = stream === 'main' ? day.mainRuns : day.subRuns;
    for (const run of runs) {
      const prev = joined[joined.length - 1];
      if (prev && prev.end_us === run.start_us) {
        joined[joined.length - 1] = {
          start_us: prev.start_us,
          end_us: run.end_us,
          recorded_us: prev.recorded_us + run.recorded_us,
        };
      } else {
        joined.push(run);
      }
    }
  }
  return joined;
}

function minNonNull(values: readonly (number | null)[]): number | null {
  let result: number | null = null;
  for (const v of values) {
    if (v !== null) result = result === null ? v : Math.min(result, v);
  }
  return result;
}

function distanceToPlayhead(day: LocalDaySpan, playheadUs: number): number {
  if (playheadUs < day.startUs) return day.startUs - playheadUs;
  if (playheadUs >= day.endUs) return playheadUs - day.endUs;
  return 0;
}

function compareDayPriority(a: LocalDaySpan, b: LocalDaySpan, view: TimelineView | null, nowUs: number): number {
  if (view) {
    const visibleEnd = Math.min(view.endUs, nowUs);
    const aVis = Number(a.endUs > view.startUs && a.startUs < visibleEnd);
    const bVis = Number(b.endUs > view.startUs && b.startUs < visibleEnd);
    if (bVis !== aVis) return bVis - aVis;
    const distDiff = distanceToPlayhead(a, view.playheadUs) - distanceToPlayhead(b, view.playheadUs);
    if (distDiff !== 0) return distDiff;
  }
  return b.startUs - a.startUs;
}

/**
 * Manages per-day coverage loading for one camera and keeps a CoverageHistory current for the timeline track.
 *
 * Wiring notes for screens:
 * - Call `setFootage` before the first `setView` so the loader starts from the mirror's footage entry (including `earliest_us` and any active recording) instead of missing a stop between an early reply and a late first entry.
 * - A day in `failedDays` (such as HTTP 422 or another non-retryable 4xx) stays unloaded while `status` returns to `'idle'`, so the track keeps its loading hatch unless the screen reads `failedDays` to show something else.
 * - Subscribers are notified for `status` and `failedDays` changes as well as `history` updates, so compare `loader.history` by reference rather than assuming every notification carries a new history object.
 */
export class CameraCoverage {
  private readonly cameraId: string;
  private readonly timeZone: string;
  private readonly maxBuckets: number | null;
  private readonly fetchSummary: CoverageSummaryFetcher;
  private readonly clock: Clock;
  private readonly random: () => number;

  private readonly loadedDays = new Map<LocalDayKey, LoadedDay>();
  private readonly inFlight = new Map<LocalDayKey, InFlightRequest>();
  private readonly retryTimers = new Map<LocalDayKey, () => void>();
  private readonly reloadQueue = new Set<LocalDayKey>();
  private readonly endedRuns: TrackedEndedRun[] = [];
  private readonly listeners = new Set<() => void>();

  private lastView: TimelineView | null = null;
  private lastNowUs = 0;
  private footage: FootageInput | null = null;
  private hasFootage = false;
  private reloadEpoch = 0;
  private seq = 0;
  private backoffFailures = 0;
  private currentHistory: CoverageHistory;
  private currentStatus: CoverageStatus = STATUS_IDLE;
  private currentFailedDays: ReadonlySet<LocalDayKey> = new Set();
  private disposed = false;

  constructor(options: CameraCoverageOptions) {
    this.cameraId = options.cameraId;
    this.timeZone = options.timeZone;
    this.maxBuckets = options.maxBuckets ?? null;
    this.fetchSummary = options.fetchSummary;
    this.clock = options.clock;
    this.random = options.random ?? Math.random;
    this.currentHistory = prepareCoverageHistory({
      items: [],
      footage: null,
      endedRuns: [],
      nowUs: 0,
      loadedDays: new Set(),
      timeZone: this.timeZone,
    });
  }

  /** The current coverage history for the timeline track; a new object is created only when its contents change. */
  get history(): CoverageHistory {
    return this.currentHistory;
  }

  /** Whether the loader is idle, loading (in flight or waiting to retry), or permanently stopped by 401/404. */
  get status(): CoverageStatus {
    return this.currentStatus;
  }

  /** Local days refused by the server with a non-retryable 4xx (such as 422 or 400); retried only after reconnected() or a reload trigger. */
  get failedDays(): ReadonlySet<LocalDayKey> {
    return this.currentFailedDays;
  }

  /** Subscribes a listener called once after any change to history, status, or failedDays. Returns an unsubscribe function. */
  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Updates the visible timeline view and current server time, starting day loads as needed. */
  setView(view: TimelineView, nowUs: number): void {
    if (this.disposed || this.currentStatus.kind === 'stopped') return;
    this.lastView = view;
    this.lastNowUs = nowUs;
    if (this.inFlight.size >= MAX_IN_FLIGHT) return;
    if (this.pump()) this.notify();
  }

  /** Supplies the camera's latest footage mirror entry, or null when the mirror has none. */
  setFootage(footage: FootageInput | null): void {
    if (this.disposed || this.currentStatus.kind === 'stopped') return;
    const previous = this.footage;
    const hadFootage = this.hasFootage;
    if (hadFootage && sameFootage(previous, footage)) return;

    this.hasFootage = true;
    this.footage = footage;

    let historyChanged = footageAffectsHistory(previous, footage);
    let needsReload = false;

    if (hadFootage) {
      const ended = endedRunsFromFootageTransition(previous, footage);
      const touchedDays = new Set<LocalDayKey>();
      if (ended.length > 0) {
        const recordedAtSeq = ++this.seq;
        for (const entry of ended) {
          const awaitingDays = new Set<LocalDayKey>();
          for (const span of daysInInterval(entry.run.start_us, entry.run.end_us, this.timeZone)) {
            if (this.loadedDays.has(span.key) || this.inFlight.has(span.key)) {
              awaitingDays.add(span.key);
              touchedDays.add(span.key);
            }
          }
          if (awaitingDays.size > 0) {
            this.endedRuns.push({ entry, recordedAtSeq, awaitingDays });
            historyChanged = true;
          }
        }
      }
      needsReload = shouldReloadForFootageTransition(previous, footage, ended);
      if (!needsReload) {
        for (const dayKey of touchedDays) {
          this.queueDayIfEndedRunsOverLimit(dayKey);
        }
      }
    }

    if (historyChanged) this.rebuildHistory();

    let stateChanged = false;
    if (needsReload) {
      stateChanged = this.triggerReload(false);
    } else {
      stateChanged = this.pump();
    }

    if (historyChanged || stateChanged) this.notify();
  }

  /** Called after the mirror reconnects and takes a fresh snapshot; reloads loaded days and retries failed days. */
  reconnected(): void {
    if (this.disposed || this.currentStatus.kind === 'stopped') return;
    if (this.triggerReload(true)) this.notify();
  }

  /** Aborts in-flight requests, cancels timers, drops listeners, and makes all further calls no-ops. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.abortInFlight();
    this.cancelRetryTimers();
    this.reloadQueue.clear();
    this.listeners.clear();
    if (this.currentStatus.kind !== 'stopped') {
      this.currentStatus = STATUS_IDLE;
    }
  }

  private triggerReload(resetBackoff: boolean): boolean {
    this.reloadEpoch++;
    if (resetBackoff) this.backoffFailures = 0;

    let changed = false;
    if (this.currentFailedDays.size > 0) {
      this.currentFailedDays = new Set();
      changed = true;
    }
    this.cancelRetryTimers();

    for (const key of this.loadedDays.keys()) {
      this.reloadQueue.add(key);
    }
    for (const [key, req] of [...this.inFlight.entries()]) {
      if (!req.isReload) {
        req.controller.abort();
        this.inFlight.delete(key);
      }
    }
    if (this.pump()) changed = true;
    return changed;
  }

  private stop(reason: CoverageStopReason): void {
    this.currentStatus = { kind: 'stopped', reason };
    this.abortInFlight();
    this.cancelRetryTimers();
    this.reloadQueue.clear();
    this.notify();
  }

  private abortInFlight(): void {
    for (const req of this.inFlight.values()) {
      req.controller.abort();
    }
    this.inFlight.clear();
  }

  private cancelRetryTimers(): void {
    for (const cancel of this.retryTimers.values()) {
      cancel();
    }
    this.retryTimers.clear();
  }

  private nextRetryDelayMs(minMs = 0): number {
    const cap = Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** this.backoffFailures);
    this.backoffFailures++;
    const delay = cap * (0.5 + this.random() * 0.5);
    return Math.max(delay, minMs);
  }

  private scheduleRetry(req: InFlightRequest, minMs = 0): void {
    if (req.isReload && this.loadedDays.has(req.key)) {
      this.reloadQueue.add(req.key);
    }
    const existingCancel = this.retryTimers.get(req.key);
    if (existingCancel) existingCancel();

    const delayMs = this.nextRetryDelayMs(minMs);
    const cancel = this.clock.after(delayMs, () => {
      this.retryTimers.delete(req.key);
      if (this.disposed || this.currentStatus.kind === 'stopped') return;
      if (this.pump()) this.notify();
    });
    this.retryTimers.set(req.key, cancel);
  }

  private knownEarliestUs(): number | null {
    const mainEarliest = this.footage?.main
      ? this.footage.main.earliest_us
      : minNonNull(Array.from(this.loadedDays.values(), (d) => d.mainEarliestUs));
    const subEarliest = this.footage?.sub
      ? this.footage.sub.earliest_us
      : minNonNull(Array.from(this.loadedDays.values(), (d) => d.subEarliestUs));
    return minNonNull([mainEarliest, subEarliest]);
  }

  private pendingDays(): Set<LocalDayKey> {
    const pending = new Set<LocalDayKey>();
    for (const key of this.inFlight.keys()) pending.add(key);
    for (const key of this.retryTimers.keys()) pending.add(key);
    for (const key of this.currentFailedDays) pending.add(key);
    return pending;
  }

  private nextCandidate(): FetchCandidate | null {
    const unloaded = this.lastView
      ? daysToLoadNext(
          this.lastView,
          this.timeZone,
          this.lastNowUs,
          this.currentHistory.loadedDays,
          this.pendingDays(),
          this.knownEarliestUs(),
        )
      : [];

    const readyReloads: LocalDaySpan[] = [];
    for (const key of this.reloadQueue) {
      if (this.inFlight.has(key) || this.retryTimers.has(key) || this.currentFailedDays.has(key)) continue;
      const loaded = this.loadedDays.get(key);
      if (loaded) readyReloads.push(loaded.span);
    }

    if (readyReloads.length === 0) {
      return unloaded.length > 0 ? { span: unloaded[0], isReload: false } : null;
    }

    const combined: FetchCandidate[] = [
      ...unloaded.map((span) => ({ span, isReload: false })),
      ...readyReloads.map((span) => ({ span, isReload: true })),
    ];
    combined.sort((a, b) => compareDayPriority(a.span, b.span, this.lastView, this.lastNowUs));
    return combined[0] ?? null;
  }

  private pump(): boolean {
    if (this.disposed || this.currentStatus.kind === 'stopped') return false;
    while (this.inFlight.size < MAX_IN_FLIGHT) {
      const next = this.nextCandidate();
      if (!next) break;
      if (next.isReload) this.reloadQueue.delete(next.span.key);
      this.startRequest(next.span, next.isReload);
    }
    return this.syncStatus();
  }

  private startRequest(span: LocalDaySpan, isReload: boolean): void {
    const controller = new AbortController();
    const req: InFlightRequest = {
      key: span.key,
      span,
      controller,
      isReload,
      epoch: this.reloadEpoch,
      startedAtSeq: this.seq,
    };
    this.inFlight.set(span.key, req);

    const query: CoverageSummaryQuery = {
      cameras: this.cameraId,
      start_us: span.startUs,
      end_us: span.endUs,
      resolution_us: resolutionUsFor(span.durationUs, this.maxBuckets),
    };

    void this.fetchSummary(query, controller.signal).then(
      (result) => this.handleResult(req, result),
      () => this.handleRejection(req),
    );
  }

  private handleResult(req: InFlightRequest, result: Result<CoverageSummary>): void {
    if (this.disposed || this.currentStatus.kind === 'stopped') return;
    if (this.inFlight.get(req.key) !== req) return;
    this.inFlight.delete(req.key);

    // Ignore replies from requests superseded by a newer reload trigger while in flight.
    if (req.epoch < this.reloadEpoch) {
      if (this.pump()) this.notify();
      return;
    }

    if (result.ok) {
      this.backoffFailures = 0;
      let changed = false;
      if (!req.isReload || this.loadedDays.has(req.key)) {
        const day = this.parseDay(req.span, result.value);
        const existing = this.loadedDays.get(req.key);
        const droppedEnded = this.dropSatisfiedEndedRuns(req.key, req.startedAtSeq);
        if (!existing || !sameLoadedDay(existing, day) || droppedEnded) {
          this.loadedDays.set(req.key, day);
          this.evictIfOverLimit();
          this.rebuildHistory();
          changed = true;
        }
        this.queueDayIfEndedRunsOverLimit(req.key);
      }
      if (this.pump()) changed = true;
      if (changed) this.notify();
      return;
    }

    if (result.kind === 'api') {
      if (result.status === 401) {
        this.stop('unauthenticated');
        return;
      }
      if (result.status === 404) {
        this.stop('not_found');
        return;
      }
      const isRetryableStatus = result.status === 408 || result.status === 429 || result.status >= 500;
      if (!isRetryableStatus && result.status >= 400 && result.status < 500) {
        let changed = false;
        if (!this.currentFailedDays.has(req.key)) {
          const nextFailed = new Set(this.currentFailedDays);
          nextFailed.add(req.key);
          this.currentFailedDays = nextFailed;
          changed = true;
        }
        if (this.pump()) changed = true;
        if (changed) this.notify();
        return;
      }
      const minMs = result.retryAfter ? result.retryAfter * 1_000 : 0;
      this.scheduleRetry(req, minMs);
      if (this.pump()) this.notify();
      return;
    }

    // Network or protocol failure: retry with backoff while other days continue.
    this.scheduleRetry(req);
    if (this.pump()) this.notify();
  }

  private handleRejection(req: InFlightRequest): void {
    if (this.disposed || this.currentStatus.kind === 'stopped') return;
    if (this.inFlight.get(req.key) !== req) return;
    this.inFlight.delete(req.key);

    if (req.epoch < this.reloadEpoch) {
      if (this.pump()) this.notify();
      return;
    }

    this.scheduleRetry(req);
    if (this.pump()) this.notify();
  }

  private evictIfOverLimit(): void {
    if (this.loadedDays.size <= MAX_LOADED_DAYS) return;

    const protectedDays = new Set<LocalDayKey>();
    if (this.lastView) {
      protectedDays.add(localDayKeyOf(this.lastNowUs, this.timeZone));
      for (const span of daysInInterval(this.lastView.startUs, this.lastView.endUs, this.timeZone)) {
        protectedDays.add(span.key);
      }
    }

    const playheadUs = this.lastView?.playheadUs ?? this.lastNowUs;
    while (this.loadedDays.size > MAX_LOADED_DAYS) {
      let victimKey: LocalDayKey | null = null;
      let victimDistance = -1;
      let victimStartUs = Infinity;

      for (const [key, entry] of this.loadedDays) {
        if (protectedDays.has(key)) continue;
        const dist = distanceToPlayhead(entry.span, playheadUs);
        if (dist > victimDistance || (dist === victimDistance && entry.span.startUs < victimStartUs)) {
          victimKey = key;
          victimDistance = dist;
          victimStartUs = entry.span.startUs;
        }
      }

      if (victimKey === null) break;
      this.loadedDays.delete(victimKey);
      this.reloadQueue.delete(victimKey);
      const inFlightReload = this.inFlight.get(victimKey);
      if (inFlightReload?.isReload) {
        inFlightReload.controller.abort();
        this.inFlight.delete(victimKey);
      }
      const retryCancel = this.retryTimers.get(victimKey);
      if (retryCancel) {
        retryCancel();
        this.retryTimers.delete(victimKey);
      }
      for (let i = this.endedRuns.length - 1; i >= 0; i--) {
        if (this.endedRuns[i].awaitingDays.delete(victimKey) && this.endedRuns[i].awaitingDays.size === 0) {
          this.endedRuns.splice(i, 1);
        }
      }
    }
  }

  private queueDayIfEndedRunsOverLimit(dayKey: LocalDayKey): void {
    if (
      !this.loadedDays.has(dayKey) ||
      this.reloadQueue.has(dayKey) ||
      this.inFlight.has(dayKey) ||
      this.retryTimers.has(dayKey) ||
      this.currentFailedDays.has(dayKey)
    ) {
      return;
    }
    let waiting = 0;
    for (const tracked of this.endedRuns) {
      if (tracked.awaitingDays.has(dayKey)) waiting++;
    }
    if (waiting > MAX_ENDED_RUNS_PER_DAY) {
      this.reloadQueue.add(dayKey);
    }
  }

  private dropSatisfiedEndedRuns(dayKey: LocalDayKey, requestStartedAtSeq: number): boolean {
    let droppedAny = false;
    for (let i = this.endedRuns.length - 1; i >= 0; i--) {
      const tracked = this.endedRuns[i];
      if (requestStartedAtSeq < tracked.recordedAtSeq) continue;
      if (tracked.awaitingDays.delete(dayKey) && tracked.awaitingDays.size === 0) {
        this.endedRuns.splice(i, 1);
        droppedAny = true;
      }
    }
    return droppedAny;
  }

  private parseDay(span: LocalDaySpan, summary: CoverageSummary): LoadedDay {
    let mainRuns: CoverageSummaryRun[] = [];
    let subRuns: CoverageSummaryRun[] = [];
    let mainEarliestUs: number | null = null;
    let subEarliestUs: number | null = null;

    for (const item of summary.items) {
      if (item.camera_id !== this.cameraId) continue;
      if (item.stream === 'main') {
        mainRuns = sortedRuns(item.runs);
        mainEarliestUs = item.earliest_us ?? null;
      } else if (item.stream === 'sub') {
        subRuns = sortedRuns(item.runs);
        subEarliestUs = item.earliest_us ?? null;
      }
    }

    return {
      span,
      mainRuns,
      subRuns,
      mainEarliestUs,
      subEarliestUs,
    };
  }

  private rebuildHistory(): void {
    const daysInOrder = Array.from(this.loadedDays.values()).sort((a, b) => a.span.startUs - b.span.startUs);
    const items: StreamCoverageInput[] =
      daysInOrder.length === 0
        ? []
        : [
            {
              stream: 'main',
              earliest_us: minNonNull(daysInOrder.map((d) => d.mainEarliestUs)),
              runs: joinStreamRuns(daysInOrder, 'main'),
            },
            {
              stream: 'sub',
              earliest_us: minNonNull(daysInOrder.map((d) => d.subEarliestUs)),
              runs: joinStreamRuns(daysInOrder, 'sub'),
            },
          ];

    this.currentHistory = prepareCoverageHistory({
      items,
      footage: this.footage,
      endedRuns: this.endedRuns.map((t) => t.entry),
      nowUs: this.lastNowUs,
      loadedDays: new Set(this.loadedDays.keys()),
      timeZone: this.timeZone,
    });
  }

  private syncStatus(): boolean {
    if (this.currentStatus.kind === 'stopped') return false;
    const next =
      this.inFlight.size > 0 || this.retryTimers.size > 0 || this.reloadQueue.size > 0
        ? STATUS_LOADING
        : STATUS_IDLE;
    if (next === this.currentStatus) return false;
    this.currentStatus = next;
    return true;
  }

  private notify(): void {
    for (const listener of [...this.listeners]) {
      if (!this.disposed && this.listeners.has(listener)) {
        listener();
      }
    }
  }
}
