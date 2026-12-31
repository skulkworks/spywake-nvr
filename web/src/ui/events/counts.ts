// Incident counts for the events screens: per local day (the browser's day strip and camera checklist, GET /activity/days) and per bucket of time (the zoomed-out track's clusters and the all-cameras density, GET /activity). Cached, and refreshed when the mirror shows a change on a day they hold. Plain TypeScript.
import type {
  Activity,
  ActivityBucket,
  ActivityDay,
  ActivityDays,
  ActivityDaysQuery,
  ActivityQuery,
  IncidentItem,
} from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { daysInInterval, type LocalDaySpan } from '../timeline/days';
import { diffCalendarDays, type LocalDayKey } from '../timeline/timezone';
import { dateOf, filterKey, filterParams, incidentDay, normalizeFilter, sameFilter, sameList, type IncidentFilter, type NormalFilter } from './filter';
import { EventsLoader, type Clock } from './loader';
import type { LiveChange, LiveIncidents } from './live';

export type DayCountsFetcher = (query: ActivityDaysQuery, signal: AbortSignal) => Promise<Result<ActivityDays>>;
export type ActivityFetcher = (query: ActivityQuery, signal: AbortSignal) => Promise<Result<Activity>>;

/**
 * Counts on a day the mirror shows a change on (an incident opening, gaining a class or zone, ending) are asked for again at most this often. Asking again rather than counting the mirror's changes keeps the server's rules (classes, zones, kinds, the day an incident starts) in one place and cannot double-count an incident that opened while a reply was on its way; it asks nothing on a quiet day and at most four times a minute on a busy one.
 */
export const COUNTS_REFRESH_MS = 15_000;
/** The longest range GET /activity/days takes in one request (both ends included). */
const MAX_DAYS_PER_REQUEST = 62;
/** The finest bucket GET /activity allows. A local day is at most 25 hours, so 60 s also meets its 2,000-bucket rule. */
export const MIN_RESOLUTION_US = 60_000_000;
/** Filters whose day counts are kept: a few strips' worth, each at most a few dozen small rows. */
export const MAX_COUNT_FILTERS = 8;
/** Bucketed days kept, as the timeline's coverage keeps 90 days; the current query's are never dropped. */
export const MAX_ACTIVITY_DAYS = 90;

const NO_DAYS: ReadonlySet<LocalDayKey> = new Set();
const NO_COUNTS: ReadonlyMap<LocalDayKey, ActivityDay> = new Map();

/** Runs of consecutive days, each at most `max` long, newest run first. */
function runs(days: readonly LocalDayKey[], max: number): LocalDayKey[][] {
  const sorted = [...new Set(days)].sort();
  const out: LocalDayKey[][] = [];
  let run: LocalDayKey[] = [];
  for (const day of sorted) {
    const last = run[run.length - 1];
    if (last && (diffCalendarDays(dateOf(day), dateOf(last)) !== 1 || run.length >= max)) {
      out.push(run);
      run = [];
    }
    run.push(day);
  }
  if (run.length) out.push(run);
  return out.reverse();
}

/** Calls `run` at most once per `ms`, the first time as soon as the last run is `ms` old. */
class Throttle {
  private cancelPending: (() => void) | null = null;
  private last = -Infinity;

  constructor(private readonly clock: Clock, private readonly ms: number, private readonly run: () => void) {}

  poke(): void {
    if (this.cancelPending) return;
    const delay = Math.max(0, this.last + this.ms - this.clock.now());
    this.cancelPending = this.clock.after(delay, () => {
      this.cancelPending = null;
      this.last = this.clock.now();
      this.run();
    });
  }

  cancel(): void {
    this.cancelPending?.();
    this.cancelPending = null;
  }
}

/** Notes the cameras each day has a change on. */
type Dirty = Map<LocalDayKey, Set<string>>;
function note(dirty: Dirty, day: LocalDayKey, camera: string): void {
  let cameras = dirty.get(day);
  if (!cameras) dirty.set(day, cameras = new Set());
  cameras.add(camera);
}
/** Whether a change on `changed` concerns counts for `cameras` (none means every camera). */
function concerns(cameras: readonly string[], changed: ReadonlySet<string>): boolean {
  if (!cameras.length) return true;
  for (const camera of cameras) if (changed.has(camera)) return true;
  return false;
}

