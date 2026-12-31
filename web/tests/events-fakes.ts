// Fakes for the events data tests: a clock that moves only when told, fetchers whose replies the test gives by hand, and incident rows and mirror states built from the server's fixtures and checked against the schema.
import { expect } from 'vitest';
import incidentTransaction from '../../crates/sw-api/fixtures/incident.json';
import incidentsPageFixture from '../../crates/sw-api/fixtures/incidents-page.json';
import type { ApiError, Change, Entry, IncidentItem, Info, Resume } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { valid } from '../src/lib/sw/schema';
import type { Clock } from '../src/ui/events/loader';

export const CAM1 = '00000000-0000-4000-8000-000000000002';
export const CAM2 = '00000000-0000-4000-8000-000000000003';
export const CAM3 = '00000000-0000-4000-8000-000000000004';
export const GENERATION = incidentTransaction.generation;

export const INFO: Pick<Info, 'capabilities' | 'classes' | 'timezone'> = {
  capabilities: ['footage.mirror', 'coverage.summary', 'analysis.v1'],
  classes: [
    { code: 0, name: 'unknown', parent: null },
    { code: 1, name: 'person', parent: null },
    { code: 2, name: 'vehicle', parent: null },
    { code: 3, name: 'animal', parent: null },
    { code: 305, name: 'deer', parent: 3 },
  ],
  timezone: 'America/Boise',
};
export const INFO_WITHOUT_ANALYSIS = { ...INFO, capabilities: ['footage.mirror', 'coverage.summary'] };

/** A clock that moves only when told; timers run in the order they are due. */
export class FakeClock implements Clock {
  time = 0;
  private timers: { at: number; run: () => void; id: number }[] = [];
  private issued = 0;
  readonly delays: number[] = [];

  now(): number {
    return this.time;
  }

  after(ms: number, run: () => void): () => void {
    const id = ++this.issued;
    this.delays.push(ms);
    this.timers.push({ at: this.time + ms, run, id });
    return () => {
      this.timers = this.timers.filter((timer) => timer.id !== id);
    };
  }

  advance(ms: number): void {
    const end = this.time + ms;
    for (;;) {
      this.timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const next = this.timers[0];
      if (!next || next.at > end) break;
      this.timers.shift();
      this.time = next.at;
      next.run();
    }
    this.time = end;
  }

  get pending(): number {
    return this.timers.length;
  }
}

export type Call<Q, T> = {
  readonly query: Q;
  readonly signal: AbortSignal;
  resolve(result: Result<T>): void;
  reject(error: unknown): void;
};

/** A fetcher whose every call waits until the test answers it. */
export class FakeFetch<Q, T> {
  readonly calls: Call<Q, T>[] = [];

  /** `schema`: the reply's schema; every reply `ok` gives is checked against it. */
  constructor(private readonly schema: Parameters<typeof valid>[0]) {}

  readonly fetch = (query: Q, signal: AbortSignal): Promise<Result<T>> =>
    new Promise<Result<T>>((resolve, reject) => {
      this.calls.push({ query, signal, resolve, reject });
    });

  /** Calls not yet answered and not aborted. */
  get open(): Call<Q, T>[] {
    return this.calls.filter((call) => !call.signal.aborted && !answered.has(call));
  }

  ok(index: number, value: T): void {
    expect(valid(this.schema, value)).toBe(true);
    answer(this.calls[index], { ok: true, value, headers: new Headers(), status: 200 });
  }

  fail(index: number, status: number, retryAfter?: number): void {
    const error: ApiError = { code: status === 404 ? 'not_found' : 'unavailable', message: `HTTP ${status}` };
    answer(this.calls[index], { ok: false, kind: 'api', code: error.code as 'not_found' | 'unavailable', error, status, retryAfter });
  }

  network(index: number): void {
    answer(this.calls[index], { ok: false, kind: 'network', message: 'The server could not be reached.' });
  }
}

