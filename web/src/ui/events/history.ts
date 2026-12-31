// Past incidents by local day for the camera's events list and the events browser: one filter, a list of days newest first, each day paged with the server's cursor, cached per filter and day, and kept current from LiveIncidents instead of being asked for again. Plain TypeScript.
import type { IncidentItem, IncidentPage, IncidentsQuery } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { localDaySpan, type LocalDaySpan } from '../timeline/days';
import { addCalendarDays, localDateKey, type LocalDayKey } from '../timeline/timezone';
import {
  filterKey,
  filterParams,
  incidentDay,
  matchesFilter,
  narrowedByRemoval,
  newestFirst,
  normalizeFilter,
  sameFilter,
  sameList,
  type IncidentFilter,
  type NormalFilter,
} from './filter';
import { EventsLoader, type Clock } from './loader';
import type { LiveChange, LiveIncidents } from './live';

export type IncidentsPageFetcher = (query: IncidentsQuery, signal: AbortSignal) => Promise<Result<IncidentPage>>;

/** Rows asked for in one request unless the query says otherwise (the browser's page; 25 on a slow link). */
const DEFAULT_PAGE_SIZE = 100;
/**
 * At most this many (filter, day) entries are kept. 90 holds three full 30-day lists (the camera's list and the browser's two latest filter sets, say) and, at a busy camera's few hundred incidents a day of about 0.5 KB each, stays within a few MB. Entries of the current query are never dropped; beyond the bound the least recently used of the others go.
 */
export const MAX_CACHED_DAYS = 90;
/** While events of a camera come and go, a day of an area search is asked for again at most this often. */
export const AREA_AGAIN_MS = 10_000;

export type HistoryQuery = {
  readonly filter: IncidentFilter;
  /** The local days to list, newest first: for the camera's list today and the 29 days before it; for the browser the chosen days. */
  readonly days: readonly LocalDayKey[];
  /**
   * How far to load, from the newest day: whole days (`days`: the camera's list asks for 2, then 5, 8 … up to 30 as it scrolls) and at least `rows` rows (the browser's pages of 100, or 25 on a slow link). A day is asked for while it is among the first `days` or while the days before it hold fewer than `rows` rows; nothing past that.
   */
  readonly want: { readonly days?: number; readonly rows?: number };
  /** Rows per request, 1 to 500 (default 100). */
  readonly pageSize?: number;
};

/**
 * - `waiting`: not asked for yet (beyond what the query wants).
 * - `loading`: its first page is out or waiting to be tried again.
 * - `partial`: some pages are here and the server has more.
 * - `complete`: every incident that starts on the day is here.
 * - `refused`: the server refused the day's request (a 4xx other than 401 and 404); asked again only after a reload or
 *   a retry. Pages that came before a refused next page stay, with their cursor.
 */
type HistoryDayState = 'waiting' | 'loading' | 'partial' | 'complete' | 'refused';

export type HistoryDay = {
  readonly key: LocalDayKey;
  /** Local midnight at the start and end of the day, in server microseconds (23 or 25 hours apart on a clock change). */
  readonly startUs: number;
  readonly endUs: number;
  readonly state: HistoryDayState;
  /** The day's incidents, newest first: those that start on the day (the day `GET /activity/days` counts them on). */
  readonly items: readonly IncidentItem[];
  /**
   * A refused day whose first pages came before its next page was refused: those pages' rows are shown.
   * For a refused reload (after a mirror reset) they are the rows shown before it, kept with their cursor
   * until Try again succeeds.
   */
  readonly pagesKept?: boolean;
  /** With `pagesKept`: the day was complete before its reload was refused, so the list goes on past it. */
  readonly wasComplete?: boolean;
};

type IncidentHistoryOptions = {
  readonly live: LiveIncidents;
  /** `Control.incidents`. */
  readonly fetchIncidents: IncidentsPageFetcher;
  readonly clock: Clock;
  readonly random?: () => number;
};

type Pages = {
  items: Map<string, IncidentItem>;
  /** The next page's cursor; null when the day is complete; undefined before the first page. */
  cursor: string | null | undefined;
  pages: number;
  /** The last row of the last page while more pages remain: rows from the mirror older than it wait for their page. */
  frontier: IncidentItem | null;
};

type DayEntry = Pages & {
  readonly key: string;
  readonly day: LocalDayKey;
  readonly span: LocalDaySpan;
  readonly filter: NormalFilter;
  /** A reload under way after a reset: its pages build here while the old rows stay shown, then replace them. */
  reload: (Pages & { readonly target: number }) | null;
  list: readonly IncidentItem[] | null;
};