/**
 * A day's counts without the cameras given: their `by_camera` entries go and `count` drops by them (`by_class` and
 * `by_type` cannot be split by camera and stay as they were until the day is asked for again). The same object when none of them counted.
 */
export function withoutCameras(day: ActivityDay, gone: ReadonlySet<string>): ActivityDay {
  let removed = 0;
  let byCamera: Record<string, number> | null = null;
  for (const [camera, count] of Object.entries(day.by_camera)) {
    if (!gone.has(camera)) continue;
    byCamera ??= { ...day.by_camera };
    delete byCamera[camera];
    removed += count;
  }
  return byCamera ? { ...day, by_camera: byCamera, count: Math.max(0, day.count - removed) } : day;
}

/** The incidents a live change touches. */
function* touched(change: LiveChange): Iterable<IncidentItem> {
  yield* change.opened;
  yield* change.updated;
  yield* change.ended;
}

type DayCountsQuery = {
  readonly filter: IncidentFilter;
  /** The local days to count, in any order: the strip's 30 days, or the days chosen for the camera checklist. */
  readonly days: readonly LocalDayKey[];
};

/**
 * Counts per local day in the server's zone for one filter (`count`, `by_class`, `by_camera`), from GET /activity/days: the day strip reads them with the list's cameras and classes, and the camera checklist with its classes and no cameras (so `by_camera` has every camera). Missing days are asked for in runs of consecutive days (at most 62 per request, newest first, at most two out); counts already here for the filter are shown at once and not asked for again, except a day the mirror shows a change on, which is asked for again at most every 15 s (COUNTS_REFRESH_MS).
 */
export class DayCounts extends EventsLoader {
  private readonly live: LiveIncidents;
  private readonly fetchDays: DayCountsFetcher;
  private readonly unwatch: () => void;
  private readonly refresh: Throttle;
  private readonly cache = new Map<string, Map<LocalDayKey, ActivityDay>>();
  /** Days to ask for again, per filter, each with the generation of the mirror change that made it stale: a reply clears a day only if no newer change arrived while it was out. */
  private readonly stale = new Map<string, Map<LocalDayKey, number>>();
  private generation = 0;
  /** Counts each time cameras leave the catalog: a reply asked for before then is asked for again. */
  private purges = 0;
  private readonly dirty: Dirty = new Map();
  /** The cameras of each filter cached or asked for, to tell which filters a camera's change concerns. */
  private readonly filterCameras = new Map<string, readonly string[]>();
  private readonly runsOut = new Map<string, { readonly filter: string; readonly days: readonly LocalDayKey[] }>();
  private query: DayCountsQuery | null = null;
  private normal: NormalFilter | null = null;
  private keyOfFilter = '';
  private zone: string;
  private daysValue: ReadonlyMap<LocalDayKey, ActivityDay> = NO_COUNTS;
  private failedValue: ReadonlySet<LocalDayKey> = NO_DAYS;

  constructor(options: { live: LiveIncidents; fetchDays: DayCountsFetcher; clock: Clock; random?: () => number }) {
    super(options.clock, options.random, options.live.isAvailable);
    this.live = options.live;
    this.fetchDays = options.fetchDays;
    this.zone = options.live.timeZone;
    this.refresh = new Throttle(options.clock, COUNTS_REFRESH_MS, () => this.update(() => this.markStale()));
    this.unwatch = options.live.watch((change) => this.update(() => this.follow(change)));
  }

  /** Counts for the query's days that are here, by day. */
  get days(): ReadonlyMap<LocalDayKey, ActivityDay> {
    return this.daysValue;
  }

  /** Query days whose request the server refused. */
  get failedDays(): ReadonlySet<LocalDayKey> {
    return this.failedValue;
  }

