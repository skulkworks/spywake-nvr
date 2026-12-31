// The events browser's list ("The list"): every chosen camera's events over the chosen days, newest first, in pages of 100 rows (25 on a slow link) through IncidentHistory; sections by part of day for one day and by day for several; new events at the top, or counted for the "1 new event ↑" pill while scrolled down so the list never moves under the reader; ↑ ↓ through the rows (a grouped row is one step), loading the next page when the last row is passed. The rows are the camera list's own (`buildRowsCached`), so both lists show the same headline, class tags and times. Plain TypeScript, no Svelte or DOM.
import type { IncidentItem, TrackClass, Zone } from '../../lib/sw/api';
import { onTimeFormat } from '../time-format';
import { formatDayLabel, zonedParts, type LocalDayKey } from '../timeline/timezone';
import type { Arrivals } from './arrivals';
import { classParents, incidentDay, matchesFilter, narrowedByRemoval, newestFirst, normalizeFilter, type ClassParents, type IncidentFilter } from './filter';
import type { IncidentHistory } from './history';
import {
  buildGroupRowsCached,
  classNamesMap,
  groupForRows,
  groupRowsWithLabels,
  isNewestFirst,
  newEventCountOf,
  rowIndexOf,
  sameRows,
  sameSections,
  type CachedRow,
  type EventRow,
  type EventSection,
  type StepSelectionResult,
} from './list-model';
import type { LiveIncidents } from './live';
import { BROWSER_PAGE_ROWS } from './browser';

type PartOfDay = 'night' | 'morning' | 'afternoon' | 'evening';

/** The design's parts of a day: night before 6, morning to noon, afternoon to 18:00, evening to midnight (server time). */
export function partOfDay(startUs: number, timeZone: string): PartOfDay {
  const { hour } = zonedParts(startUs, timeZone);
  if (hour < 6) return 'night';
  if (hour < 12) return 'morning';
  if (hour < 18) return 'afternoon';
  return 'evening';
}

const PART_OF_DAY_LABEL: Readonly<Record<PartOfDay, string>> = {
  night: 'Night',
  morning: 'Morning',
  afternoon: 'Afternoon',
  evening: 'Evening',
};

type BrowserListQuery = {
  readonly filter: IncidentFilter;
  /** The chosen local days, newest first. */
  readonly days: readonly LocalDayKey[];
};

type EventsBrowserListOptions = {
  readonly live: LiveIncidents;
  readonly history: IncidentHistory;
  /** Arrivals for the pill; the list sets its filter and mark. */
  readonly arrivals: Arrivals;
  readonly classes?: readonly TrackClass[];
  readonly zones?: ReadonlyMap<string, Pick<Zone, 'name'>>;
  readonly nowUs: () => number;
  /** Rows per page: 100, or 25 on a slow link. */
  readonly pageRows?: number;
};

/** How many incidents the list loads at most while it looks for a linked incident's row. */
const LINKED_SEARCH_MAX = 2_000;

const NO_ROWS: readonly EventRow[] = [];
const NO_SECTIONS: readonly EventSection[] = [];

/**
 * The browser's list for one query at a time. Pages are counted from the query: a new query starts at one page. Rows come from the history's days in order up to the first day not yet complete, so the list never has a hole; open incidents the mirror holds are added to days already complete. Rows are grouped (`groups.ts`): a row is one camera's incidents less than a minute apart. Arrivals that open while the list is scrolled down are held back from the rows and counted instead, as rows; one that joins a row already shown updates that row in place. Does not own `live`, `history` or `arrivals`.
 */
export class EventsBrowserList {
  private readonly live: LiveIncidents;
  private readonly history: IncidentHistory;
  private readonly arrivals: Arrivals;
  private readonly nowUs: () => number;
  private readonly listeners = new Set<() => void>();
  private readonly unsubs: Array<() => void>;
  private query: BrowserListQuery | null = null;
  private pageRows: number;
  private pages = 1;
  private classes: readonly TrackClass[] | undefined;
  private zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined;
  private classNames: ReadonlyMap<number, string> = new Map();
  private parents: ClassParents = new Map();
  private rowCache = new Map<IncidentItem, CachedRow>();
  private scrolledDownValue = false;
  private pendingStep: { readonly anchorId: string; readonly onPick: (row: EventRow) => void } | null = null;
  /** A linked incident (the address's) whose row is not loaded yet: the list pages on until it is (`findIncident`). */
  private sought: IncidentItem | null = null;
  private disposed = false;
  /** What the list itself is changing in the history and the arrivals: the rows are built once, after all of it. */
  private changing = false;