const NONE: readonly never[] = [];
const NO_DAYS: ReadonlySet<LocalDayKey> = new Set();

/** Strictly older than a page's last row by start. At an equal start the server's own row order decides, which the client does not see, so such a row is taken now and a later page returning it again only replaces it (rows are kept by ID). */
function olderThan(item: IncidentItem, frontier: IncidentItem): boolean {
  return item.start_us < frontier.start_us;
}

function sameQuery(a: HistoryQuery, b: HistoryQuery): boolean {
  return a === b || (
    sameList(a.days, b.days) &&
    (a.pageSize ?? DEFAULT_PAGE_SIZE) === (b.pageSize ?? DEFAULT_PAGE_SIZE) &&
    (a.want.days ?? 0) === (b.want.days ?? 0) &&
    (a.want.rows ?? 0) === (b.want.rows ?? 0) &&
    sameFilter(a.filter, b.filter)
  );
}

/** The better of two rows for one incident: a final row over an open one, otherwise the newer. */
function prefer(existing: IncidentItem | undefined, incoming: IncidentItem): IncidentItem {
  if (existing && existing.end_us != null && incoming.end_us == null) return existing;
  return incoming;
}

/**
 * Incidents by local day for one filter (one camera for the camera screen, any cameras, classes, kinds and zones for the browser). Days load newest first, each a page at a time with the cursor, at most two requests out; what the query wants decides how far. Every (filter, day) loaded is cached (see MAX_CACHED_DAYS), so going back to a camera or a filter shows its days at once without a request. Loaded days are not asked for again to stay current: incidents that open, change and end arrive from LiveIncidents and go into the day they start on, for every cached filter they match. After a mirror reset or a new snapshot (when what opened and ended meanwhile is unknown), the current query's loaded days are asked for again, their old rows shown until the new ones replace them, and other cached entries are dropped.
 *
 * `setQuery` with a different filter or days aborts the requests the new query does not need. A 404 (a camera that is gone) stops the history until the next `setQuery` with another filter.
 */
export class IncidentHistory extends EventsLoader {
  private readonly live: LiveIncidents;
  private readonly fetchIncidents: IncidentsPageFetcher;
  private readonly unwatch: () => void;
  private readonly cache = new Map<string, DayEntry>();
  private query: HistoryQuery | null = null;
  private normal: NormalFilter | null = null;
  private keyOfFilter = '';
  private zone: string;
  private daysValue: readonly HistoryDay[] = NONE;
  private rowsValue: readonly IncidentItem[] = NONE;
  private failedValue: ReadonlySet<LocalDayKey> = NO_DAYS;
  private completeValue = false;
  /** Days of an area search an event may have reached since they were asked for, and the wait before they are again. */
  private readonly outdated = new Set<string>();
  private cancelAgain: (() => void) | null = null;

  constructor(options: IncidentHistoryOptions) {
    super(options.clock, options.random, options.live.isAvailable);
    this.live = options.live;
    this.fetchIncidents = options.fetchIncidents;
    this.zone = options.live.timeZone;
    this.unwatch = options.live.watch((change) => this.update(() => this.follow(change)));
  }

  /** Every day of the query, in its order, with its state and rows. */
  get days(): readonly HistoryDay[] {
    return this.daysValue;
  }

  /** The rows a list shows without a hole: every row of each day in order up to and including the first day that is not complete (a day refused on its first page adds none). */
  get rows(): readonly IncidentItem[] {
    return this.rowsValue;
  }

  /** Days of the query the server refused. */
  get failedDays(): ReadonlySet<LocalDayKey> {
    return this.failedValue;
  }

  /** True when every day of the query is complete or refused: the list has reached its end. */
  get complete(): boolean {
    return this.completeValue;
  }

  setQuery(query: HistoryQuery): void {
    if (this.disposed) return;
    const previous = this.query;
    if (previous && sameQuery(previous, query)) return;
    this.update(() => {
      const oldKeys = previous ? previous.days.map((day) => this.cacheKey(day)) : NONE;
      const oldFilterKey = this.keyOfFilter;
      if (!previous || !sameFilter(previous.filter, query.filter)) {
        this.normal = normalizeFilter(query.filter);
        this.keyOfFilter = filterKey(this.normal);
        this.clearNotFound();
        if (previous && narrowedByRemoval(previous.filter, query.filter)) this.carryOver(query.days, oldFilterKey);
      }
      this.query = query;
      const wanted = new Set(query.days.map((day) => this.cacheKey(day)));
      for (const key of oldKeys) if (!wanted.has(key)) this.cancel(key);
      for (const key of wanted) this.touch(key);
      this.evict();
      this.markChanged();
    });
  }