  setQuery(query: DayCountsQuery): void {
    if (this.disposed) return;
    const previous = this.query;
    if (previous && sameFilter(previous.filter, query.filter) && sameList(previous.days, query.days)) return;
    this.update(() => {
      if (!previous || !sameFilter(previous.filter, query.filter)) {
        this.normal = normalizeFilter(query.filter);
        this.keyOfFilter = `${this.zone}|${filterKey(this.normal)}`;
        this.clearNotFound();
        const cached = this.cache.get(this.keyOfFilter);
        if (cached) {
          this.cache.delete(this.keyOfFilter);
          this.cache.set(this.keyOfFilter, cached);
        }
      }
      this.query = query;
      const wanted = new Set(query.days);
      for (const [key, flight] of this.runsOut) {
        if (flight.filter !== this.keyOfFilter || !flight.days.some((day) => wanted.has(day))) {
          this.cancel(key);
          this.runsOut.delete(key);
        }
      }
      this.markChanged();
    });
  }

  protected disposing(): void {
    this.unwatch();
    this.refresh.cancel();
  }

  protected availabilityChanged(available: boolean): void {
    this.runsOut.clear();
    this.refresh.cancel();
    if (available) this.rebuild();
    this.markChanged();
  }

  protected pump(): void {
    const query = this.query;
    if (!query) return;
    for (const [key] of this.runsOut) if (!this.busy(key)) this.runsOut.delete(key);
    const have = this.cache.get(this.keyOfFilter);
    const stale = this.stale.get(this.keyOfFilter);
    const out = new Set<LocalDayKey>();
    for (const flight of this.runsOut.values()) if (flight.filter === this.keyOfFilter) for (const day of flight.days) out.add(day);
    const missing = query.days.filter((day) => !out.has(day) && (!have?.has(day) || stale?.has(day)) && !this.refusedDay(day));
    for (const run of runs(missing, MAX_DAYS_PER_REQUEST)) {
      if (this.freeSlots <= 0) return;
      this.ask(run);
    }
  }

  protected publish(): void {
    const query = this.query;
    if (!query) return;
    const have = this.cache.get(this.keyOfFilter);
    const days = new Map<LocalDayKey, ActivityDay>();
    let failed: Set<LocalDayKey> | null = null;
    for (const day of query.days) {
      const value = have?.get(day);
      if (value) days.set(day, value);
      if (this.refusedDay(day)) (failed ??= new Set()).add(day);
    }
    this.daysValue = days;
    this.failedValue = failed ?? NO_DAYS;
  }

  private refusedDay(day: LocalDayKey): boolean {
    for (const key of this.refused) {
      const [filter, from, to] = key.split('#');
      if (filter === this.keyOfFilter && day >= from && day <= to) return true;
    }
    return false;
  }

  private ask(run: LocalDayKey[]): void {
    const from = run[0];
    const to = run[run.length - 1];
    const key = `${this.keyOfFilter}#${from}#${to}`;
    const filter = this.keyOfFilter;
    const query: ActivityDaysQuery = { ...filterParams(this.normal!), from, to, tz: this.zone };
    const sent = run.map((day) => this.stale.get(filter)?.get(day));
    const purgesAtSend = this.purges;
    this.filterCameras.set(filter, this.normal!.cameras);
    this.runsOut.set(key, { filter, days: run });
    this.request(key, (signal) => this.fetchDays(query, signal), (reply) => {
      this.runsOut.delete(key);
      const stale = this.stale.get(filter);
      run.forEach((day, i) => {
        if (stale?.get(day) === sent[i]) stale?.delete(day);
      });
      // A camera that left the catalog while this was out: its counts are taken out of the reply, and the days it
      // counted on are asked for again, as the server now answers without it.
      const gone = this.live.goneCameras;
      const days = gone.size ? reply.days.map((day) => withoutCameras(day, gone)) : reply.days;
      if (purgesAtSend !== this.purges) {
        const generation = ++this.generation;
        reply.days.forEach((day, i) => {
          if (days[i] === day) return;
          let marked = this.stale.get(filter);
          if (!marked) this.stale.set(filter, marked = new Map());
          marked.set(day.date, generation);
        });
      }
      let have = this.cache.get(filter);
      if (!have) {
        have = new Map();
        this.cache.set(filter, have);
        while (this.cache.size > MAX_COUNT_FILTERS) {
          const oldest = this.cache.keys().next().value!;
          this.cache.delete(oldest);
          this.stale.delete(oldest);
          this.filterCameras.delete(oldest);
        }
      }
      for (const day of days) if (day.date >= from && day.date <= to) have.set(day.date, day);
      if (filter === this.keyOfFilter) this.markChanged();
    });
  }