  private rowsValue: readonly EventRow[] = NO_ROWS;
  private sectionsValue: readonly EventSection[] = NO_SECTIONS;
  private loadingValue = false;
  private loadingMoreValue = false;
  /** A day's next page was refused, so the days after it are held back: no step waits for them. */
  private cutByRefusal = false;
  private canLoadMoreValue = false;
  private completeValue = false;
  private errorValue = false;
  private failingValue = false;
  private heldUntilValue: number | null = null;
  private newCountValue = 0;
  private hasActiveValue = false;

  constructor(options: EventsBrowserListOptions) {
    this.live = options.live;
    this.history = options.history;
    this.arrivals = options.arrivals;
    this.nowUs = options.nowUs;
    this.pageRows = options.pageRows ?? BROWSER_PAGE_ROWS;
    this.setTables(options.classes, options.zones);
    this.unsubs = [
      this.history.subscribe(() => this.follow()),
      this.arrivals.subscribe(() => this.follow()),
      onTimeFormat(() => this.rebuild()),
      this.live.watch(() => this.rebuild()),
    ];
  }

  get rows(): readonly EventRow[] { return this.rowsValue; }
  get sections(): readonly EventSection[] { return this.sectionsValue; }
  /** Nothing to show yet and the first rows are on their way (skeleton rows). */
  get loading(): boolean { return this.loadingValue; }
  /** Rows shown and the next page on its way. */
  get loadingMore(): boolean { return this.loadingMoreValue; }
  /** More rows exist on the server and none are on their way. */
  get canLoadMore(): boolean { return this.canLoadMoreValue; }
  /** Every row of every chosen day is here. */
  get complete(): boolean { return this.completeValue; }
  /** The server refused a day, the history stopped, or analysis is unavailable. */
  get error(): boolean { return this.errorValue; }
  /**
   * The server failed (a 5xx, a timeout or no answer) and the list is trying again by itself: from the failure until
   * an answer arrives, through the tries in between, so the words do not flicker.
   */
  get failing(): boolean { return this.failingValue; }
  /**
   * While failing after the server asked to wait (a 429's `Retry-After`): when that wait ends, on the history's clock.
   * Retry now asks nothing before then. Null otherwise.
   */
  get heldUntil(): number | null { return this.heldUntilValue; }

  /** Asks again at once: what failed or was refused (a Retry now or Try again button). */
  retry(): void {
    if (this.disposed) return;
    this.history.retryNow();
  }
  get newEventCount(): number { return this.newCountValue; }
  get scrolledDown(): boolean { return this.scrolledDownValue; }
  get hasActive(): boolean { return this.hasActiveValue; }
  /** Rows wanted so far: the page size times the pages asked for. */
  get wantedRows(): number { return this.pages * this.pageRows; }
  /** Pages asked for so far: what `setQuery` takes back to restore the list's extent. */
  get pageCount(): number { return this.pages; }

  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** A new filter or new days start again from the top with one page; the same query again changes nothing. `pages` restores a list's extent (back from the camera view). */
  setQuery(query: BrowserListQuery, pages = 1): void {
    if (this.disposed) return;
    const sameDaysAsked = this.query !== null && sameDays(this.query.days, query.days);
    const same = sameDaysAsked && JSON.stringify(normalizeFilter(this.query!.filter)) === JSON.stringify(normalizeFilter(query.filter));
    if (same && pages <= this.pages) return;
    // A camera that left the catalog: the same list without its rows, at once, with its extent and place kept.
    const narrowed = sameDaysAsked && narrowedByRemoval(this.query!.filter, query.filter);
    this.query = query;
    this.changing = true;
    if (narrowed) {
      // The row a step was waiting to go on from may be the one that left; the person asks again.
      this.pendingStep = null;
      this.arrivals.setFilter(query.filter);
      if (this.sought && !matchesFilter(this.sought, normalizeFilter(query.filter), this.parents)) this.sought = null;
      this.sync();
      return;
    }
    if (!same) {
      this.pendingStep = null;
      this.scrolledDownValue = false;
      this.arrivals.clear();
      this.arrivals.setFilter(query.filter);
    }
    this.pages = Math.max(1, pages);
    this.sync();
  }

