// What a search found (GET /incidents/search), as the Events list shows it: best match first, each event a row of its
// own (near ones aren't grouped, as their order says nothing about time), paged on in the same order. What was found
// before stays on screen until the next answer is here. The server keeps a search for five minutes; when it has let go
// of one that is paged on later, the same search is made again behind the rows. New events don't join; an event shown
// that ends does so in its row. Plain TypeScript, no Svelte or DOM.
import type { IncidentItem, IncidentSearchPage, IncidentSearchQuery, TrackClass, Zone } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import type { LocalDayKey } from '../timeline/timezone';
import { onTimeFormat } from '../time-format';
import { classParents, filterParams, incidentDay, type IncidentFilter } from './filter';
import { buildGroupRowsCached, classNamesMap, rowIndexOf, type EventRow, type EventSection, type StepSelectionResult } from './list-model';
import { latestIncident } from './live';
import type { Clock } from './loader';
import type { EventSearch } from './search';

export type SearchAsk = {
  readonly search: EventSearch;
  readonly filter: IncidentFilter;
  /** The chosen days, newest first, and what they span. The server takes one span, so events on days between chosen ones are left out here. */
  readonly days: readonly LocalDayKey[];
  readonly startUs: number;
  readonly endUs: number;
  /** Whether days between the chosen ones are left out, so the server's count isn't the list's. */
  readonly gaps: boolean;
};

/** Why nothing is shown: the server failed or didn't answer, or what the event to be like is missing. */
export type SearchProblem = 'failed' | 'not-yet' | 'gone';

type Options = {
  readonly fetch: (query: IncidentSearchQuery, signal: AbortSignal) => Promise<Result<IncidentSearchPage>>;
  readonly timeZone: () => string;
  readonly live?: Parameters<typeof latestIncident>[1] & { subscribe(listener: () => void): () => void };
  /** The server says it can't search now (its setting, or no model): `/info` is read again. */
  readonly onUnavailable: () => void;
  readonly clock: Clock;
  readonly pageRows?: number;
};

const NO_ROWS: readonly EventRow[] = [];
const PAGE_ROWS = 50;
/** A busy server is asked again by itself this often, this many times. */
const AGAIN_MS = [1_000, 2_000, 4_000];

const keyOf = (ask: SearchAsk) => JSON.stringify([ask.search, filterParams(ask.filter), ask.days]);

export class SearchList {
  private ask: SearchAsk | null = null;
  private items: readonly IncidentItem[] = [];
  private cursor: string | null = null;
  private controller: AbortController | null = null;
  private cancelAgain: (() => void) | null = null;
  private pendingStep: { readonly anchorId: string; readonly onPick: (row: EventRow) => void } | null = null;
  private classes: readonly TrackClass[] | undefined;
  private zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined;
  private readonly listeners = new Set<() => void>();
  private readonly unsubs: (() => void)[];
  private wanted = 0;
  /** The server let go of the search during this paging, and it was made again: not a second time. */
  private remade = false;

  rows: readonly EventRow[] = NO_ROWS;
  sections: readonly EventSection[] = [];
  /** An answer is on its way for the search asked for now (what is shown may be the last one's). */
  loading = false;
  loadingMore = false;
  problem: SearchProblem | null = null;
  /** The next page didn't come. */
  moreFailed = false;
  /** How many came close, for the search asked for now; null until it is known, or where it isn't the list's own count. */
  total: number | null = null;
  searchedFromUs: number | null = null;
  /** The key of the search the rows are of. */
  answered: string | null = null;

  constructor(private readonly options: Options) {
    this.unsubs = [onTimeFormat(() => this.build()), ...(options.live ? [options.live.subscribe(() => this.follow())] : [])];
  }

  get canLoadMore(): boolean { return this.cursor !== null && !this.loading && !this.loadingMore && !this.moreFailed; }
  /** Nothing to show yet, and more on its way: a page can hold nothing on the chosen days. */
  get waiting(): boolean { return (this.loading || this.loadingMore) && this.rows.length === 0; }
  get hasActive(): boolean { return this.rows.some((row) => row.active); }
  /** Whether what is shown is the answer to what is asked for now. */
  get current(): boolean { return this.ask !== null && this.answered === keyOf(this.ask); }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** Searches; the same search again changes nothing unless `again`. Null ends it. `rows`: how many to have at least (a place to go back to). */
  setAsk(ask: SearchAsk | null, options: { readonly again?: boolean; readonly rows?: number } = {}): void {
    if (ask && this.ask && keyOf(ask) === keyOf(this.ask) && !options.again) {
      const narrowed = ask.filter !== this.ask.filter;
      this.ask = ask;
      if (narrowed) this.build();
      this.wanted = Math.max(this.wanted, options.rows ?? 0);
      if (this.rows.length < this.wanted) this.loadMore();
      return;
    }
    this.stop();
    this.pendingStep = null;
    this.ask = ask;
    this.total = null;
    this.searchedFromUs = null;
    this.problem = null;
    this.moreFailed = false;
    this.cursor = null;
    this.wanted = options.rows ?? 0;
    this.remade = false;
    if (!ask) {
      this.items = [];
      this.answered = null;
      this.build();
      return;
    }
    this.loading = true;
    this.tell();
    void this.load(ask, null, 0);
  }

  /** Try again after a failure: the search, or its next page. */
  retry(): void {
    if (!this.ask) return;
    if (this.moreFailed) {
      this.moreFailed = false;
      this.loadMore();
    } else this.setAsk(this.ask, { again: true });
  }

