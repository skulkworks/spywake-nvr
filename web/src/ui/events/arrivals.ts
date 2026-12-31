// What arrived since a screen last looked: the incidents that opened after a mark the screen sets, per camera and overall, for the Go live badge (timeline) and the "1 new event ↑" pill (lists). Plain TypeScript.
import type { IncidentItem } from '../../lib/sw/api';
import { incidentDay, matchesFilter, newestFirst, normalizeFilter, type IncidentFilter, type NormalFilter } from './filter';
import type { LiveChange, LiveIncidents } from './live';

/** Arrivals kept since one mark; past it the oldest are let go and only counted. A screen sets a new mark long before. */
export const MAX_ARRIVALS = 1_000;

const NONE: readonly never[] = [];

/**
 * Counts the incidents that open after `mark()` and pass the filter: those the mirror shows for the first time (also after a reset, when they opened while the client was away). An incident open at the mark is not an arrival, even if it gains a class later; one that arrived and has since ended still counts, with its final row. A final row seen first, never open (plain motion, published once already ended), is an arrival too; the close of one already counted, or open at the mark, is not counted again. One found later in kept video (`found_later`) isn't one either. `clear()` stops counting until the next mark. Nothing is counted while analysis.v1 is absent, and arrivals are dropped when it goes away.
 */
export class Arrivals {
  private readonly live: LiveIncidents;
  private readonly unwatch: () => void;
  private readonly listeners = new Set<() => void>();
  private readonly arrived = new Map<string, IncidentItem>();
  /** The incidents open or closing at the mark, and arrivals let go past MAX_ARRIVALS, so none's final row is counted later. */
  private seen: Set<string> | null = null;
  private filter: NormalFilter;
  private itemsValue: readonly IncidentItem[] = NONE;
  private perCamera = new Map<string, number>();
  /** Arrivals that passed the filter and were let go past MAX_ARRIVALS, per camera, and their sum. */
  private readonly overflow = new Map<string, number>();
  private overflowTotal = 0;
  /** The same, per local day in the server's zone (`incidentDay`), for a list that shows only some days. */
  private readonly overflowDays = new Map<string, number>();
  /** The count last handed out, so a change in the count alone notifies too. */
  private lastCount = 0;
  private disposed = false;

  constructor(options: { live: LiveIncidents; filter?: IncidentFilter }) {
    this.live = options.live;
    this.filter = normalizeFilter(options.filter ?? {});
    this.unwatch = options.live.watch((change) => this.follow(change));
  }

  /** Whether a mark is set. */
  get marked(): boolean {
    return this.seen !== null;
  }

  /** The arrivals that pass the filter, newest first. */
  get items(): readonly IncidentItem[] {
    return this.itemsValue;
  }

  /** How many arrived and pass the filter (including any let go past MAX_ARRIVALS). */
  get count(): number {
    return this.lastCount;
  }

  /** How many arrivals on these local days (server zone) were let go past MAX_ARRIVALS and are only counted. */
  overflowOn(days: Iterable<string>): number {
    let count = 0;
    for (const day of days) count += this.overflowDays.get(day) ?? 0;
    return count;
  }

  /** How many of one camera's incidents arrived and pass the filter (including any let go past MAX_ARRIVALS). */
  countFor(cameraId: string): number {
    let count = this.perCamera.get(cameraId);
    if (count === undefined) {
      count = this.overflow.get(cameraId) ?? 0;
      for (const item of this.itemsValue) if (item.camera_id === cameraId) count++;
      this.perCamera.set(cameraId, count);
    }
    return count;
  }

  /**
   * Starts counting from now: what is open now is not an arrival, nor what is already closing (ended, its final row
   * still being read), whose final row lands after the mark.
   */
  mark(): void {
    if (this.disposed) return;
    const hadAny = this.count > 0;
    this.seen = new Set([...this.live.open.keys(), ...this.live.closing.keys()]);
    this.arrived.clear();
    this.clearOverflow();
    if (hadAny) this.refresh(true);
  }

  /** Stops counting (back at live, or at the top of the list). */
  clear(): void {
    if (this.disposed || this.seen === null) return;
    this.seen = null;
    const hadAny = this.count > 0;
    this.arrived.clear();
    this.clearOverflow();
    if (hadAny) this.refresh(true);
  }

  /** Counts with another filter from the same mark (the list's class chips changed). Arrivals already let go past MAX_ARRIVALS were counted under the old filter and are no longer counted: only those kept are tested against the new one. */
  setFilter(filter: IncidentFilter): void {
    if (this.disposed) return;
    this.filter = normalizeFilter(filter);
    this.clearOverflow();
    this.refresh(false);
  }

  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.unwatch();
    this.listeners.clear();
    this.arrived.clear();
  }

  private follow(change: LiveChange): void {
    if (change.availability && !this.live.isAvailable) {
      const hadAny = this.count > 0;
      this.arrived.clear();
      this.clearOverflow();
      if (hadAny) this.refresh(true);
      return;
    }
    if (this.seen === null) return;
    let touched = false;
    for (const item of change.opened) {
      if (this.seen.has(item.id) || this.arrived.has(item.id)) continue;
      this.arrived.set(item.id, item);
      touched = true;
    }
    for (const item of change.updated) {
      if (!this.arrived.has(item.id)) continue;
      this.arrived.set(item.id, item);
      touched = true;
    }
    for (const item of change.ended) {
      // One that was found later, in video of a day that has been, is no news.
      if (this.seen.has(item.id) || item.found_later) continue;
      // The close of an arrival updates its row; a final row seen first arrives.
      this.arrived.set(item.id, item);
      touched = true;
    }
    for (const id of change.dropped) if (this.arrived.delete(id)) touched = true;
    while (this.arrived.size > MAX_ARRIVALS) {
      const [id, item] = this.arrived.entries().next().value!;
      if (matchesFilter(item, this.filter, this.live.parents)) {
        this.overflow.set(item.camera_id, (this.overflow.get(item.camera_id) ?? 0) + 1);
        const day = incidentDay(item, this.live.timeZone);
        this.overflowDays.set(day, (this.overflowDays.get(day) ?? 0) + 1);
        this.overflowTotal++;
      }
      this.arrived.delete(id);
      this.seen.add(id);
    }
    if (touched) this.refresh(false);
  }

  private clearOverflow(): void {
    this.overflow.clear();
    this.overflowDays.clear();
    this.overflowTotal = 0;
  }

  /** Rebuilds what is handed out; notifies when the items or the count differ (or always, when `force`). */
  private refresh(force: boolean): void {
    const items: IncidentItem[] = [];
    for (const item of this.arrived.values()) if (matchesFilter(item, this.filter, this.live.parents)) items.push(item);
    items.sort(newestFirst);
    const count = items.length + this.overflowTotal;
    if (!force && sameItems(items, this.itemsValue) && count === this.lastCount) return;
    this.itemsValue = items.length ? items : NONE;
    this.lastCount = count;
    this.perCamera = new Map();
    for (const listener of [...this.listeners]) {
      if (this.disposed) return;
      if (this.listeners.has(listener)) listener();
    }
  }
}

function sameItems(a: readonly IncidentItem[], b: readonly IncidentItem[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}
