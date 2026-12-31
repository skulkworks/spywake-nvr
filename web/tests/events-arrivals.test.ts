import { describe, expect, it, vi } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import { Arrivals, MAX_ARRIVALS } from '../src/ui/events/arrivals';
import type { IncidentFilter } from '../src/ui/events/filter';
import { LiveIncidents } from '../src/ui/events/live';
import {
  CAM1,
  CAM2,
  FakeClock,
  FakeFetch,
  FakeMirror,
  flush,
  INFO,
  INFO_WITHOUT_ANALYSIS,
  incident,
  incidentEntry,
  nextId,
  openIncident,
} from './events-fakes';

const T0 = 1_800_000_000_000_000;

function setup(filter?: IncidentFilter) {
  const clock = new FakeClock();
  const single = new FakeFetch<string, IncidentItem>('IncidentItem');
  const live = new LiveIncidents({ info: INFO, fetchIncident: single.fetch, clock, random: () => 0 });
  const before = openIncident({ id: nextId(), start_us: T0 });
  const mirror = new FakeMirror([incidentEntry(before)]);
  live.setMirror(mirror.state);
  const arrivals = new Arrivals({ live, filter });
  const calls = vi.fn();
  arrivals.subscribe(calls);
  return { clock, single, live, mirror, arrivals, calls, before };
}

const opened = (change: Partial<IncidentItem> = {}) => openIncident({ id: nextId(), start_us: T0 + 1_000_000, ...change });

