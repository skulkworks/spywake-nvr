// The incidents open now, from the mirror's `incident` kind, and the final row of each one that ends, for every events screen of a session. One per session: the history, counts and arrivals of each screen follow it. Plain TypeScript.
import type { Entry, IncidentItem, Info } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import type { MirrorState } from '../../lib/sw/mirror';
import { analysisAvailable, classParents, newestFirst, type ClassParents } from './filter';
import { EventsLoader, type Clock } from './loader';

type IncidentFetcher = (id: string, signal: AbortSignal) => Promise<Result<IncidentItem>>;

/** What changed in one notification, for the loaders that follow LiveIncidents. Every list is empty when nothing of its kind happened. */
export type LiveChange = {
  /** Incidents that entered the mirror since the last change (opened, or first seen after a snapshot). */
  readonly opened: readonly IncidentItem[];
  /** Open incidents with a newer version: a track joined, a class or zone was added, a new snapshot. */
  readonly updated: readonly IncidentItem[];
  /** Incidents that left the mirror (they ended), with their last open row, while their final row is fetched. */
  readonly closing: readonly IncidentItem[];
  /** Final rows (with `end_us`) of incidents that ended. */
  readonly ended: readonly IncidentItem[];
  /** Incidents that ended and that the server no longer gives (404): drop them. */
  readonly dropped: readonly string[];
  /** The mirror was reset or taken again from a snapshot, or the zone changed: whatever opened and ended meanwhile is unknown, so loaded days are asked for again. */
  readonly rebuilt: boolean;
  /** Analysis became available or unavailable (read `live.isAvailable`). */
  readonly availability: boolean;
  /**
   * Cameras that just left the catalog (removed, or no longer this person's): every loader drops what it holds of them
   * and ignores what a reply still under way brings of them. `goneCameras` has them all.
   */
  readonly gone: readonly string[];
};

type LiveIncidentsOptions = {
  /** `/info`: capabilities (analysis.v1), classes (for filters) and the server's time zone. */
  readonly info: Pick<Info, 'capabilities' | 'classes' | 'timezone'>;
  /** `Control.incident`, for the final row of an incident that left the mirror. */
  readonly fetchIncident: IncidentFetcher;
  readonly clock: Clock;
  readonly random?: () => number;
};

/** An open incident as last read: its version counts only within the generation it was read in. */
type Open = { readonly version: number; readonly generation: string; readonly item: IncidentItem };

/** How many final rows LiveIncidents remembers, so a page asked for before an incident ended is corrected when it lands after the end. */
export const RECENT_ENDED = 256;

const NONE: readonly never[] = [];
const NO_ITEMS: ReadonlyMap<string, IncidentItem> = new Map();

const passedKey = (cursor: { readonly generation: string; readonly after: number }) => `${cursor.generation}\u0000${cursor.after}`;

const itemOf = (entry: Entry): IncidentItem | null =>
  entry.resource.kind === 'incident' ? { id: entry.id, ...(entry.resource.data as Omit<IncidentItem, 'id'>) } : null;

/**
 * The incidents open now, kept current from the mirror's `incident` kind (open, update, end), rebuilt on a reset or a new snapshot. An incident that leaves the mirror has ended: the terminal upsert and the removal arrive in one transaction, so the mirror state never holds the final row, and LiveIncidents asks `GET /incidents/{id}` for it (at most two out, retried with backoff; a 404 drops it). An incident that ends without ever being open (plain motion, which the server publishes once, already ended) is ended from the final row the mirror passes on with that event (`MirrorState.passed`).
 *
 * Wiring: call `setMirror` with every mirror state the session publishes, `setInfo` whenever `/info` is read again, and `reconnected()` when the mirror connects again within the same sign-in (the new snapshot cannot be told from a stream of changes, so what ended meanwhile is treated as unknown).
 *
 * Lifetime: make one LiveIncidents, and every loader that follows it, per sign-in, and dispose them all at sign-out; a new sign-in makes new ones. A 401 stops a loader for good, and `reconnected()` does not undo it. While analysis.v1 is absent nothing is read from the mirror and nothing is asked for: `status` is `unavailable` and `open` is empty.
 */