  setPageRows(rows: number): void {
    if (this.disposed || rows === this.pageRows) return;
    this.pageRows = rows;
    this.sync();
  }

  setTables(classes: readonly TrackClass[] | undefined, zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined): void {
    if (classes === this.classes && zones === this.zones && this.classNames.size) return;
    this.classes = classes;
    this.zones = zones;
    this.classNames = classNamesMap(classes);
    this.parents = classes ? classParents(classes) : this.live.parents;
    this.rowCache = new Map();
    if (this.query) this.rebuild();
  }

  /** The next page. Returns true when more rows were asked for. */
  loadMore(): boolean {
    if (this.disposed || !this.canLoadMoreValue) return false;
    this.pages++;
    this.sync();
    return true;
  }

  /** Whether the list is scrolled away from its top: arrivals are held back and counted while it is. */
  setScrolledDown(scrolled: boolean): void {
    if (this.disposed || scrolled === this.scrolledDownValue) return;
    this.scrolledDownValue = scrolled;
    this.changing = true;
    if (scrolled) this.arrivals.mark();
    else this.arrivals.clear();
    this.changing = false;
    this.rebuild();
  }

  /** The pill: shows the arrivals held back (the screen scrolls to the top). */
  revealNewEvents(): void {
    this.setScrolledDown(false);
  }

  /**
   * ↑ (`newer`) and ↓ (`older`): the row next to the one that holds the selected incident (a grouped row is one step). Nothing selected: ↓ picks the newest row. Past the last row the next page is asked for and `onPick` is called with the row that follows once it is here.
   */
  stepSelection(direction: 'older' | 'newer', selectedId: string | null, onPick: (row: EventRow) => void): StepSelectionResult {
    if (this.disposed) return { kind: 'none' };
    this.pendingStep = null;
    const rows = this.rowsValue;
    const index = rowIndexOf(rows, selectedId);
    if (direction === 'newer') return index > 0 ? { kind: 'pick', row: rows[index - 1] } : { kind: 'none' };
    if (index + 1 < rows.length) return { kind: 'pick', row: rows[index + 1] };
    if (index < 0 && selectedId !== null && rows.length) return { kind: 'pick', row: rows[0] };
    if (selectedId === null) return { kind: 'none' };
    // A page already on its way (a scroll asked for it, or an earlier press): wait for it, ask for no other.
    if (this.loadingMoreValue) {
      this.pendingStep = { anchorId: selectedId, onPick };
      return { kind: 'load-more' };
    }
    if (!this.canLoadMoreValue) return { kind: 'none' };
    this.pendingStep = { anchorId: selectedId, onPick };
    this.loadMore();
    return { kind: 'load-more' };
  }

  /**
   * The incident the address names, found by its own lookup: when it is on the chosen days and matches the filters but
   * its row is not loaded yet (behind the first page), the list pages on until the row is here or the days' incidents
   * are all loaded, loading at most LINKED_SEARCH_MAX incidents; past that the clip still plays and no row holds it.
   * Null stops looking (another row was picked). While it is not on the chosen days or outside the filters nothing is
   * paged for it.
   */
  findIncident(item: IncidentItem | null): void {
    if (this.disposed) return;
    this.sought = item;
    this.rebuild();
  }

  /** Forgets a ↓ waiting for the next page (a new pick, the player closed, the screen left): its row is never picked. */
  cancelPendingStep(): void {
    this.pendingStep = null;
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.pendingStep = null;
    for (const unsub of this.unsubs) unsub();
    this.listeners.clear();
    this.rowCache.clear();
  }