describe('Arrivals', () => {
  it('counts nothing before a mark', () => {
    const { live, mirror, arrivals, calls } = setup();
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    expect(arrivals.marked).toBe(false);
    expect(arrivals.count).toBe(0);
    expect(calls).not.toHaveBeenCalled();
  });

  it('counts what opens after the mark, per camera and overall, newest first, and not what was open at it', () => {
    const { live, mirror, arrivals, calls, before } = setup();
    arrivals.mark();
    expect(calls).not.toHaveBeenCalled();
    const a = opened({ start_us: T0 + 1 });
    const b = opened({ start_us: T0 + 2, camera_id: CAM2 });
    live.setMirror(mirror.upsert(incidentEntry(a)));
    live.setMirror(mirror.upsert(incidentEntry(b)));
    expect(arrivals.count).toBe(2);
    expect(arrivals.countFor(CAM1)).toBe(1);
    expect(arrivals.countFor(CAM2)).toBe(1);
    expect(arrivals.items).toEqual([b, a]);
    expect(calls).toHaveBeenCalledTimes(2);
    // An update of the incident open at the mark changes nothing and notifies nobody.
    live.setMirror(mirror.upsert(incidentEntry({ ...before, classes: [1, 3] }, 2)));
    expect(arrivals.count).toBe(2);
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it('keeps an arrival that ended, with its final row, and lets one the server dropped go', async () => {
    const { live, mirror, arrivals, single } = setup();
    arrivals.mark();
    const a = opened();
    const b = opened();
    live.setMirror(mirror.upsert(incidentEntry(a), incidentEntry(b)));
    const final = { ...a, end_us: a.start_us + 9_000_000 };
    live.setMirror(mirror.end(final, 2));
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: b.id }]));
    single.ok(0, final);
    single.fail(1, 404);
    await flush();
    expect(arrivals.items).toEqual([final]);
    expect(arrivals.count).toBe(1);
  });

  it('counts a final row it sees first as an arrival, once, and not the close of one it already counted or that was open at the mark', async () => {
    const { live, mirror, arrivals, calls, single, before } = setup();
    // Plain motion is published once, already ended: before the mark it is not counted.
    const motion = (change: Partial<IncidentItem> = {}) =>
      incident({ id: nextId(), kind: 'motion', classes: [], start_us: T0 + 1_000_000, end_us: T0 + 9_000_000, ...change });
    const passed = (item: IncidentItem) => mirror.transaction([
      { op: 'upsert', entry: incidentEntry(item, 1) },
      { op: 'remove', kind: 'incident', id: item.id },
    ]);
    live.setMirror(passed(motion()));
    arrivals.mark();
    expect(arrivals.count).toBe(0);
    const m = motion({ camera_id: CAM2 });
    const state = passed(m);
    live.setMirror(state);
    expect(arrivals.count).toBe(1);
    expect(arrivals.countFor(CAM2)).toBe(1);
    expect(arrivals.items).toEqual([m]);
    expect(calls).toHaveBeenCalledTimes(1);
    // The same event again, as a duplicate frame or another socket phase delivers it, is not a second arrival.
    live.setMirror(state);
    live.setMirror({ ...state, phase: 'retrying' });
    expect(arrivals.count).toBe(1);
    // One that a look again found in the kept video of a day that has been is no arrival.
    live.setMirror(passed(incident({ id: nextId(), start_us: T0 + 2_000_000, end_us: T0 + 9_000_000, found_later: { at_us: T0 + 1e12, model: 'm@1' } })));
    expect(arrivals.count).toBe(1);
    // An object incident that arrived open, then closed: one arrival, with its final row.
    const a = opened({ start_us: T0 + 2_000_000 });
    live.setMirror(mirror.upsert(incidentEntry(a)));
    expect(arrivals.count).toBe(2);
    const final = { ...a, end_us: a.start_us + 9_000_000 };
    live.setMirror(mirror.end(final, 2));
    // The close of the incident open at the mark, fetched as its row leaves the mirror, is not an arrival.
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: before.id }]));
    single.ok(0, final);
    single.ok(1, { ...before, end_us: T0 + 5_000_000 });
    await flush();
    expect(arrivals.count).toBe(2);
    expect(arrivals.items).toEqual([final, m]);
  });

  it('does not count an object already closing at the mark: its final read held, then the mark, then the reply', async () => {
    const { live, mirror, arrivals, single, before, calls } = setup();
    // The incident open before the mark leaves the mirror: it has ended, and its final row is asked for and held.
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: before.id }]));
    expect(live.closing.has(before.id)).toBe(true);
    expect(single.calls.length).toBe(1);
    arrivals.mark();
    single.ok(0, { ...before, end_us: before.start_us + 5_000_000 });
    await flush();
    expect(live.closing.has(before.id)).toBe(false);
    expect(arrivals.count).toBe(0);
    expect(arrivals.items).toEqual([]);
    expect(calls).not.toHaveBeenCalled();
  });

  it('does not count the final row of an arrival let go past the limit a second time', () => {
    const { live, mirror, arrivals } = setup();
    arrivals.mark();
    const many = Array.from({ length: MAX_ARRIVALS + 1 }, (_, i) => opened({ start_us: T0 + i }));
    live.setMirror(mirror.upsert(...many.map((item) => incidentEntry(item))));
    expect(arrivals.count).toBe(MAX_ARRIVALS + 1);
    live.setMirror(mirror.end({ ...many[0], end_us: T0 + 9_000_000 }, 2));
    expect(arrivals.count).toBe(MAX_ARRIVALS + 1);
  });

  it('applies its filter with the latest row: an arrival counts once a class makes it match', () => {
    const { live, mirror, arrivals, calls } = setup({ cameras: [CAM1], classes: [3] });
    arrivals.mark();
    const a = opened({ classes: [1] });
    live.setMirror(mirror.upsert(incidentEntry(a)));
    expect(arrivals.count).toBe(0);
    expect(calls).not.toHaveBeenCalled();
    live.setMirror(mirror.upsert(incidentEntry({ ...a, classes: [1, 305] }, 2)));
    expect(arrivals.count).toBe(1);
    live.setMirror(mirror.upsert(incidentEntry(opened({ camera_id: CAM2, classes: [3] }))));
    expect(arrivals.count).toBe(1);
    arrivals.setFilter({ classes: [3] });
    expect(arrivals.count).toBe(2);
    arrivals.setFilter({ classes: [3] });
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it('counts what it first sees after a reset, then starts again at the next mark and stops on clear', () => {
    const { live, mirror, arrivals, calls, before } = setup();
    arrivals.mark();
    const a = opened();
    live.setMirror(mirror.reset([incidentEntry(before), incidentEntry(a)]));
    expect(arrivals.items).toEqual([a]);
    arrivals.mark();
    expect(arrivals.count).toBe(0);
    live.setMirror(mirror.upsert(incidentEntry({ ...a, classes: [3] }, 2)));
    expect(arrivals.count).toBe(0);
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    expect(arrivals.count).toBe(1);
    arrivals.clear();
    expect(arrivals.count).toBe(0);
    expect(arrivals.marked).toBe(false);
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    expect(arrivals.count).toBe(0);
    expect(calls).toHaveBeenCalledTimes(4);
  });

  it(`keeps the newest ${MAX_ARRIVALS} and still counts the rest`, () => {
    const { live, mirror, arrivals } = setup();
    arrivals.mark();
    const many = Array.from({ length: MAX_ARRIVALS + 5 }, (_, i) => opened({ start_us: T0 + i }));
    live.setMirror(mirror.upsert(...many.map((item) => incidentEntry(item))));
    expect(arrivals.count).toBe(MAX_ARRIVALS + 5);
    expect(arrivals.items).toHaveLength(MAX_ARRIVALS);
    expect(arrivals.items[0]).toEqual(many.at(-1));
    expect(arrivals.items.at(-1)).toEqual(many[5]);
  });

  it('counts what was let go per camera too, notifies when only the count changed, and a filter change starts the let-go count again', () => {
    const { live, mirror, arrivals, calls } = setup({ classes: [1] });
    arrivals.mark();
    const people = Array.from({ length: 5 }, (_, i) => opened({ start_us: T0 + i, classes: [1] }));
    const animals = Array.from({ length: MAX_ARRIVALS }, (_, i) => opened({ start_us: T0 + 10 + i, classes: [3], camera_id: CAM2 }));
    live.setMirror(mirror.upsert(...[...people, ...animals].map((item) => incidentEntry(item))));
    expect(arrivals.items).toEqual([]);
    expect(arrivals.count).toBe(5);
    expect(arrivals.countFor(CAM1)).toBe(5);
    expect(arrivals.countFor(CAM2)).toBe(0);
    expect(calls).toHaveBeenCalledTimes(1);
    // The let-go arrivals were counted under the old filter: a new filter counts only what is kept.
    arrivals.setFilter({ classes: [2] });
    expect(arrivals.count).toBe(0);
    expect(arrivals.countFor(CAM1)).toBe(0);
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it('notifies nobody when analysis.v1 goes away while no arrival passes the filter', () => {
    const { live, mirror, arrivals, calls } = setup({ classes: [1] });
    arrivals.mark();
    live.setMirror(mirror.upsert(incidentEntry(opened({ classes: [3] }))));
    expect(arrivals.count).toBe(0);
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(calls).not.toHaveBeenCalled();
  });

  it('counts nothing while analysis.v1 is absent, and lets its arrivals go when it disappears', () => {
    const { live, mirror, arrivals, calls } = setup();
    arrivals.mark();
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    expect(arrivals.count).toBe(1);
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(arrivals.count).toBe(0);
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    expect(arrivals.count).toBe(0);
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it('hears nothing after dispose', () => {
    const { live, mirror, arrivals, calls } = setup();
    arrivals.mark();
    arrivals.dispose();
    live.setMirror(mirror.upsert(incidentEntry(opened())));
    arrivals.mark();
    expect(arrivals.count).toBe(0);
    expect(calls).not.toHaveBeenCalled();
  });
});