  protected disposing(): void {
    this.unwatch();
    this.cancelAgain?.();
    this.cancelAgain = null;
  }

  protected availabilityChanged(available: boolean): void {
    if (available) this.rebuild();
    this.markChanged();
  }

  protected pump(): void {
    const query = this.query;
    if (!query) return;
    const wantDays = query.want.days ?? 0;
    const wantRows = query.want.rows ?? 0;
    let rowsBefore = 0;
    for (let i = 0; i < query.days.length; i++) {
      const inDays = i < wantDays;
      if (!inDays && rowsBefore >= wantRows) return;
      const day = query.days[i];
      const known = this.cache.get(this.cacheKey(day));
      // An entry made only to hold a request: none while every request slot is taken.
      if (!known && this.freeSlots <= 0) return;
      const entry = known ?? this.entry(day);
      const pages = entry.reload ?? entry;
      // Rows from the mirror in a day whose first page has not landed do not count: the page is always needed.
      const loadedRows = entry.cursor === undefined ? 0 : entry.items.size;
      // A reload goes back to the extent the day had; otherwise a day pages on while it is one of the wanted days or the rows so far fall short.
      const short = entry.reload !== null || pages.cursor === undefined || inDays || rowsBefore + loadedRows < wantRows;
      if (short && pages.cursor !== null && !this.busy(entry.key)) {
        if (this.freeSlots <= 0) return;
        this.ask(entry, pages, query.pageSize ?? DEFAULT_PAGE_SIZE);
      }
      rowsBefore += loadedRows;
    }
  }

  protected publish(): void {
    const query = this.query;
    if (!query) return;
    const days: HistoryDay[] = [];
    const rows: IncidentItem[] = [];
    let failed: Set<LocalDayKey> | null = null;
    let open = true;
    let complete = true;
    for (const day of query.days) {
      const key = this.cacheKey(day);
      const entry = this.cache.get(key);
      const span = entry?.span ?? localDaySpan(day, this.zone);
      let state: HistoryDayState;
      if (this.refused.has(key)) state = 'refused';
      else if (!entry || (entry.cursor === undefined && !this.busy(key))) state = 'waiting';
      else if (entry.cursor === undefined) state = 'loading';
      else state = entry.cursor === null ? 'complete' : 'partial';
      const items = entry ? this.listOf(entry) : NONE;
      const pagesKept = state === 'refused' && entry !== undefined && entry.cursor !== undefined;
      // A refused reload of a complete day: the list it showed before goes on past it.
      const wasComplete = pagesKept && entry.reload !== null && entry.cursor === null;
      days.push({ key: day, startUs: span.startUs, endUs: span.endUs, state, items,
        ...(pagesKept ? { pagesKept } : {}), ...(wasComplete ? { wasComplete } : {}) });
      if (state === 'refused') (failed ??= new Set()).add(day);
      if (state !== 'complete' && state !== 'refused') complete = false;
      if (open) {
        // A day refused after some of its pages came keeps them: its next page was refused, and the
        // list stops there, under those rows, until it is asked for again from the same cursor. A day refused on its
        // first page has none, and the list goes on past it.
        if (state !== 'refused' || pagesKept) for (const item of items) rows.push(item);
        if ((state !== 'complete' && state !== 'refused') || (pagesKept && !wasComplete)) open = false;
      }
    }
    this.daysValue = days;
    this.rowsValue = rows.length ? rows : NONE;
    this.completeValue = complete;
    if (failed || this.failedValue.size) this.failedValue = failed ?? NO_DAYS;
  }

  private cacheKey(day: LocalDayKey, keyOfFilter = this.keyOfFilter): string {
    return `${this.zone}|${keyOfFilter}|${day}`;
  }

  private entry(day: LocalDayKey): DayEntry {
    const key = this.cacheKey(day);
    let entry = this.cache.get(key);
    if (!entry) {
      entry = {
        key, day, span: localDaySpan(day, this.zone), filter: this.normal!,
        items: new Map(), cursor: undefined, pages: 0, frontier: null, reload: null, list: null,
      };
      this.cache.set(key, entry);
      this.evict();
    }
    return entry;
  }

