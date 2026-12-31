import type { Entry, Event, PageQuery, Resource, Resume, Snapshot } from './api';
import { describe } from './control';
import type { Control } from './control';
import { Backoff, ReconnectBackoff } from './retry';
import { valid } from './schema';

export type MirrorPhase = 'snapshot' | 'connecting' | 'connected' | 'retrying' | 'signed-out';
export type MirrorState = {
  cursor: Readonly<Resume> | null;
  kinds: ReadonlyMap<string, ReadonlyMap<string, Entry>>;
  phase: MirrorPhase;
  resets: number;
  /**
   * How many times the entries were thrown away: by a reset that cannot resume (a new generation, a permission
   * change) or by stopping. A reset the mirror can resume from keeps its entries and does not count. Absent counts as 0.
   */
  discards?: number;
  /**
   * Entries the event just applied upserted and then removed: the final row of something that ended without
   * ever being active, as the server publishes plain motion (a version-1 terminal upsert followed by its removal).
   * They are not in `kinds`; only for that one event, absent otherwise.
   */
  passed?: readonly Entry[];
  detail: string;
  /** While `retrying`: when the next attempt starts (`Date.now()` milliseconds), for "Trying again in 4 s." */
  retryAt?: number;
  /**
   * While `retrying`: whether the link was lost (the socket closed, or the server failed or could not be reached),
   * false for a reset from the server, which is no outage. Absent counts as lost.
   */
  lost?: boolean;
};

/**
 * After a longer silence than this, a mirror that connects again asks how things are now. A quiet night has 22 s between
 * two events on average and up to 46 s.
 */
export const SHORT_LOSS_MS = 120_000;

const recoverableCursor = new Set(['cursor_expired', 'cursor_ahead', 'slow_reader']);

export class MirrorData {
  state: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, discards: 0, detail: '' };

  replace(cursor: Resume, entries: readonly Entry[]) {
    const kinds = new Map<string, Map<string, Entry>>();
    for (const entry of entries) {
      const kind = entry.resource.kind;
      let values = kinds.get(kind);
      if (!values) kinds.set(kind, values = new Map());
      if (values.has(entry.id)) throw new Error('Duplicate snapshot entry.');
      values.set(entry.id, entry);
    }
    this.state = { ...this.state, cursor, kinds, passed: undefined };
  }

  apply(raw: unknown): 'applied' | 'duplicate' | 'reset' {
    if (!valid('Event', raw)) return this.reset('invalid_event');
    const event = raw as Event;
    if (event.type === 'reset') return this.reset(event.reason);
    const cursor = this.state.cursor;
    if (!cursor || cursor.generation !== event.generation) return this.reset('generation_changed');
    if (event.revision <= cursor.after) return 'duplicate';
    if (event.previous !== cursor.after) return this.reset('missing_revision');

    const kinds = new Map(this.state.kinds);
    const touched = new Map<string, Map<string, Entry>>();
    const upserted = new Map<string, Entry>();
    const passed: Entry[] = [];
    for (const change of event.changes) {
      const kind = change.op === 'upsert' ? change.entry.resource.kind : change.kind;
      let values = touched.get(kind);
      if (!values) {
        if (change.op === 'remove' && !kinds.has(kind)) continue;
        values = new Map(kinds.get(kind));
        kinds.set(kind, values);
        touched.set(kind, values);
      }
      if (change.op === 'upsert') {
        values.set(change.entry.id, change.entry);
        upserted.set(`${kind}\u0000${change.entry.id}`, change.entry);
      } else {
        values.delete(change.id);
        const entry = upserted.get(`${kind}\u0000${change.id}`);
        if (entry) passed.push(entry);
      }
    }
    for (const [kind, values] of touched) if (!values.size) kinds.delete(kind);
    this.state = {
      ...this.state, kinds, cursor: { generation: event.generation, after: event.revision },
      passed: passed.length ? passed : undefined,
    };
    return 'applied';
  }

  reset(reason: string): 'reset' {
    const keep = recoverableCursor.has(reason);
    const discards = (this.state.discards ?? 0) + (keep ? 0 : 1);
    this.state = { cursor: null, kinds: keep ? this.state.kinds : new Map(),
      phase: 'snapshot', resets: this.state.resets + 1, discards, detail: reason };
    return 'reset';
  }
}

// A mapped lookup extracts literal branches without allowing the generated unknown-kind branch to widen them.
export type KnownResource<K extends string> = Extract<Resource, { kind: K }>;
export function resources<K extends string>(state: MirrorState, kind: K): (Entry & { resource: KnownResource<K> })[] {
  return [...(state.kinds.get(kind)?.values() ?? [])] as (Entry & { resource: KnownResource<K> })[];
}

export class Mirror {
  private readonly data = new MirrorData();
  /** After a reset from the server: soon, so a new snapshot follows at once, and never in a tight loop. */
  private readonly backoff = new Backoff();
  /** After the server could not be reached or failed: 1, 2, 4, 8, then every 15 s. */
  private readonly reconnect: ReconnectBackoff;
  private socket?: WebSocket;
  private timer?: ReturnType<typeof setTimeout>;
  private stopped = true;
  private run = 0;
  /**
   * When the server last said how things are (`Date.now()`). Not when the socket closed: a laptop that slept only
   * notices that as it wakes.
   */
  private heard = 0;
  /** The generation of the entries held. */
  private generation = '';

  constructor(private readonly client: Pick<Control, 'snapshot' | 'events'>,
    private readonly publish: (state: MirrorState) => void,
    private readonly signedOut: () => void,
    random: () => number = Math.random) {
    this.reconnect = new ReconnectBackoff(random);
  }

