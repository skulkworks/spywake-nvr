import { describe, expect, it, vi } from 'vitest';
import incidentTransaction from '../../crates/sw-api/fixtures/incident.json';
import type { IncidentItem } from '../src/lib/sw/api';
import { LiveIncidents, RECENT_ENDED, type LiveChange } from '../src/ui/events/live';
import {
  CAM1,
  CAM2,
  FakeClock,
  FakeFetch,
  FakeMirror,
  fixtureOpened,
  flush,
  INFO,
  INFO_WITHOUT_ANALYSIS,
  incident,
  incidentEntry,
  nextId,
  openIncident,
} from './events-fakes';

const T0 = 1_800_000_000_000_000;

function setup(info = INFO) {
  const clock = new FakeClock();
  const fetch = new FakeFetch<string, IncidentItem>('IncidentItem');
  const live = new LiveIncidents({ info, fetchIncident: fetch.fetch, clock, random: () => 0 });
  const changes: LiveChange[] = [];
  const calls = vi.fn();
  live.watch((change) => changes.push(change));
  live.subscribe(calls);
  return { clock, fetch, live, changes, calls };
}

describe('LiveIncidents from the mirror', () => {
  it('takes the fixture transaction that opens an incident', () => {
    const { live, changes, calls } = setup();
    live.setMirror(fixtureOpened());
    const entry = incidentTransaction.changes[0].entry;
    const item = { id: entry.id, ...entry.resource.data } as IncidentItem;
    expect([...live.open.values()]).toEqual([item]);
    expect(live.openFor(CAM1)).toEqual([item]);
    expect(live.openFor(CAM2)).toEqual([]);
    expect(changes).toHaveLength(1);
    expect(changes[0]).toMatchObject({ opened: [item], updated: [], closing: [], ended: [], rebuilt: false });
    expect(calls).toHaveBeenCalledTimes(1);
    expect(live.status).toEqual({ kind: 'loaded' });
  });

  it('lists a camera newest first and keeps the same arrays when nothing changes', () => {
    const { live, calls } = setup();
    const older = openIncident({ id: nextId(), start_us: T0 });
    const newer = openIncident({ id: nextId(), start_us: T0 + 5_000_000 });
    const other = openIncident({ id: nextId(), camera_id: CAM2, start_us: T0 + 1 });
    const mirror = new FakeMirror([incidentEntry(older), incidentEntry(newer), incidentEntry(other)]);
    live.setMirror(mirror.state);
    const open = live.open;
    const list = live.openFor(CAM1);
    expect(list.map((item) => item.id)).toEqual([newer.id, older.id]);
    expect(live.openFor(CAM1)).toBe(list);
    // The same state, and a change to another kind, change nothing and notify nobody.
    live.setMirror(mirror.state);
    live.setMirror(mirror.upsert({ id: CAM1, version: 4, resource: { kind: 'catalog', data: { name: 'Gate', enabled: true, retired: false } } }));
    expect(calls).toHaveBeenCalledTimes(1);
    expect(live.open).toBe(open);
    expect(live.openFor(CAM1)).toBe(list);
  });

  it('passes an update with a newer version on, and a resent same version not', () => {
    const { live, changes } = setup();
    const item = openIncident({ id: nextId(), classes: [1] });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    const grown = { ...item, classes: [1, 305] };
    live.setMirror(mirror.upsert(incidentEntry(grown, 2)));
    expect(changes[1]).toMatchObject({ opened: [], updated: [grown] });
    expect(live.open.get(item.id)).toEqual(grown);
    live.setMirror(mirror.upsert(incidentEntry(grown, 2)));
    expect(changes).toHaveLength(2);
  });

  it('fetches the final row of an incident that ends, then passes it on as ended', async () => {
    const { live, fetch, changes, calls } = setup();
    const item = openIncident({ id: nextId(), start_us: T0 });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    const final = { ...item, end_us: T0 + 20_000_000 };
    live.setMirror(mirror.end(final, 2));
    // The mirror state never holds the terminal row: the transaction removed it.
    expect(mirror.state.kinds.get('incident')).toBeUndefined();
    expect(changes[1]).toMatchObject({ closing: [item], ended: [] });
    expect(live.open.size).toBe(0);
    expect([...live.closing.keys()]).toEqual([item.id]);
    expect(fetch.calls.map((call) => call.query)).toEqual([item.id]);
    expect(live.status).toEqual({ kind: 'loading' });
    fetch.ok(0, final);
    await flush();
    expect(changes[2]).toMatchObject({ ended: [final], closing: [] });
    expect(live.closing.size).toBe(0);
    expect(live.status).toEqual({ kind: 'loaded' });
    expect(calls).toHaveBeenCalledTimes(3);
  });

  it('asks again with backoff while the server has no end for it yet, and drops it on 404', async () => {
    const { live, fetch, clock, changes } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a), incidentEntry(b)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.transaction([
      { op: 'remove', kind: 'incident', id: a.id },
      { op: 'remove', kind: 'incident', id: b.id },
    ]));
    fetch.ok(0, a);
    fetch.fail(1, 404);
    await flush();
    expect(changes.at(-1)).toMatchObject({ dropped: [b.id], ended: [] });
    expect(live.status).toEqual({ kind: 'failed', message: 'The server has not finished this incident yet.', heldUntil: null });
    expect(clock.delays).toEqual([125]);
    clock.advance(125);
    expect(fetch.open.map((call) => call.query)).toEqual([a.id]);
  });

  it('lets go of the request or retry of an incident that leaves closing', async () => {
    const { live, fetch, clock } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a), incidentEntry(b)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.transaction([
      { op: 'remove', kind: 'incident', id: a.id },
      { op: 'remove', kind: 'incident', id: b.id },
    ]));
    fetch.fail(0, 503);
    await flush();
    expect(clock.pending).toBe(1);
    // A's final row comes in the mirror while its retry waits, and B is open again while its request is out.
    live.setMirror(mirror.upsert(incidentEntry({ ...a, end_us: a.start_us + 1 }, 2), incidentEntry(b, 2)));
    expect(live.closing.size).toBe(0);
    expect(clock.pending).toBe(0);
    expect(fetch.calls[1].signal.aborted).toBe(true);
    expect(live.status).toEqual({ kind: 'loaded' });
  });

  it('hands out a new closing map when closing changes, and the same one otherwise', async () => {
    const { live, fetch } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a), incidentEntry(b)]);
    live.setMirror(mirror.state);
    const none = live.closing;
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: a.id }]));
    const closing = live.closing;
    expect(closing).not.toBe(none);
    expect([...closing.keys()]).toEqual([a.id]);
    live.setMirror(mirror.upsert(incidentEntry({ ...b, classes: [1] }, 2)));
    expect(live.closing).toBe(closing);
    fetch.ok(0, { ...a, end_us: a.start_us + 1 });
    await flush();
    expect(live.closing).not.toBe(closing);
    expect(live.closing.size).toBe(0);
    expect([...closing.keys()]).toEqual([a.id]);
  });

  it('keeps at most two requests out', async () => {
    const { live, fetch } = setup();
    const items = [0, 1, 2].map((n) => openIncident({ id: nextId(), start_us: T0 + n }));
    const mirror = new FakeMirror(items.map((item) => incidentEntry(item)));
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([]));
    expect(fetch.open).toHaveLength(2);
    fetch.ok(0, { ...items[0], end_us: T0 + 9 });
    await flush();
    expect(fetch.open).toHaveLength(2);
    expect(fetch.calls.map((call) => call.query)).toEqual(items.map((item) => item.id));
  });

  it('says rebuilt after a reset and its new snapshot, and after signing in again', () => {
    const { live, changes } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.reset([incidentEntry(a), incidentEntry(b)]));
    expect(changes[1]).toMatchObject({ rebuilt: true, opened: [b], closing: [] });
    // A new sign-in: the session publishes the new snapshot only, with the same reset count.
    live.reconnected();
    live.setMirror(mirror.snapshot([incidentEntry(a), incidentEntry(b)]));
    expect(changes[2]).toMatchObject({ rebuilt: true, opened: [], updated: [], closing: [] });
    // A mirror without a cursor (signed out, between snapshots) is not read, and marks the gap.
    live.setMirror({ ...mirror.state, cursor: null, kinds: new Map() });
    expect(changes).toHaveLength(3);
    expect(live.open.size).toBe(2);
    live.setMirror(mirror.snapshot([incidentEntry(a), incidentEntry(b)]));
    expect(changes[3]).toMatchObject({ rebuilt: true });
  });

  it('is not known from a reset that discards the mirror until the next snapshot, and stays known through one that keeps it', () => {
    const { live, changes, calls } = setup();
    const a = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a)]);
    live.setMirror(mirror.state);
    expect(live.known).toBe(true);
    const told = calls.mock.calls.length;
    mirror.data.reset('cursor_expired');
    live.setMirror(mirror.state);
    expect(live.known).toBe(true);
    expect(calls.mock.calls.length).toBe(told);
    live.setMirror(mirror.snapshot([incidentEntry(a)]));
    // A new generation: the entries are gone; `open` keeps what it had, but says it is not known, and tells its subscribers.
    mirror.data.reset('generation_changed');
    live.setMirror(mirror.state);
    expect(live.known).toBe(false);
    expect(live.open.size).toBe(1);
    const watched = changes.length;
    const notified = calls.mock.calls.length;
    live.setMirror(mirror.snapshot([incidentEntry(a)]));
    expect(live.known).toBe(true);
    expect(changes.length).toBe(watched + 1);
    expect(changes.at(-1)).toMatchObject({ rebuilt: true, opened: [], closing: [] });
    expect(calls.mock.calls.length).toBe(notified + 1);
  });

  it('is not known from a reset that discards the mirror even when it held no incidents, and tells its subscribers', () => {
    const { live, calls } = setup();
    const mirror = new FakeMirror([{ id: CAM1, version: 1, resource: { kind: 'catalog', data: { name: 'Gate', enabled: true, retired: false } } }]);
    live.setMirror(mirror.state);
    expect(live.known).toBe(true);
    const notified = calls.mock.calls.length;
    mirror.data.reset('permissions_changed');
    live.setMirror(mirror.state);
    expect(live.known).toBe(false);
    expect(calls.mock.calls.length).toBe(notified + 1);
    live.setMirror(mirror.snapshot([]));
    expect(live.known).toBe(true);
  });

  it('passes a final row found in the mirror itself on without a request', () => {
    const { live, fetch, changes } = setup();
    const item = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    const final = incident({ ...item, end_us: item.start_us + 1 });
    live.setMirror(mirror.upsert(incidentEntry(final, 2)));
    expect(changes[1]).toMatchObject({ ended: [final], closing: [] });
    expect(fetch.calls).toHaveLength(0);
    expect(live.open.size).toBe(0);
  });

  it('passes on the final row of an incident that ends without ever being open, as plain motion is published', () => {
    const { live, fetch, changes, calls } = setup();
    // With no incident open, the mirror holds no incident kind before or after the event.
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const motion = incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0, end_us: T0 + 9_000_000 });
    const state = mirror.end(motion, 1);
    expect(state.kinds.get('incident')).toBeUndefined();
    live.setMirror(state);
    expect(changes.at(-1)).toMatchObject({ opened: [], closing: [], ended: [motion] });
    expect(live.recentlyEnded(motion.id)).toEqual(motion);
    expect(fetch.calls).toHaveLength(0);
    expect(live.open.size).toBe(0);
    const told = calls.mock.calls.length;
    // The same state again (a duplicate event republishes it) passes nothing on twice.
    live.setMirror(state);
    expect(calls).toHaveBeenCalledTimes(told);
  });

  it('takes an event’s passed rows once, through a duplicate frame and a phase change, whatever the ended cache holds', async () => {
    const { live, fetch, changes } = setup();
    const open = openIncident({ id: nextId(), start_us: T0 });
    const mirror = new FakeMirror([incidentEntry(open)]);
    live.setMirror(mirror.state);
    // The open incident ends: its final row is asked for, and the answer is held back.
    live.setMirror(mirror.end({ ...open, end_us: T0 + 20_000_000 }, 2));
    expect(fetch.calls).toHaveLength(1);
    // One legal event of 256 terminal-only rows, enough to fill the ended cache.
    const motion = Array.from({ length: RECENT_ENDED }, (_, i) =>
      incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0 + i, end_us: T0 + i + 9_000_000 }));
    const state = mirror.transaction(motion.flatMap((item) => [
      { op: 'upsert' as const, entry: incidentEntry(item, 1) },
      { op: 'remove' as const, kind: 'incident', id: item.id },
    ]));
    live.setMirror(state);
    const ended = () => changes.flatMap((change) => change.ended.map((item) => item.id));
    expect(ended()).toEqual(motion.map((item) => item.id));
    // The held answer lands and evicts the first motion row from the cache of 256.
    fetch.ok(0, { ...open, end_us: T0 + 20_000_000 });
    await flush();
    expect(live.recentlyEnded(motion[0].id)).toBeUndefined();
    const before = ended().length;
    // The same event again, as a duplicate frame republishes it, and with another socket phase.
    live.setMirror(state);
    live.setMirror({ ...state, phase: 'retrying' });
    live.setMirror({ ...state, phase: 'connected' });
    expect(ended()).toHaveLength(before);
    // The next event's rows are taken.
    const next = incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0, end_us: T0 + 9_000_000 });
    live.setMirror(mirror.end(next, 1));
    expect(ended().at(-1)).toBe(next.id);
  });

  it('takes the passed rows of another transaction at the same revision after the mirror rewinds', () => {
    const { live, changes } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const generation = mirror.state.cursor!.generation;
    const after = mirror.state.cursor!.after;
    const ended = () => changes.flatMap((change) => change.ended.map((item) => item.id));
    const first = incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0, end_us: T0 + 9_000_000 });
    const firstState = mirror.end(first, 1);
    live.setMirror(firstState);
    expect(ended()).toEqual([first.id]);
    // The server is behind the client's cursor (cursor_ahead): the mirror resets, keeping its entries, and is taken
    // again from a snapshot at the earlier revision. Another transaction then comes at the revision already seen.
    mirror.data.reset('cursor_ahead');
    live.setMirror(mirror.state);
    mirror.data.replace({ generation, after }, []);
    live.setMirror(mirror.state);
    const second = incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0 + 1, end_us: T0 + 9_000_001 });
    const secondState = mirror.end(second, 1);
    expect(secondState.cursor).toEqual(firstState.cursor);
    live.setMirror(secondState);
    expect(ended()).toEqual([first.id, second.id]);
    // Delivered again, it is taken once.
    live.setMirror(secondState);
    live.setMirror({ ...secondState, phase: 'retrying' });
    expect(ended()).toEqual([first.id, second.id]);
  });

  it('leaves the end of an incident that was open to its request, though the mirror passes its final row on', () => {
    const { live, fetch, changes } = setup();
    const item = openIncident({ id: nextId(), start_us: T0 });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.end({ ...item, end_us: T0 + 20_000_000 }, 2));
    expect(changes.at(-1)).toMatchObject({ closing: [item], ended: [] });
    expect(fetch.calls.map((call) => call.query)).toEqual([item.id]);
  });
});