export class LiveIncidents extends EventsLoader {
  private readonly fetchIncident: IncidentFetcher;
  private readonly watchers = new Set<(change: LiveChange) => void>();
  private readonly openById = new Map<string, Open>();
  private readonly closingById = new Map<string, IncidentItem>();
  /** What `closing` hands out: a new map after closing changed, like `open`. */
  private closingItems: ReadonlyMap<string, IncidentItem> | null = null;
  private readonly endedById = new Map<string, IncidentItem>();
  private parentsValue: ClassParents;
  private zone: string;
  private lastState: MirrorState | null = null;
  private lastKind: ReadonlyMap<string, Entry> | undefined;
  private lastResets = -1;
  private lastDiscards = 0;
  private lastGeneration: string | null = null;
  /**
   * The generation and revision whose `passed` rows were last taken: a duplicate frame or a
   * socket phase change publishes the same state again, and its rows are taken once, whatever the ended cache holds.
   * Forgotten whenever the mirror resets or is taken again from a snapshot: after a rewind (the
   * cursor-ahead recovery) another transaction may come at the same generation and revision.
   */
  private passedAt: string | null = null;
  private synced = false;
  private gap = false;
  /** Set from a reset that threw the mirror's entries away until the next snapshot is read. */
  private discarded = false;
  private openItems: ReadonlyMap<string, IncidentItem> = NO_ITEMS;
  private perCamera = new Map<string, readonly IncidentItem[]>();
  private pending: {
    opened: IncidentItem[];
    updated: IncidentItem[];
    closing: IncidentItem[];
    ended: IncidentItem[];
    dropped: string[];
    rebuilt: boolean;
    availability: boolean;
    gone: string[];
  } | null = null;
  private goneValue: ReadonlySet<string> = new Set();
  private tellingValue = false;

  constructor(options: LiveIncidentsOptions) {
    super(options.clock, options.random, analysisAvailable(options.info));
    this.fetchIncident = options.fetchIncident;
    this.parentsValue = classParents(options.info.classes);
    this.zone = options.info.timezone;
  }

  /** Whether the server advertises analysis.v1. */
  get isAvailable(): boolean {
    return this.available;
  }

  /** The server's IANA time zone, in which local days are counted. */
  get timeZone(): string {
    return this.zone;
  }

  /** The top-level class of each class code from `/info.classes`. */
  get parents(): ClassParents {
    return this.parentsValue;
  }

  /**
   * Whether `open` is known to be current. False from a reset that threw the mirror's entries away (a new generation,
   * a permission change) until the next snapshot is read: `open` still holds what was open before, which may have
   * ended meanwhile. A reset that keeps the entries to resume from, and a reconnect, leave it true. Subscribers are
   * told when it changes.
   */
  get known(): boolean {
    return !this.discarded;
  }

  /** The incidents open now by ID (a new map only when one opens, changes or ends). */
  get open(): ReadonlyMap<string, IncidentItem> {
    return this.openItems;
  }

  /** One camera's open incidents, newest first (the same array until they change). */
  openFor(cameraId: string): readonly IncidentItem[] {
    let list = this.perCamera.get(cameraId);
    if (!list) {
      const found: IncidentItem[] = [];
      for (const item of this.openItems.values()) if (item.camera_id === cameraId) found.push(item);
      list = found.length ? found.sort(newestFirst) : NONE;
      this.perCamera.set(cameraId, list);
    }
    return list;
  }

  /** Incidents that ended and whose final row is still being fetched, by ID (a new map after a change, the same one until then). */
  get closing(): ReadonlyMap<string, IncidentItem> {
    return this.closingItems ??= new Map(this.closingById);
  }

  /** The cameras that left the catalog during this sign-in and have not come back: nothing of theirs is kept. */
  get goneCameras(): ReadonlySet<string> {
    return this.goneValue;
  }

  /**
   * Takes the session's cameras that left the catalog. Those new to the set go to the watchers as `gone`, so the
   * loaders drop what they hold of them; one back in the catalog is simply no longer ignored.
   */
  setGoneCameras(gone: ReadonlySet<string>): void {
    if (this.disposed) return;
    const left = [...gone].filter((id) => !this.goneValue.has(id));
    this.goneValue = new Set(gone);
    if (!left.length) return;
    this.update(() => {
      this.change().gone.push(...left);
      this.markChanged();
    });
  }

  /** The final row of an incident that ended while this client watched, among the last 256. */
  recentlyEnded(id: string): IncidentItem | undefined {
    return this.endedById.get(id);
  }