  /**
   * Cameras that left the catalog: a filter that names one is dropped whole, and in every other filter each day that
   * counted one of them is dropped, so the current query asks for it again and the server answers without them.
   */
  private purge(gone: ReadonlySet<string>): void {
    this.purges++;
    for (const [filter, have] of [...this.cache]) {
      if ((this.filterCameras.get(filter) ?? []).some((camera) => gone.has(camera))) {
        this.cache.delete(filter);
        this.stale.delete(filter);
        if (filter === this.keyOfFilter) this.markChanged();
        continue;
      }
      for (const [date, day] of [...have]) {
        if (withoutCameras(day, gone) === day) continue;
        have.delete(date);
        this.stale.get(filter)?.delete(date);
        if (filter === this.keyOfFilter) this.markChanged();
      }
    }
  }

  private follow(change: LiveChange): void {
    if (change.availability) {
      const was = this.available;
      this.setAvailability(this.live.isAvailable);
      // Availability returning asked for everything again: the change's incidents are in those replies.
      if (this.available && !was) return;
    }
    if (!this.available) return;
    if (change.rebuilt) {
      this.rebuild();
      return;
    }
    if (change.gone.length) this.purge(new Set(change.gone));
    const held = this.held();
    for (const item of touched(change)) {
      const day = incidentDay(item, this.zone);
      if (held.some((each) => each.days.has(day) && concerns(each.cameras, new Set([item.camera_id])))) note(this.dirty, day, item.camera_id);
    }
    if (this.dirty.size) this.refresh.poke();
  }

  /** Each filter's cameras with the days it holds or is asking for. */
  private held(): { filter: string; cameras: readonly string[]; days: Set<LocalDayKey> }[] {
    const held = new Map<string, { filter: string; cameras: readonly string[]; days: Set<LocalDayKey> }>();
    for (const [filter, cameras] of this.filterCameras) held.set(filter, { filter, cameras, days: new Set(this.cache.get(filter)?.keys()) });
    for (const run of this.runsOut.values()) for (const day of run.days) held.get(run.filter)?.days.add(day);
    return [...held.values()];
  }

  /**
   * The days the mirror showed changes on become stale in every filter whose cameras include a changed camera, where the day is cached or being asked for (a reply asked for before the change is then asked for again): the current query asks for them again, others when next used.
   */
  private markStale(): void {
    const generation = ++this.generation;
    for (const { filter, cameras, days } of this.held()) {
      let stale = this.stale.get(filter);
      for (const [day, changed] of this.dirty) {
        if (!days.has(day) || !concerns(cameras, changed)) continue;
        if (!stale) this.stale.set(filter, stale = new Map());
        stale.set(day, generation);
      }
    }
    this.dirty.clear();
  }

  private rebuild(): void {
    for (const key of this.runsOut.keys()) this.cancel(key);
    this.runsOut.clear();
    this.dirty.clear();
    this.refresh.cancel();
    const zone = this.live.timeZone;
    if (zone !== this.zone) {
      this.zone = zone;
      this.cache.clear();
      if (this.normal) this.keyOfFilter = `${zone}|${filterKey(this.normal)}`;
    }
    for (const filter of [...this.cache.keys()]) {
      if (filter !== this.keyOfFilter) this.cache.delete(filter);
    }
    for (const filter of [...this.filterCameras.keys()]) {
      if (!this.cache.has(filter)) this.filterCameras.delete(filter);
    }
    this.stale.clear();
    const have = this.cache.get(this.keyOfFilter);
    const generation = ++this.generation;
    if (have) this.stale.set(this.keyOfFilter, new Map([...have.keys()].map((day) => [day, generation])));
    this.clearNotFound();
    this.clearRefused();
    this.resetBackoff();
    this.markChanged();
  }
}