  /**
   * A camera left the catalog: each day loaded for the filter before (`fromKey`) is copied to the new filter without
   * that camera's rows, keeping its cursor, so the list loses those rows at once and goes on from where it was. The
   * request is the same (`removed` is never sent), so the cursor still holds; a page under way for the old filter is
   * asked for again.
   */
  private carryOver(days: readonly LocalDayKey[], fromKey: string): void {
    const normal = this.normal!;
    for (const day of days) {
      const from = this.cache.get(this.cacheKey(day, fromKey));
      const key = this.cacheKey(day);
      if (!from || from.cursor === undefined || this.cache.has(key)) continue;
      const items = new Map<string, IncidentItem>();
      for (const [id, item] of from.items) if (matchesFilter(item, normal, this.live.parents)) items.set(id, item);
      this.cache.set(key, {
        key, day, span: from.span, filter: normal,
        items, cursor: from.cursor, pages: from.pages, frontier: from.frontier, reload: null, list: null,
      });
    }
    this.evict();
  }

  private touch(key: string): void {
    const entry = this.cache.get(key);
    if (!entry) return;
    this.cache.delete(key);
    this.cache.set(key, entry);
  }

  private evict(): void {
    if (this.cache.size <= MAX_CACHED_DAYS) return;
    const keep = new Set(this.query?.days.map((day) => this.cacheKey(day)));
    for (const key of this.cache.keys()) {
      if (this.cache.size <= MAX_CACHED_DAYS) return;
      if (keep.has(key)) continue;
      this.cancel(key);
      this.cache.delete(key);
    }
  }

  private ask(entry: DayEntry, pages: Pages, pageSize: number): void {
    const query: IncidentsQuery = {
      ...filterParams(entry.filter),
      start_us: entry.span.startUs,
      end_us: entry.span.endUs,
      order: 'desc',
      limit: pageSize,
    };
    if (pages.cursor) query.cursor = pages.cursor;
    this.request(entry.key, (signal) => this.fetchIncidents(query, signal), (page) => this.take(entry, pages, page));
  }

  private take(entry: DayEntry, pages: Pages, page: IncidentPage): void {
    if (this.cache.get(entry.key) !== entry || (entry.reload ?? entry) !== pages) return;
    for (const raw of page.items) {
      // Rows that start before the day belong to the day before (they overlap this one).
      if (raw.start_us < entry.span.startUs || raw.start_us >= entry.span.endUs) continue;
      // A camera that left the catalog: a page answered as it was removed may still hold its rows, whichever filter
      // asked for it.
      if (entry.filter.removed.length && entry.filter.removed.includes(raw.camera_id)) continue;
      if (this.live.goneCameras.has(raw.camera_id)) continue;
      // The server was asked for more than the filter lists.
      if (entry.filter.cameraToo && !matchesFilter(raw, entry.filter, this.live.parents)) continue;
      // A final row this client saw beats an open one. Of two open rows, nothing in the contract tells which is newer, so the page's row is kept and the next mirror update moves it on.
      let item = raw;
      if (item.end_us == null) {
        const ended = this.live.recentlyEnded(item.id);
        if (ended) item = item.area_us == null ? ended : { ...ended, area_us: item.area_us };
      }
      pages.items.set(item.id, prefer(pages.items.get(item.id), item));
    }
    const last = page.items[page.items.length - 1];
    const done = !page.next_cursor || (last !== undefined && last.start_us < entry.span.startUs);
    pages.cursor = done ? null : page.next_cursor!;
    // A page without rows is not the end while it has a cursor, and says nothing of how far it came.
    pages.frontier = done ? null : last ?? pages.frontier;
    pages.pages++;
    const reload = entry.reload;
    if (reload && (done || reload.pages >= reload.target)) {
      entry.items = reload.items;
      entry.cursor = reload.cursor;
      entry.pages = reload.pages;
      entry.frontier = reload.frontier;
      entry.reload = null;
    }
    if (pages === entry || !entry.reload) {
      entry.list = null;
      this.markChanged();
    }
  }

  private listOf(entry: DayEntry): readonly IncidentItem[] {
    return entry.list ??= entry.items.size ? [...entry.items.values()].sort(newestFirst) : NONE;
  }

  private follow(change: LiveChange): void {
    if (change.availability) this.setAvailability(this.live.isAvailable);
    if (!this.available) return;
    if (change.rebuilt) this.rebuild();
    if (change.gone.length) this.purge(new Set(change.gone));
    for (const item of change.opened) this.place(item);
    for (const item of change.updated) this.place(item);
    for (const item of change.ended) this.place(item);
    for (const id of change.dropped) {
      for (const entry of this.cache.values()) {
        for (const pages of entry.reload ? [entry, entry.reload] : [entry]) {
          if (pages.items.delete(id)) {
            entry.list = null;
            this.markChanged();
          }
        }
      }
    }
  }