  /** Like subscribe, with what changed; watchers run before subscribers. For the loaders in this folder. */
  watch(watcher: (change: LiveChange) => void): () => void {
    if (this.disposed) return () => {};
    this.watchers.add(watcher);
    return () => {
      this.watchers.delete(watcher);
    };
  }

  /** Takes the session's mirror state. A state without a cursor (between snapshots, or signed out) is not read. */
  setMirror(state: MirrorState): void {
    if (this.disposed) return;
    if (!state.cursor) {
      this.gap = this.synced;
      this.passedAt = null;
      // The mirror says it threw its entries away (it keeps them only for a reset it can resume from).
      if (this.synced && this.active && !this.discarded && (state.discards ?? 0) !== this.lastDiscards) {
        this.update(() => {
          this.discarded = true;
          this.markChanged();
        });
      }
      return;
    }
    this.lastState = state;
    if (!this.active) return;
    if (state.resets !== this.lastResets || state.cursor.generation !== this.lastGeneration) this.passedAt = null;
    const kind = state.kinds.get('incident');
    const rebuilt = this.synced &&
      (this.gap || state.resets !== this.lastResets || state.cursor.generation !== this.lastGeneration);
    if (kind === this.lastKind && !rebuilt && this.synced && !this.passedIsNew(state)) return;
    this.update(() => this.sync(state, rebuilt));
  }

  /** Takes `/info` again: analysis.v1 appearing or going away, classes, and the time zone. */
  setInfo(info: Pick<Info, 'capabilities' | 'classes' | 'timezone'>): void {
    if (this.disposed) return;
    const available = analysisAvailable(info);
    const zoneChanged = info.timezone !== this.zone;
    const parents = classParents(info.classes);
    const parentsChanged = !sameParents(parents, this.parentsValue);
    if (available === this.available && !zoneChanged && !parentsChanged) return;
    this.update(() => {
      if (parentsChanged) this.parentsValue = parents;
      if (zoneChanged) this.zone = info.timezone;
      if (zoneChanged || parentsChanged) {
        this.change().rebuilt = true;
        this.markChanged();
      }
      this.setAvailability(available);
    });
  }

  /** Whether `state` carries incident rows passed on by an event whose rows were not taken yet. */
  private passedIsNew(state: MirrorState): boolean {
    if (!state.cursor || !state.passed?.some((entry) => entry.resource.kind === 'incident')) return false;
    return passedKey(state.cursor) !== this.passedAt;
  }

  /** Takes an incident out of closing, with its request or retry, when the mirror shows its end or it is open again. */
  private leaveClosing(id: string): boolean {
    if (!this.closingById.delete(id)) return false;
    this.closingItems = null;
    this.cancel(id);
    return true;
  }

  /** After the mirror connects again within one sign-in: the next mirror state is a new snapshot, and what ended meanwhile is unknown. Not for a new sign-in, which makes a new LiveIncidents. */
  reconnected(): void {
    if (this.disposed) return;
    this.gap = this.synced;
  }

  protected availabilityChanged(available: boolean): void {
    const change = this.change();
    change.availability = true;
    this.markChanged();
    if (!available) {
      this.openById.clear();
      this.closingById.clear();
      this.closingItems = null;
      this.openItems = NO_ITEMS;
      this.lastKind = undefined;
      this.synced = false;
      this.gap = false;
      this.discarded = false;
      return;
    }
    if (this.lastState) this.sync(this.lastState, false);
  }

  protected pump(): void {
    for (const [id] of this.closingById) {
      if (this.freeSlots <= 0) return;
      if (this.busy(id)) continue;
      this.request(
        id,
        (signal) => this.fetchIncident(id, signal),
        (item) => {
          if (!this.closingById.has(id)) return;
          if (item.end_us == null) return 'retry';
          this.closingById.delete(id);
          this.closingItems = null;
          this.remember(item);
          this.change().ended.push(item);
          this.markChanged();
        },
        () => {
          if (!this.closingById.delete(id)) return;
          this.closingItems = null;
          this.change().dropped.push(id);
          this.markChanged();
        },
      );
    }
  }

  /** Whether the watchers are being told of a change now: one that hears of it several ways can wait for its own turn. */
  get telling(): boolean {
    return this.tellingValue;
  }