export type ActivityBucketsQuery = {
  /** The cameras, in the order the buckets come back. None makes no request: the status is loaded, with no days and no buckets. */
  readonly cameras: readonly string[];
  /** Classes, kinds and zones; cameras come from `cameras`. */
  readonly filter: Omit<IncidentFilter, 'cameras'>;
  /** The interval wanted, in server microseconds; every local day it touches is loaded. */
  readonly startUs: number;
  readonly endUs: number;
  /** Bucket length, raised to 60 s when finer and rounded up to a whole microsecond. Keep it steady while panning: each resolution is its own cache entry. */
  readonly resolutionUs: number;
};

/** The resolution sent: at least the minimum, and a whole number, as the server takes only integers. */
function resolutionOf(query: ActivityBucketsQuery): number {
  return Math.ceil(Math.max(MIN_RESOLUTION_US, query.resolutionUs));
}

/** One bucket of one camera, with its place in time. */
type TimedBucket = ActivityBucket & { readonly startUs: number; readonly endUs: number };

type BucketDay = {
  readonly span: LocalDaySpan;
  /** The cameras asked for. */
  readonly requested: readonly string[];
  readonly resolutionUs: number;
  readonly cameras: ReadonlyMap<string, readonly ActivityBucket[]>;
};

/**
 * Incident buckets for one camera or several over an interval, from GET /activity, loaded a local day at a time (newest first, at most two out) so the timeline's days and these line up and a day loaded once is kept (see MAX_ACTIVITY_DAYS). The buckets of a day start at its local midnight. A day the mirror shows a change on is asked for again at most every 15 s, its old buckets shown meanwhile.
 */
export class ActivityBuckets extends EventsLoader {
  private readonly live: LiveIncidents;
  private readonly fetchActivity: ActivityFetcher;
  private readonly unwatch: () => void;
  private readonly refresh: Throttle;
  private readonly cache = new Map<string, BucketDay>();
  /** Days to ask for again, each with the generation of the change that made it stale (as in DayCounts). */
  private readonly stale = new Map<string, number>();
  private generation = 0;
  private readonly dirty: Dirty = new Map();
  /** Request keys out or waiting, with their cameras, so a query change can abort those it no longer needs and a mirror change can mark them. */
  private readonly asked = new Map<string, readonly string[]>();
  private query: ActivityBucketsQuery | null = null;
  private prefix = '';
  private spans: readonly LocalDaySpan[] = [];
  private zone: string;
  private series = new Map<string, readonly TimedBucket[]>();
  private loadedValue: ReadonlySet<LocalDayKey> = NO_DAYS;
  private failedValue: ReadonlySet<LocalDayKey> = NO_DAYS;

  constructor(options: { live: LiveIncidents; fetchActivity: ActivityFetcher; clock: Clock; random?: () => number }) {
    super(options.clock, options.random, options.live.isAvailable);
    this.live = options.live;
    this.fetchActivity = options.fetchActivity;
    this.zone = options.live.timeZone;
    this.refresh = new Throttle(options.clock, COUNTS_REFRESH_MS, () => this.update(() => this.markStale()));
    this.unwatch = options.live.watch((change) => this.update(() => this.follow(change)));
  }

  /** The query's days whose buckets are here. */
  get loadedDays(): ReadonlySet<LocalDayKey> {
    return this.loadedValue;
  }

  /** The query's days the server refused. */
  get failedDays(): ReadonlySet<LocalDayKey> {
    return this.failedValue;
  }