  start() {
    if (!this.stopped) return;
    this.stopped = false;
    void this.connect(++this.run);
  }

  stop() {
    this.stopped = true;
    this.run++;
    clearTimeout(this.timer);
    // The next sign-in starts its schedules afresh.
    this.backoff.reset();
    this.reconnect.reset();
    // A normal closure code: WebKit logs a console error for a close() without one when the recorder does not
    // answer the close frame.
    this.socket?.close(1000);
    this.socket = undefined;
    this.data.replace({ generation: '', after: 0 }, []);
    this.data.state = { ...this.data.state, cursor: null, phase: 'signed-out', discards: (this.data.state.discards ?? 0) + 1 };
    this.publish(this.data.state);
  }

  private current(run: number) { return !this.stopped && this.run === run; }

  /**
   * Tries again at once while waiting to retry (Settings' Retry Now); does nothing otherwise. It is a new attempt: the
   * one it replaces, its disconnect check included, can no longer schedule a retry.
   */
  retryNow() {
    if (this.stopped || this.data.state.phase !== 'retrying') return;
    clearTimeout(this.timer);
    void this.connect(++this.run);
  }

  private phase(phase: MirrorPhase, detail = this.data.state.detail, retryAt?: number, lost?: boolean) {
    this.data.state = { ...this.data.state, phase, detail, retryAt, lost: phase === 'retrying' ? lost ?? true : undefined };
    this.publish(this.data.state);
  }

  private unauthenticated() {
    this.stop();
    this.signedOut();
  }

  private retry(run: number, detail: string, after = 0, schedule: Backoff | ReconnectBackoff = this.reconnect, lost = true) {
    if (!this.current(run)) return;
    const delay = Math.max(after * 1000, schedule.delay());
    this.phase('retrying', detail, Date.now() + delay, lost);
    this.timer = setTimeout(() => void this.connect(run), delay);
  }

  private async connect(run: number) {
    if (!this.current(run)) return;
    // After a short loss the few events missed bring everything up to date soonest. After a longer one they would play
    // the whole time away through, each car of the night on its tile. A new snapshot says how things are now. It is
    // the reset the server sends for a cursor that is too old: whoever holds past events, grants or coverage reads them again.
    if (this.data.state.cursor && Date.now() - this.heard > SHORT_LOSS_MS) this.data.reset('cursor_expired');
    if (!this.data.state.cursor) {
      this.phase('snapshot');
      const entries: Entry[] = [];
      const seen = new Set<string>();
      const page: PageQuery = { limit: 200 };
      let cut: Resume | undefined;
      do {
        const result = await this.client.snapshot(page);
        if (!this.current(run)) return;
        if (!result.ok) {
          if (result.kind === 'api' && result.status === 401) this.unauthenticated();
          else this.retry(run, describe(result), result.kind === 'api' ? result.retryAfter : undefined);
          return;
        }
        if (!valid('Snapshot', result.value)) {
          this.retry(run, 'Invalid snapshot page.');
          return;
        }
        const { generation, revision, items, next_cursor } = result.value as Snapshot;
        cut ??= { generation, after: revision };
        if (cut.generation !== generation || cut.after !== revision || (next_cursor && seen.has(next_cursor))) {
          this.retry(run, 'Inconsistent snapshot pages.');
          return;
        }
        entries.push(...items);
        if (next_cursor) seen.add(next_cursor);
        page.cursor = next_cursor;
      } while (page.cursor);
      // Another history or other permissions, which the server would have said on the socket: what is held from before
      // counts as thrown away. The new entries take its place at once, with no empty page between.
      if (this.data.state.kinds.size && this.generation !== cut.generation) this.data.reset('generation_changed');
      try {
        this.data.replace(cut, entries);
        this.generation = cut.generation;
        this.heard = Date.now();
      } catch {
        this.retry(run, 'Duplicate snapshot entry.');
        return;
      }
    }

    const cursor = this.data.state.cursor;
    if (!cursor) return;
    this.phase('connecting');
    let socket: WebSocket;
    try {
      socket = this.client.events(cursor);
    } catch {
      this.retry(run, 'The event socket could not be opened.');
      return;
    }
    this.socket = socket;
    const active = () => this.current(run) && this.socket === socket;
    let openedAt: number | undefined;
    socket.onopen = () => {
      if (!active()) return;
      openedAt = performance.now();
      this.phase('connected');
    };
    socket.onmessage = ({ data }) => {
      if (!active()) return;
      let parsed: unknown;
      try { if (typeof data === 'string') parsed = JSON.parse(data); } catch { /* Treat invalid JSON as a reset. */ }
      const change = this.data.apply(parsed);
      this.publish(this.data.state);
      if (change === 'reset') {
        this.socket = undefined;
        socket.close(1000);
        this.retry(run, this.data.state.detail, 0, this.backoff, false);
      } else if (change === 'applied') {
        this.heard = Date.now();
        // Only the reset's short wait: the reconnect schedule starts again only after 5 s open,
        // so a socket that takes one event and closes keeps backing off.
        this.backoff.reset();
      }
    };
    socket.onclose = () => {
      if (!active()) return;
      this.socket = undefined;
      if (openedAt !== undefined && performance.now() - openedAt >= 5_000) {
        this.backoff.reset();
        this.reconnect.reset();
      }
      // Tried again on the reconnect schedule. Whether the server is there at all, and a 401, is the session's one
      // outage check: the mirror asks nothing of its own here.
      this.retry(run, 'The event socket disconnected.');
    };
  }
}