  protected publish(): void {
    if (this.perCamera.size) this.perCamera = new Map();
    const change = this.pending;
    this.pending = null;
    if (!change) return;
    const out: LiveChange = change;
    this.tellingValue = true;
    try {
      for (const watcher of [...this.watchers]) {
        if (this.disposed) return;
        if (this.watchers.has(watcher)) watcher(out);
      }
    } finally {
      this.tellingValue = false;
    }
  }

  protected disposing(): void {
    this.watchers.clear();
  }

  private remember(item: IncidentItem): void {
    this.endedById.delete(item.id);
    this.endedById.set(item.id, item);
    if (this.endedById.size > RECENT_ENDED) this.endedById.delete(this.endedById.keys().next().value!);
  }

  private change() {
    return this.pending ??= {
      opened: [], updated: [], closing: [], ended: [], dropped: [], rebuilt: false, availability: false, gone: [],
    };
  }

  private sync(state: MirrorState, rebuilt: boolean): void {
    const kind = state.kinds.get('incident');
    const previous = this.lastKind;
    this.lastKind = kind;
    this.lastResets = state.resets;
    this.lastDiscards = state.discards ?? 0;
    this.lastGeneration = state.cursor?.generation ?? null;
    this.synced = true;
    this.gap = false;
    let changed = false;
    if (this.discarded) {
      this.discarded = false;
      changed = true;
    }
    if (rebuilt) {
      this.change().rebuilt = true;
      changed = true;
    }
    const generation = state.cursor?.generation ?? '';
    const seen = new Set<string>();
    for (const [id, entry] of kind ?? []) {
      const item = itemOf(entry);
      if (!item) continue;
      seen.add(id);
      if (item.end_us != null) {
        // A final row in the mirror itself needs no request.
        const wasOpen = this.openById.delete(id);
        const wasClosing = this.leaveClosing(id);
        if (wasOpen || wasClosing || !previous?.has(id)) {
          this.remember(item);
          this.change().ended.push(item);
          changed = true;
        }
        continue;
      }
      const known = this.openById.get(id);
      if (!known) {
        this.openById.set(id, { version: entry.version, generation, item });
        if (this.leaveClosing(id)) this.change().updated.push(item);
        else this.change().opened.push(item);
        changed = true;
      } else if (known.version !== entry.version || known.generation !== generation) {
        // A new generation's snapshot may reuse an ID and version with other values: they drive what is shown.
        this.openById.set(id, { version: entry.version, generation, item });
        this.change().updated.push(item);
        changed = true;
      }
    }
    // Final rows of incidents that ended in the event just applied without ever being open here, as the server
    // publishes plain motion: ended, as a final row in the mirror itself. One that was open goes on below.
    const passed = this.passedIsNew(state) ? state.passed ?? [] : [];
    if (state.passed?.length && state.cursor) this.passedAt = passedKey(state.cursor);
    for (const entry of passed) {
      if (entry.resource.kind !== 'incident' || this.openById.has(entry.id) || this.closingById.has(entry.id)) continue;
      const item = itemOf(entry);
      if (!item || item.end_us == null) continue;
      this.remember(item);
      this.change().ended.push(item);
      changed = true;
    }
    for (const [id, known] of this.openById) {
      if (seen.has(id)) continue;
      this.openById.delete(id);
      this.closingById.set(id, known.item);
      this.closingItems = null;
      this.change().closing.push(known.item);
      changed = true;
    }
    if (!changed) return;
    const items = new Map<string, IncidentItem>();
    for (const [id, known] of this.openById) items.set(id, known.item);
    this.openItems = items;
    this.markChanged();
  }
}

function sameParents(a: ClassParents, b: ClassParents): boolean {
  if (a.size !== b.size) return false;
  for (const [code, parent] of a) if (b.get(code) !== parent || !b.has(code)) return false;
  return true;
}

/**
 * An incident as the live incidents know it now, by ID: its final row once it has ended while this client watched,
 * else its open row, else as it was. A row that has ended is final and stays as it is. For a copy held outside the
 * loaders (an incident looked up on its own), so it ends where it ended.
 */
export function latestIncident(
  item: IncidentItem,
  live: { readonly open: ReadonlyMap<string, IncidentItem>; recentlyEnded(id: string): IncidentItem | undefined },
): IncidentItem {
  if (item.end_us != null) return item;
  return live.recentlyEnded(item.id) ?? live.open.get(item.id) ?? item;
}