  loadMore(): boolean {
    this.remade = false;
    return this.goOn();
  }

  private goOn(): boolean {
    if (!this.ask || !this.canLoadMore) return false;
    this.loadingMore = true;
    this.tell();
    void this.load(this.ask, this.cursor, 0);
    return true;
  }

  setTables(classes: readonly TrackClass[] | undefined, zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined): void {
    if (classes === this.classes && zones === this.zones) return;
    this.classes = classes;
    this.zones = zones;
    this.build();
  }

  /** As the list's (`EventsBrowserList.stepSelection`): with the selection not among the results, ↓ picks the best match. */
  stepSelection(direction: 'older' | 'newer', selectedId: string | null, onPick: (row: EventRow) => void): StepSelectionResult {
    this.pendingStep = null;
    const index = rowIndexOf(this.rows, selectedId);
    if (direction === 'newer') return index > 0 ? { kind: 'pick', row: this.rows[index - 1] } : { kind: 'none' };
    if (index + 1 < this.rows.length) return { kind: 'pick', row: this.rows[index + 1] };
    if (selectedId === null || (!this.loadingMore && !this.loadMore())) return { kind: 'none' };
    this.pendingStep = { anchorId: selectedId, onPick };
    return { kind: 'load-more' };
  }

  cancelPendingStep(): void { this.pendingStep = null; }

  dispose(): void {
    this.stop();
    for (const unsub of this.unsubs) unsub();
    this.listeners.clear();
  }

  private stop(): void {
    this.controller?.abort();
    this.controller = null;
    this.cancelAgain?.();
    this.cancelAgain = null;
    this.loading = false;
    this.loadingMore = false;
  }

  private async load(ask: SearchAsk, cursor: string | null, tries: number): Promise<void> {
    const controller = new AbortController();
    this.controller = controller;
    const result = await this.options.fetch({
      ...(ask.search.kind === 'words' ? { q: ask.search.words } : { similar_to: ask.search.id }),
      ...filterParams(ask.filter), start_us: ask.startUs, end_us: ask.endUs,
      limit: this.options.pageRows ?? PAGE_ROWS, ...(cursor === null ? {} : { cursor }),
    }, controller.signal).catch((): Result<IncidentSearchPage> => ({ ok: false, kind: 'network', message: '' }));
    if (controller.signal.aborted || this.controller !== controller) return;
    this.controller = null;
    if (result.ok) {
      const known = new Set(cursor === null ? [] : this.items.map((item) => item.id));
      this.items = [...(cursor === null ? [] : this.items), ...result.value.items.filter((item) => !known.has(item.id))];
      this.cursor = result.value.next_cursor ?? null;
      this.total = ask.gaps ? null : result.value.total;
      this.searchedFromUs = result.value.searched_from_us ?? null;
      this.answered = keyOf(ask);
      this.loading = false;
      this.loadingMore = false;
      this.build();
      // A place further down is being gone back to, or a page held nothing on the chosen days.
      if (this.cursor !== null && (this.rows.length < this.wanted || this.rows.length === 0)) this.goOn();
      return;
    }
    const code = result.kind === 'api' ? result.code : null;
    const status = result.kind === 'network' ? undefined : result.status;
    if (cursor !== null && !this.remade && (status === 410 || code === 'invalid_cursor')) {
      this.remade = true;
      // The server let go of the search: it is made again, down to where the rows were and a page on.
      this.wanted = this.rows.length + 1;
      void this.load(ask, null, 0);
      return;
    }
    if (code === 'search_unavailable') this.options.onUnavailable();
    else if ((status === undefined || status === 429 || status >= 500) && tries < AGAIN_MS.length) {
      const asked = result.kind === 'network' ? 0 : (result.retryAfter ?? 0) * 1_000;
      this.cancelAgain = this.options.clock.after(Math.max(AGAIN_MS[tries], asked), () => {
        this.cancelAgain = null;
        void this.load(ask, cursor, tries + 1);
      });
      return;
    }
    this.loading = false;
    this.pendingStep = null;
    if (this.loadingMore) {
      this.loadingMore = false;
      this.moreFailed = true;
    } else {
      this.items = [];
      this.answered = keyOf(ask);
      this.problem = status === 409 ? 'not-yet' : status === 404 ? 'gone' : 'failed';
    }
    this.build();
  }

  /** An event shown that went on has a newer state: its row follows it. */
  private follow(): void {
    const live = this.options.live!;
    const next = this.items.map((item) => latestIncident(item, live));
    if (next.every((item, i) => item === this.items[i])) return;
    this.items = next;
    this.build();
  }

  private build(): void {
    const zone = this.options.timeZone();
    const ask = this.ask;
    const days = ask?.gaps ? new Set(ask.days) : null;
    const shown = this.items.filter((item) => !ask?.filter.removed?.includes(item.camera_id) && (!days || days.has(incidentDay(item, zone))));
    this.rows = shown.length ? buildGroupRowsCached(shown.map((item) => [item]), zone, classNamesMap(this.classes), classParents(this.classes), this.zones, undefined, null, null) : NO_ROWS;
    this.sections = this.rows.length ? [{ key: 'best', label: 'Best match first', count: this.rows.length, countText: '', rows: this.rows }] : [];
    this.tell();
    const step = this.pendingStep;
    if (!step || this.loadingMore) return;
    const index = rowIndexOf(this.rows, step.anchorId);
    this.pendingStep = null;
    if (index >= 0 && index + 1 < this.rows.length) step.onPick(this.rows[index + 1]);
  }

  private tell(): void {
    for (const listener of [...this.listeners]) listener();
  }
}