describe('LiveIncidents remembering final rows', () => {
  it(`remembers the last ${RECENT_ENDED} final rows and lets the oldest go`, () => {
    const { live } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const ended = Array.from({ length: RECENT_ENDED + 1 }, (_, i) => incident({ id: nextId(), start_us: T0 + i, end_us: T0 + i + 1 }));
    live.setMirror(mirror.upsert(...ended.map((item) => incidentEntry(item))));
    expect(live.recentlyEnded(ended[0].id)).toBeUndefined();
    expect(live.recentlyEnded(ended[1].id)).toEqual(ended[1]);
    expect(live.recentlyEnded(ended[RECENT_ENDED].id)).toEqual(ended[RECENT_ENDED]);
  });
});

describe('LiveIncidents without analysis.v1', () => {
  it('reads nothing and asks nothing while the capability is absent', () => {
    const { live, fetch, calls } = setup(INFO_WITHOUT_ANALYSIS);
    expect(live.status).toEqual({ kind: 'unavailable' });
    expect(live.isAvailable).toBe(false);
    const item = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([]));
    expect(live.open.size).toBe(0);
    expect(fetch.calls).toHaveLength(0);
    expect(calls).not.toHaveBeenCalled();
  });

  it('becomes unavailable when the capability goes away mid-run, and takes the mirror again when it returns', async () => {
    const { live, fetch, changes } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a), incidentEntry(b)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: b.id }]));
    const out = fetch.calls[0];
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(live.status).toEqual({ kind: 'unavailable' });
    expect(out.signal.aborted).toBe(true);
    expect(live.open.size).toBe(0);
    expect(live.closing.size).toBe(0);
    expect(changes.at(-1)).toMatchObject({ availability: true });
    // A late reply for the aborted request changes nothing.
    out.resolve({ ok: true, value: { ...b, end_us: b.start_us + 1 }, headers: new Headers(), status: 200 });
    await flush();
    expect(changes).toHaveLength(3);
    live.setMirror(mirror.upsert(incidentEntry({ ...a, classes: [3] }, 2)));
    expect(changes).toHaveLength(3);
    live.setInfo(INFO);
    expect(live.status).toEqual({ kind: 'loaded' });
    expect(changes.at(-1)).toMatchObject({ availability: true, opened: [{ ...a, classes: [3] }] });
  });

  it('notifies nothing when /info is read again unchanged', () => {
    const { live, calls } = setup();
    live.setInfo({ ...INFO });
    expect(calls).not.toHaveBeenCalled();
  });
});