  private sync(): void {
    const query = this.query;
    if (!query) return;
    this.changing = true;
    this.history.setQuery({ filter: query.filter, days: query.days, want: { rows: this.wantedRows }, pageSize: this.pageRows });
    this.changing = false;
    this.rebuild();
  }

  /** The history or the arrivals changed: not while the list changes them itself, nor on a live change, which the list hears of after them. */
  private follow(): void {
    if (!this.changing && !this.live.telling) this.rebuild();
  }

  private rebuild(): void {
    if (this.disposed || !this.query) return;
    const zone = this.live.timeZone;
    const filter = normalizeFilter(this.query.filter);
    const parents = this.classes ? this.parents : this.live.parents;
    // Only arrivals on the days chosen are held back and counted: one on another day is not in this list at all.
    const chosenDays = new Set(this.query.days);
    const arrived = this.scrolledDownValue ? this.arrivals.items.filter((item) => chosenDays.has(incidentDay(item, zone))) : [];
    const held = arrived.length ? new Set(arrived.map((item) => item.id)) : null;
    const status = this.history.status.kind;
    const stopped = status === 'stopped' || status === 'unavailable';

    // Held arrivals stay in the items so they can join a row already shown (updated in place); a row of held arrivals
    // alone is left out and counted for the pill (`groupForRows`).
    const byId = new Map<string, IncidentItem>();
    const complete = new Set<LocalDayKey>();
    const shown = new Set<LocalDayKey>();
    // Requests out or waiting to be tried again: a later page of a day already shown counts too.
    let pending = !stopped && (status === 'loading' || status === 'failed');
    let refused = false;
    let open = true;
    let cutByRefusal = false;
    for (const day of this.history.days) {
      if (day.state === 'refused') {
        refused = true;
        // Its next page was refused: the rows it has stay, the error goes under them, and the list stops there. A
        // refused reload of a day that was complete keeps its rows and the list goes on.
        if (open && day.pagesKept) {
          shown.add(day.key);
          for (const item of day.items) byId.set(item.id, item);
          if (day.wasComplete) complete.add(day.key);
          else { open = false; cutByRefusal = true; }
        }
        continue;
      }
      if (!open) continue;
      if (day.state === 'complete') complete.add(day.key);
      else if (!stopped) pending = pending || day.state === 'loading';
      // A day whose first page is not here shows nothing yet (rows from the mirror alone would be a partial day).
      if (day.state !== 'waiting' && day.state !== 'loading') {
        shown.add(day.key);
        for (const item of day.items) byId.set(item.id, item);
      }
      if (day.state !== 'complete') open = false;
    }
    // Incidents open before the history asked for their day are in the mirror: added to days already complete.
    if (this.live.isAvailable && complete.size) {
      for (const item of this.live.open.values()) {
        if (!matchesFilter(item, filter, parents)) continue;
        if (!complete.has(incidentDay(item, zone))) continue;
        const existing = byId.get(item.id);
        if (existing && existing.end_us != null) continue;
        byId.set(item.id, item);
      }
    }
    for (const item of arrived) if (!byId.has(item.id) && shown.has(incidentDay(item, zone))) byId.set(item.id, item);
    let items = [...byId.values()];
    if (!isNewestFirst(items)) items = items.sort(newestFirst);

    const grouped = groupForRows(items, zone, held);
    const nextCache = new Map<IncidentItem, CachedRow>();
    const rows = buildGroupRowsCached(grouped.groups, zone, this.classNames, parents, this.zones, undefined, this.rowCache, nextCache);
    this.rowCache = nextCache;
    const nowUs = this.nowUs();
    const oneDay = this.query.days.length === 1;
    const sections = groupRowsWithLabels(
      rows,
      oneDay ? (row) => PART_OF_DAY_LABEL[partOfDay(row.startUs, zone)] : (row) => formatDayLabel(row.startUs, nowUs, zone),
      this.sectionsValue,
      oneDay ? (row) => `${row.dayKey}|${partOfDay(row.startUs, zone)}` : (row) => row.dayKey,
    );

    this.cutByRefusal = cutByRefusal;
    const error = stopped || refused;
    // Failing from a failure until the history has nothing out or waiting (or stops): a try under way keeps it.
    const failing = status === 'failed' || (this.failingValue && status === 'loading');
    const heldUntil = this.history.status.kind === 'failed' ? this.history.status.heldUntil : null;
    const nextComplete = this.history.complete && !stopped;
    const next = {
      loading: rows.length === 0 && pending,
      loadingMore: rows.length > 0 && pending,
      canLoadMore: !pending && !stopped && !this.history.complete,
      complete: nextComplete,
      error,
      failing,
      heldUntil,
      // Rows, not incidents: the rows of held arrivals alone, capped once some on the chosen days were let go past
      // MAX_ARRIVALS.
      newCount: this.scrolledDownValue ? newEventCountOf(grouped.held, this.arrivals, chosenDays) : 0,
      hasActive: rows.some((row) => row.active),
    };
    const rowsChanged = !sameRows(this.rowsValue, rows);
    const sectionsChanged = rowsChanged || !sameSections(this.sectionsValue, sections);
    const metaChanged = next.loading !== this.loadingValue || next.loadingMore !== this.loadingMoreValue ||
      next.canLoadMore !== this.canLoadMoreValue || next.complete !== this.completeValue || next.error !== this.errorValue || next.failing !== this.failingValue ||
      next.heldUntil !== this.heldUntilValue ||
      next.newCount !== this.newCountValue || next.hasActive !== this.hasActiveValue;
    if (rowsChanged) this.rowsValue = rows.length ? rows : NO_ROWS;
    if (sectionsChanged) this.sectionsValue = sections;
    this.loadingValue = next.loading;
    this.loadingMoreValue = next.loadingMore;
    this.canLoadMoreValue = next.canLoadMore;
    this.completeValue = next.complete;
    this.errorValue = next.error;
    this.failingValue = next.failing;
    this.heldUntilValue = next.heldUntil;
    this.newCountValue = next.newCount;
    this.hasActiveValue = next.hasActive;
    if (rowsChanged || sectionsChanged || metaChanged) {
      for (const listener of [...this.listeners]) {
        if (this.disposed) return;
        if (this.listeners.has(listener)) listener();
      }
    }
    this.resolveStep(pending);
    this.resolveSought(pending, filter, parents);
  }