  /** One camera's buckets over the loaded days of the query, oldest first (the same array until something changes). */
  bucketsFor(cameraId: string): readonly TimedBucket[] {
    let list = this.series.get(cameraId);
    if (list) return list;
    const out: TimedBucket[] = [];
    for (const span of this.spans) {
      const day = this.cache.get(this.prefix + span.key);
      const buckets = day?.cameras.get(cameraId);
      if (!day || !buckets) continue;
      buckets.forEach((bucket, i) => {
        const startUs = span.startUs + i * day.resolutionUs;
        out.push({ ...bucket, startUs, endUs: Math.min(startUs + day.resolutionUs, span.endUs) });
      });
    }
    list = out;
    this.series.set(cameraId, list);
    return list;
  }

  setQuery(query: ActivityBucketsQuery): void {
    if (this.disposed) return;
    const previous = this.query;
    if (previous && sameList(previous.cameras, query.cameras) && sameFilter(previous.filter, query.filter) &&
        previous.startUs === query.startUs && previous.endUs === query.endUs && previous.resolutionUs === query.resolutionUs) return;
    this.update(() => {
      if (!previous || !sameList(previous.cameras, query.cameras) || !sameFilter(previous.filter, query.filter)) {
        this.clearNotFound();
      }
      this.query = query;
      const prefix = this.prefixOf(query);
      const spans = daysInInterval(query.startUs, query.endUs, this.zone);
      // A pan inside the same days changes nothing anyone sees: no notice, and bucketsFor keeps its arrays.
      if (previous && prefix === this.prefix && sameList(spans.map((span) => span.key), this.spans.map((span) => span.key))) return;
      this.prefix = prefix;
      this.spans = spans;
      const wanted = new Set(query.cameras.length ? this.spans.map((span) => this.prefix + span.key) : []);
      this.cancelOutside(wanted);
      for (const key of wanted) {
        const day = this.cache.get(key);
        if (day) {
          this.cache.delete(key);
          this.cache.set(key, day);
        }
      }
      this.markChanged();
    });
  }

  protected disposing(): void {
    this.unwatch();
    this.refresh.cancel();
  }

  protected availabilityChanged(available: boolean): void {
    this.refresh.cancel();
    this.asked.clear();
    if (available) this.rebuild();
    this.markChanged();
  }

  private cancelOutside(wanted: ReadonlySet<string>): void {
    for (const key of this.asked.keys()) {
      if (wanted.has(key)) continue;
      this.cancel(key);
      this.asked.delete(key);
    }
  }

  protected pump(): void {
    const query = this.query;
    if (!query?.cameras.length) return;
    for (const key of this.asked.keys()) if (!this.busy(key)) this.asked.delete(key);
    for (let i = this.spans.length - 1; i >= 0; i--) {
      const span = this.spans[i];
      const key = this.prefix + span.key;
      if (this.busy(key) || (this.cache.has(key) && !this.stale.has(key))) continue;
      if (this.freeSlots <= 0) return;
      this.ask(key, span, query);
    }
  }

  protected publish(): void {
    this.series = new Map();
    let loaded: Set<LocalDayKey> | null = null;
    let failed: Set<LocalDayKey> | null = null;
    for (const span of this.spans) {
      const key = this.prefix + span.key;
      if (this.cache.has(key)) (loaded ??= new Set()).add(span.key);
      if (this.refused.has(key)) (failed ??= new Set()).add(span.key);
    }
    this.loadedValue = loaded ?? NO_DAYS;
    this.failedValue = failed ?? NO_DAYS;
  }

  private prefixOf(query: ActivityBucketsQuery): string {
    return `${this.zone}|${query.cameras.join(',')}|${filterKey(query.filter)}|${resolutionOf(query)}|`;
  }