describe('LiveIncidents stopping and disposing', () => {
  it('stops on 401', async () => {
    const { live, fetch } = setup();
    const item = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(item)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([]));
    fetch.fail(0, 401);
    await flush();
    expect(live.status).toEqual({ kind: 'stopped', reason: 'unauthenticated' });
  });

  it('leaves no request, timer or listener behind', async () => {
    const { live, fetch, clock, calls, changes } = setup();
    const a = openIncident({ id: nextId() });
    const b = openIncident({ id: nextId() });
    const mirror = new FakeMirror([incidentEntry(a), incidentEntry(b)]);
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([]));
    fetch.network(0);
    await flush();
    expect(clock.pending).toBe(1);
    const seen = calls.mock.calls.length;
    live.dispose();
    expect(clock.pending).toBe(0);
    expect(fetch.calls[1].signal.aborted).toBe(true);
    expect(fetch.open).toHaveLength(0);
    live.setMirror(mirror.snapshot([incidentEntry(a)]));
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    fetch.ok(1, { ...b, end_us: b.start_us + 1 });
    await flush();
    expect(calls).toHaveBeenCalledTimes(seen);
    expect(changes).toHaveLength(2);
    expect(live.subscribe(() => {})).toBeTypeOf('function');
  });
});

describe('cameras that leave the catalog', () => {
  it('tells the watchers once which cameras just left, and keeps the whole set', () => {
    const { live, changes } = setup();
    live.setGoneCameras(new Set(['cam-1']));
    expect(changes.map((change) => change.gone)).toEqual([['cam-1']]);
    live.setGoneCameras(new Set(['cam-1', 'cam-2']));
    expect(changes.map((change) => change.gone)).toEqual([['cam-1'], ['cam-2']]);
    expect(live.goneCameras).toEqual(new Set(['cam-1', 'cam-2']));
    // One back in the catalog says nothing to the watchers; it is simply no longer in the set.
    live.setGoneCameras(new Set(['cam-2']));
    expect(changes).toHaveLength(2);
    expect(live.goneCameras).toEqual(new Set(['cam-2']));
  });
});