  private resolveSought(pending: boolean, filter: ReturnType<typeof normalizeFilter>, parents: ClassParents): void {
    const item = this.sought;
    if (!item || !this.query) return;
    if (rowIndexOf(this.rowsValue, item.id) >= 0) {
      this.sought = null;
      return;
    }
    // Not on the chosen days or outside the filters: nothing to page for (the days may be about to change to its own).
    if (!this.query.days.includes(incidentDay(item, this.live.timeZone)) || !matchesFilter(item, filter, parents)) return;
    if (this.completeValue) {
      this.sought = null;
      return;
    }
    if (pending || !this.canLoadMoreValue) return;
    if (this.wantedRows + this.pageRows > LINKED_SEARCH_MAX) {
      this.sought = null;
      return;
    }
    this.loadMore();
  }

  private resolveStep(pending: boolean): void {
    const step = this.pendingStep;
    if (!step) return;
    // Rows never have a hole, so the row after the anchor is the one to pick as soon as it is here.
    const rows = this.rowsValue;
    const index = rowIndexOf(rows, step.anchorId);
    if (index >= 0 && index + 1 < rows.length) {
      this.pendingStep = null;
      step.onPick(rows[index + 1]);
    } else if (pending) {
      return;
    } else if (index >= 0 && index === rows.length - 1 && this.canLoadMoreValue && !this.cutByRefusal) {
      // The page held no row after the anchor (its days were empty): ask for the next one.
      this.loadMore();
    } else {
      // The anchor is gone, a refused day holds the later ones back, or nothing is left: no row is to come.
      this.pendingStep = null;
    }
  }
}

function sameDays(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((day, i) => day === b[i]);
}