  private ask(key: string, span: LocalDaySpan, query: ActivityBucketsQuery): void {
    const resolutionUs = resolutionOf(query);
    const params: ActivityQuery = {
      cameras: query.cameras.join(','),
      ...filterParams({ ...query.filter, cameras: [] }),
      start_us: span.startUs,
      end_us: span.endUs,
      resolution_us: resolutionUs,
    };
    const sent = this.stale.get(key);
    const requested = query.cameras;
    this.asked.set(key, requested);
    this.request(key, (signal) => this.fetchActivity(params, signal), (reply) => {
      this.asked.delete(key);
      if (this.stale.get(key) === sent) this.stale.delete(key);
      const cameras = new Map<string, readonly ActivityBucket[]>();
      // A camera that left the catalog while this was out is not written back.
      const gone = this.live.goneCameras;
      for (const camera of reply.cameras) if (!gone.has(camera.camera_id)) cameras.set(camera.camera_id, camera.buckets);
      this.cache.delete(key);
      this.cache.set(key, { span, requested, resolutionUs: reply.resolution_us, cameras });
      this.evict();
      if (key.startsWith(this.prefix)) this.markChanged();
    });
  }

  private evict(): void {
    if (this.cache.size <= MAX_ACTIVITY_DAYS) return;
    const keep = new Set(this.spans.map((span) => this.prefix + span.key));
    for (const key of this.cache.keys()) {
      if (this.cache.size <= MAX_ACTIVITY_DAYS) return;
      if (keep.has(key)) continue;
      this.cache.delete(key);
      this.stale.delete(key);
    }
  }

  private follow(change: LiveChange): void {
    if (change.availability) {
      const was = this.available;
      this.setAvailability(this.live.isAvailable);
      // Availability returning asked for everything again: the change's incidents are in those replies.
      if (this.available && !was) return;
    }
    if (!this.available) return;
    if (change.rebuilt) {
      this.rebuild();
      return;
    }
    if (change.gone.length) {
      // Cameras that left the catalog: their buckets go from every day kept.
      const gone = new Set(change.gone);
      for (const [key, day] of this.cache) {
        if (![...day.cameras.keys()].some((camera) => gone.has(camera))) continue;
        this.cache.set(key, { ...day, cameras: new Map([...day.cameras].filter(([camera]) => !gone.has(camera))) });
        if (key.startsWith(this.prefix)) this.markChanged();
      }
    }
    const held = this.held();
    for (const item of touched(change)) {
      const last = Math.max(item.end_us ?? item.start_us, item.activity_end_us, item.start_us) + 1;
      for (const span of daysInInterval(item.start_us, last, this.zone)) {
        if (held.some((each) => each.day === span.key && concerns(each.cameras, new Set([item.camera_id])))) note(this.dirty, span.key, item.camera_id);
      }
    }
    if (this.dirty.size) this.refresh.poke();
  }

  /** Each cached or asked-for entry with its day and cameras. */
  private held(): { key: string; day: LocalDayKey; cameras: readonly string[] }[] {
    const held = [...this.asked].map(([key, cameras]) => ({ key, cameras }));
    for (const [key, day] of this.cache) if (!this.asked.has(key)) held.push({ key, cameras: day.requested });
    return held.map(({ key, cameras }) => ({ key, cameras, day: key.slice(key.lastIndexOf('|') + 1) as LocalDayKey }));
  }

  /** Days with a change on one of their cameras become stale, cached or being asked for (a reply asked for before the change is then asked for again). */
  private markStale(): void {
    const generation = ++this.generation;
    for (const { key, day, cameras } of this.held()) {
      const changed = this.dirty.get(day);
      if (changed && concerns(cameras, changed)) this.stale.set(key, generation);
    }
    this.dirty.clear();
  }

  private rebuild(): void {
    for (const key of this.asked.keys()) this.cancel(key);
    this.asked.clear();
    this.dirty.clear();
    this.refresh.cancel();
    const zone = this.live.timeZone;
    if (zone !== this.zone) {
      this.zone = zone;
      this.cache.clear();
      if (this.query) {
        this.prefix = this.prefixOf(this.query);
        this.spans = daysInInterval(this.query.startUs, this.query.endUs, zone);
      }
    }
    const generation = ++this.generation;
    for (const key of [...this.cache.keys()]) {
      if (key.startsWith(this.prefix)) this.stale.set(key, generation);
      else this.cache.delete(key);
    }
    this.clearNotFound();
    this.clearRefused();
    this.resetBackoff();
    this.markChanged();
  }
}