  /**
   * Cameras that left the catalog: their rows go from every cached day of every filter, the reloads under way
   * included; the other rows, the cursors and the extent loaded stay, so a list keeps its place.
   */
  private purge(gone: ReadonlySet<string>): void {
    for (const entry of this.cache.values()) {
      for (const pages of entry.reload ? [entry, entry.reload] : [entry]) {
        for (const [id, item] of pages.items) {
          if (!gone.has(item.camera_id)) continue;
          pages.items.delete(id);
          if (pages === entry) {
            entry.list = null;
            this.markChanged();
          }
        }
      }
    }
  }

  /** Puts a row from the mirror into each cached day it belongs to, and takes it out of those whose filter it no longer passes. */
  private place(incoming: IncidentItem): void {
    if (this.live.goneCameras.has(incoming.camera_id)) return;
    const day = incidentDay(incoming, this.zone);
    for (const entry of this.cache.values()) {
      if (entry.day !== day) continue;
      let item = incoming;
      if (entry.filter.area) {
        // The mirror doesn't say whether an event reached the area: what the server said of it holds, and one it hasn't
        // said anything of may have by now.
        const known = entry.items.get(item.id)?.area_us;
        if (known != null) item = { ...item, area_us: known };
        else {
          if (matchesFilter({ ...item, area_us: item.start_us }, entry.filter, this.live.parents)) this.askAgain(entry.key);
          continue;
        }
      }
      const matches = matchesFilter(item, entry.filter, this.live.parents);
      for (const pages of entry.reload ? [entry, entry.reload] : [entry]) {
        const existing = pages.items.get(item.id);
        if (!matches) {
          if (existing && pages.items.delete(item.id) && pages === entry) {
            entry.list = null;
            this.markChanged();
          }
          continue;
        }
        if (!existing && pages.frontier && olderThan(item, pages.frontier)) continue;
        const next = prefer(existing, item);
        if (next === existing) continue;
        pages.items.set(item.id, next);
        if (pages === entry) {
          entry.list = null;
          this.markChanged();
        }
      }
    }
  }

  private askAgain(key: string): void {
    this.outdated.add(key);
    this.cancelAgain ??= this.clock.after(AREA_AGAIN_MS, () => {
      this.cancelAgain = null;
      this.update(() => {
        const shown = new Set(this.query?.days.map((day) => this.cacheKey(day)));
        for (const each of this.outdated) {
          const entry = this.cache.get(each);
          if (!entry) continue;
          // One no longer shown is asked for when it is again.
          if (!shown.has(each)) this.cache.delete(each);
          else if (entry.cursor !== undefined && !entry.reload) entry.reload = this.reloadOf(entry);
        }
        this.outdated.clear();
      });
    });
  }

  private reloadOf(entry: DayEntry): NonNullable<DayEntry['reload']> {
    return { items: new Map(), cursor: undefined, pages: 0, frontier: null, target: Math.max(1, entry.pages) };
  }

  /** Asks the current query's loaded days for again (their rows stay until replaced) and drops every other cached entry. */
  private rebuild(): void {
    const zone = this.live.timeZone;
    if (zone !== this.zone) {
      for (const key of this.cache.keys()) this.cancel(key);
      this.cache.clear();
      this.zone = zone;
    }
    const keep = new Set(this.query?.days.map((day) => this.cacheKey(day)));
    for (const [key, entry] of this.cache) {
      // A day the server asked to wait (Retry-After) is reloaded once that wait is over.
      this.cancel(key, keep.has(key));
      if (!keep.has(key)) {
        this.cache.delete(key);
        continue;
      }
      if (entry.cursor === undefined) continue;
      entry.reload = this.reloadOf(entry);
    }
    // A reset may follow a permission change that grants a camera a 404 stopped on.
    this.clearNotFound();
    this.clearRefused();
    this.resetBackoff();
    this.markChanged();
  }
}

/** `count` local days ending with `newest`, newest first: the camera list's 30 days, or a range of the strip. */
export function daysEndingWith(newest: LocalDayKey, count: number): LocalDayKey[] {
  const [year, month, day] = newest.split('-').map(Number);
  return Array.from({ length: count }, (_, i) => localDateKey(addCalendarDays({ year, month, day }, -i)));
}