const answered = new WeakSet<object>();
function answer<T>(call: Call<unknown, T>, result: Result<T>): void {
  answered.add(call);
  call.resolve(result);
}

/** Lets settled promises run their handlers. */
export async function flush(): Promise<void> {
  for (let i = 0; i < 4; i++) await Promise.resolve();
}

let serial = 0x100;
/** A fresh incident ID in the fixtures' form. */
export function nextId(): string {
  return `00000000-0000-4000-8000-${(serial++).toString(16).padStart(12, '0')}`;
}

/** An incident row: the fixture page's item with the given changes, checked against the schema. */
export function incident(change: Partial<IncidentItem>): IncidentItem {
  const item: IncidentItem = { ...(incidentsPageFixture.items[0] as IncidentItem), ...change };
  // The fixture's activity times belong to its own range: with a range of the test's own, the activity follows it
  // (from the start to the end, or to the start while open) unless the test gives one.
  if (change.start_us !== undefined && change.activity_start_us === undefined) item.activity_start_us = item.start_us;
  if ((change.start_us !== undefined || change.end_us !== undefined) && change.activity_end_us === undefined) {
    item.activity_end_us = Math.max(item.activity_start_us, item.end_us ?? item.start_us);
  }
  expect(valid('IncidentItem', item)).toBe(true);
  return item;
}

/** An open incident row (no end). */
export function openIncident(change: Partial<IncidentItem>): IncidentItem {
  return incident({ end_us: null, ...change });
}

/** The mirror entry for an incident row, as the fixture transaction carries one. */
export function incidentEntry(item: IncidentItem, version = 1): Entry {
  const { id, ...data } = item;
  return { id, version, resource: { kind: 'incident', data } };
}

/** A mirror the tests drive with schema-checked events, as the session would publish it. */
export class FakeMirror {
  readonly data = new MirrorData();
  private revision = 0;

  constructor(entries: readonly Entry[] = [], generation = GENERATION) {
    this.snapshot(entries, generation);
  }

  get state(): MirrorState {
    return this.data.state;
  }

  /** A fresh snapshot, as after a reset or a new sign-in. */
  snapshot(entries: readonly Entry[], generation = GENERATION): MirrorState {
    this.revision += 10;
    const cursor: Resume = { generation, after: this.revision };
    expect(valid('Snapshot', { generation, revision: this.revision, items: entries, next_cursor: null })).toBe(true);
    this.data.replace(cursor, entries);
    return this.state;
  }

  /** One transaction of upserts and removals, applied through the client's own mirror code. */
  transaction(changes: Change[]): MirrorState {
    const cursor = this.data.state.cursor!;
    const event = { type: 'transaction', generation: cursor.generation, previous: cursor.after, revision: cursor.after + 1, changes };
    expect(valid('Event', event)).toBe(true);
    expect(this.data.apply(event)).toBe('applied');
    return this.state;
  }

  upsert(...entries: Entry[]): MirrorState {
    return this.transaction(entries.map((entry) => ({ op: 'upsert' as const, entry })));
  }

  /** The end of an incident as the server publishes it: the terminal upsert and the removal in one transaction. */
  end(item: IncidentItem, version: number): MirrorState {
    return this.transaction([
      { op: 'upsert', entry: incidentEntry(item, version) },
      { op: 'remove', kind: 'incident', id: item.id },
    ]);
  }

  /** A reset, then a new snapshot, as the client's mirror goes through one. */
  reset(entries: readonly Entry[], reason = 'cursor_expired'): MirrorState {
    this.data.reset(reason);
    return this.snapshot(entries);
  }
}

/** The fixture transaction that opens an incident, applied to a mirror whose cursor sits where it begins. */
export function fixtureOpened(): MirrorState {
  const data = new MirrorData();
  data.replace({ generation: incidentTransaction.generation, after: incidentTransaction.previous }, []);
  expect(data.apply(incidentTransaction)).toBe('applied');
  return data.state;
}
