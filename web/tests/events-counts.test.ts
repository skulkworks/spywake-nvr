import { describe, expect, it, vi } from 'vitest';
import activityFixture from '../../crates/sw-api/fixtures/activity.json';
import activityDaysFixture from '../../crates/sw-api/fixtures/activity-days.json';
import type { Activity, ActivityDay, ActivityDays, ActivityDaysQuery, ActivityQuery, IncidentItem } from '../src/lib/sw/api';
import {
  ActivityBuckets,
  COUNTS_REFRESH_MS,
  DayCounts,
  MAX_ACTIVITY_DAYS,
  MAX_COUNT_FILTERS,
  withoutCameras,
  type ActivityBucketsQuery,
} from '../src/ui/events/counts';
import { daysEndingWith } from '../src/ui/events/history';
import { LiveIncidents } from '../src/ui/events/live';
import { localDaySpan } from '../src/ui/timeline/days';
import { localDateTimeToUtcUs, type LocalDayKey } from '../src/ui/timeline/timezone';
import {
  CAM1,
  CAM2,
  CAM3,
  FakeClock,
  FakeFetch,
  FakeMirror,
  flush,
  INFO,
  INFO_WITHOUT_ANALYSIS,
  incidentEntry,
  nextId,
  openIncident,
} from './events-fakes';

const TZ = INFO.timezone;
const TODAY = '2026-11-12';
const STRIP = daysEndingWith(TODAY, 30);

function at(dayKey: LocalDayKey, hour: number, minute = 0): number {
  const [year, month, day] = dayKey.split('-').map(Number);
  return localDateTimeToUtcUs({ year, month, day }, hour, minute, 0, TZ);
}

function countsFor(days: readonly LocalDayKey[], count = 1): ActivityDays {
  const out: ActivityDay[] = [...days].sort().map((date) => {
    const span = localDaySpan(date, TZ);
    return { ...activityDaysFixture.days[0], date, start_us: span.startUs, end_us: span.endUs, count, by_camera: { [CAM1]: count } };
  });
  return { tz: TZ, days: out };
}

function setup(info = INFO) {
  const clock = new FakeClock();
  const single = new FakeFetch<string, IncidentItem>('IncidentItem');
  const live = new LiveIncidents({ info, fetchIncident: single.fetch, clock, random: () => 0 });
  const mirror = new FakeMirror();
  live.setMirror(mirror.state);
  return { clock, single, live, mirror };
}

function daySetup(info = INFO) {
  const env = setup(info);
  const fetch = new FakeFetch<ActivityDaysQuery, ActivityDays>('ActivityDays');
  const counts = new DayCounts({ live: env.live, fetchDays: fetch.fetch, clock: env.clock, random: () => 0 });
  const calls = vi.fn();
  counts.subscribe(calls);
  return { ...env, fetch, counts, calls };
}

describe('DayCounts', () => {
  it('asks for the strip’s 30 days in one request with the list’s filters in the server’s zone', async () => {
    const { fetch, counts, calls } = daySetup();
    counts.setQuery({ filter: { cameras: [CAM1], classes: [3] }, days: STRIP });
    expect(fetch.calls.map((call) => call.query)).toEqual([
      { cameras: CAM1, classes: '3', from: '2026-10-14', to: TODAY, tz: TZ },
    ]);
    const reply = countsFor(STRIP, 2);
    fetch.ok(0, reply);
    await flush();
    expect(counts.days.size).toBe(30);
    expect(counts.days.get(TODAY)).toEqual(reply.days[29]);
    // 1 November 2026 is the 25-hour day.
    expect(counts.days.get('2026-11-01')!.end_us - counts.days.get('2026-11-01')!.start_us).toBe(25 * 3_600_000_000);
    expect(counts.status).toEqual({ kind: 'loaded' });
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it('takes the fixture reply', async () => {
    const { fetch, counts } = daySetup();
    counts.setQuery({ filter: {}, days: ['2026-11-01'] });
    expect(fetch.calls[0].query).toEqual({ from: '2026-11-01', to: '2026-11-01', tz: TZ });
    fetch.ok(0, activityDaysFixture as ActivityDays);
    await flush();
    expect(counts.days.get('2026-11-01')).toEqual(activityDaysFixture.days[0]);
  });

  it('asks for separate days in runs, newest first, at most 62 days a request and two out', async () => {
    const { fetch, counts } = daySetup();
    const days = [...daysEndingWith('2026-11-12', 2), ...daysEndingWith('2026-11-05', 1), ...daysEndingWith('2026-10-20', 70)];
    counts.setQuery({ filter: {}, days });
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([
      ['2026-11-11', '2026-11-12'], ['2026-11-05', '2026-11-05'],
    ]);
    fetch.ok(0, countsFor(['2026-11-11', '2026-11-12']));
    await flush();
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([
      ['2026-11-05', '2026-11-05'], ['2026-10-13', '2026-10-20'],
    ]);
    fetch.ok(1, countsFor(['2026-11-05']));
    await flush();
    // 70 days in a row: the newest 8, then the 62 before them.
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([
      ['2026-10-13', '2026-10-20'], ['2026-08-12', '2026-10-12'],
    ]);
  });

  it('keeps counts per filter, so the checklist and a filter seen before cost nothing again', async () => {
    const { fetch, counts } = daySetup();
    counts.setQuery({ filter: { classes: [3] }, days: STRIP });
    fetch.ok(0, countsFor(STRIP));
    await flush();
    counts.setQuery({ filter: { classes: [1] }, days: STRIP });
    expect(fetch.calls[1].query).toMatchObject({ classes: '1' });
    counts.setQuery({ filter: { classes: [3] }, days: STRIP.slice(0, 7) });
    expect(fetch.calls[1].signal.aborted).toBe(true);
    expect(counts.days.size).toBe(7);
    expect(fetch.calls).toHaveLength(2);
  });

  it('asks today again after the mirror shows a change on it, at most every 15 s, and never on a quiet day', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: STRIP });
    fetch.ok(0, countsFor(STRIP));
    await flush();
    clock.advance(60_000);
    expect(fetch.calls).toHaveLength(1);
    const a = openIncident({ id: nextId(), start_us: at(TODAY, 9) });
    live.setMirror(mirror.upsert(incidentEntry(a)));
    // An incident on another camera does not concern this filter.
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM2, start_us: at(STRIP[3], 9) }))));
    clock.advance(0);
    expect(fetch.calls.map((call) => [call.query.from, call.query.to])).toEqual([['2026-10-14', TODAY], [TODAY, TODAY]]);
    expect(counts.days.get(TODAY)!.count).toBe(1);
    fetch.ok(1, countsFor([TODAY], 2));
    await flush();
    expect(counts.days.get(TODAY)!.count).toBe(2);
    live.setMirror(mirror.upsert(incidentEntry({ ...a, classes: [1, 3] }, 2)));
    clock.advance(COUNTS_REFRESH_MS - 1);
    expect(fetch.calls).toHaveLength(2);
    clock.advance(1);
    expect(fetch.calls).toHaveLength(3);
  });

  it('asks nothing for a query with no days, a change on the mirror included (the closed checklist)', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY]));
    await flush();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: [] });
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(60_000);
    expect(fetch.calls).toHaveLength(1);
    expect(counts.days.size).toBe(0);
  });

  it('asks the whole range again after a reset and drops other filters', async () => {
    const { fetch, counts, live, mirror } = daySetup();
    counts.setQuery({ filter: { classes: [1] }, days: STRIP });
    fetch.ok(0, countsFor(STRIP));
    await flush();
    counts.setQuery({ filter: {}, days: STRIP });
    fetch.ok(1, countsFor(STRIP));
    await flush();
    live.setMirror(mirror.reset([]));
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([['2026-10-14', TODAY]]);
    expect(counts.days.size).toBe(30);
    fetch.ok(2, countsFor(STRIP, 5));
    await flush();
    counts.setQuery({ filter: { classes: [1] }, days: STRIP });
    expect(fetch.open).toHaveLength(1);
  });

  it('keeps a day stale until its refresh succeeds: a 503 on the refresh retries and then updates the count', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY], 1));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(0);
    fetch.fail(1, 503);
    await flush();
    expect(counts.status).toEqual({ kind: 'failed', message: 'HTTP 503', heldUntil: null });
    clock.advance(10_000);
    expect(fetch.open).toHaveLength(1);
    fetch.ok(2, countsFor([TODAY], 2));
    await flush();
    expect(counts.days.get(TODAY)!.count).toBe(2);
    expect(counts.status).toEqual({ kind: 'loaded' });
  });

  it('asks once more after a refresh when the mirror changed the day while it was out', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY], 1));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(0);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 10) }))));
    clock.advance(COUNTS_REFRESH_MS);
    expect(fetch.calls).toHaveLength(2);
    fetch.ok(1, countsFor([TODAY], 2));
    await flush();
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([[TODAY, TODAY]]);
    fetch.ok(2, countsFor([TODAY], 3));
    await flush();
    expect(counts.days.get(TODAY)!.count).toBe(3);
    expect(fetch.calls).toHaveLength(3);
  });

  it('refreshes a stale day after a query change cancelled its refresh and the screen switched back', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY], 1));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(0);
    counts.setQuery({ filter: { classes: [1] }, days: [TODAY] });
    expect(fetch.calls[1].signal.aborted).toBe(true);
    fetch.ok(2, countsFor([TODAY], 0));
    await flush();
    counts.setQuery({ filter: {}, days: [TODAY] });
    expect(fetch.open.map((call) => [call.query.classes, call.query.from])).toEqual([[undefined, TODAY]]);
  });

  it('marks a day stale in every cached filter the incident’s camera belongs to, not only the shown one', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY]));
    await flush();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: [TODAY] });
    fetch.ok(1, countsFor([TODAY]));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM2, start_us: at(TODAY, 9) }))));
    clock.advance(20_000);
    expect(fetch.calls).toHaveLength(2);
    counts.setQuery({ filter: {}, days: [TODAY] });
    expect(fetch.open.map((call) => [call.query.cameras, call.query.from])).toEqual([[undefined, TODAY]]);
  });

  it('asks again when the mirror changed a day while its first request was out', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(0);
    fetch.ok(0, countsFor([TODAY], 0));
    await flush();
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([[TODAY, TODAY]]);
  });

  it(`keeps the last ${MAX_COUNT_FILTERS} filters and asks again for one let go`, async () => {
    const { fetch, counts } = daySetup();
    const filters = Array.from({ length: MAX_COUNT_FILTERS + 1 }, (_, i) => ({ cameras: [`camera-${i}`] }));
    for (const [i, filter] of filters.entries()) {
      counts.setQuery({ filter, days: [TODAY] });
      fetch.ok(i, countsFor([TODAY]));
      await flush();
    }
    expect(fetch.calls).toHaveLength(MAX_COUNT_FILTERS + 1);
    counts.setQuery({ filter: filters[1], days: [TODAY] });
    expect(fetch.calls).toHaveLength(MAX_COUNT_FILTERS + 1);
    counts.setQuery({ filter: filters[0], days: [TODAY] });
    expect(fetch.open.map((call) => call.query.cameras)).toEqual(['camera-0']);
  });

  it('marks the days of a refused request failed, retries others with backoff, stops on 404', async () => {
    const { fetch, counts, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY, '2026-11-01'] });
    fetch.fail(0, 422);
    fetch.fail(1, 503);
    await flush();
    expect(counts.failedDays).toEqual(new Set([TODAY]));
    expect(counts.status).toEqual({ kind: 'failed', message: 'HTTP 503', heldUntil: null });
    expect(clock.delays).toEqual([125]);
    clock.advance(125);
    fetch.fail(2, 404);
    await flush();
    expect(counts.status).toEqual({ kind: 'stopped', reason: 'not_found' });
  });

  it('asks once when analysis.v1 returns with an incident open, not again for the incident', async () => {
    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: [TODAY] });
    fetch.ok(0, countsFor([TODAY]));
    await flush();
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    live.setInfo(INFO);
    clock.advance(0);
    expect(fetch.open).toHaveLength(1);
    fetch.ok(1, countsFor([TODAY]));
    await flush();
    clock.advance(COUNTS_REFRESH_MS);
    expect(fetch.calls).toHaveLength(2);
  });

  it('asks again after a mirror reset when a 404 stopped it', async () => {
    const { fetch, counts, live, mirror } = daySetup();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: [TODAY] });
    fetch.fail(0, 404);
    await flush();
    expect(counts.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    live.setMirror(mirror.reset([], 'permissions_changed'));
    expect(counts.status).toEqual({ kind: 'loading' });
    expect(fetch.open.map((call) => [call.query.cameras, call.query.from])).toEqual([[CAM1, TODAY]]);
  });

  it('asks nothing without analysis.v1, and stops asking when it goes away', async () => {
    const off = daySetup(INFO_WITHOUT_ANALYSIS);
    off.counts.setQuery({ filter: {}, days: STRIP });
    expect(off.fetch.calls).toHaveLength(0);
    expect(off.counts.status).toEqual({ kind: 'unavailable' });

    const { fetch, counts, live, mirror, clock } = daySetup();
    counts.setQuery({ filter: {}, days: STRIP });
    fetch.ok(0, countsFor(STRIP));
    await flush();
    clock.advance(COUNTS_REFRESH_MS);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 10) }))));
    expect(clock.pending).toBe(1);
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(counts.status).toEqual({ kind: 'unavailable' });
    expect(clock.pending).toBe(0);
    expect(counts.days.size).toBe(30);
    live.setInfo(INFO);
    expect(fetch.open.map((call) => [call.query.from, call.query.to])).toEqual([['2026-10-14', TODAY]]);
  });

  it('leaves no request, timer or listener behind after dispose', async () => {
    const { fetch, counts, live, mirror, clock, calls } = daySetup();
    counts.setQuery({ filter: {}, days: STRIP });
    fetch.ok(0, countsFor(STRIP));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    clock.advance(0);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 10) }))));
    expect(clock.pending).toBe(1);
    const seen = calls.mock.calls.length;
    counts.dispose();
    expect(clock.pending).toBe(0);
    expect(fetch.open).toHaveLength(0);
    live.setMirror(mirror.reset([]));
    counts.setQuery({ filter: { classes: [1] }, days: STRIP });
    await flush();
    expect(calls).toHaveBeenCalledTimes(seen);
  });
});

function bucketsReply(query: ActivityQuery, filled: Record<number, number> = {}): Activity {
  const n = Math.ceil((query.end_us - query.start_us) / query.resolution_us);
  const [busy, empty] = (activityFixture as Activity).cameras[0].buckets;
  return {
    start_us: query.start_us,
    resolution_us: query.resolution_us,
    cameras: query.cameras!.split(',').map((camera_id) => ({
      camera_id,
      buckets: Array.from({ length: n }, (_, i) => (filled[i] ? { ...busy, count: filled[i] } : empty)),
    })),
  };
}

function bucketSetup(info = INFO) {
  const env = setup(info);
  const fetch = new FakeFetch<ActivityQuery, Activity>('Activity');
  const buckets = new ActivityBuckets({ live: env.live, fetchActivity: fetch.fetch, clock: env.clock, random: () => 0 });
  const calls = vi.fn();
  buckets.subscribe(calls);
  const answer = (index: number, filled?: Record<number, number>) =>
    fetch.ok(index, bucketsReply(fetch.calls[index].query, filled));
  return { ...env, fetch, buckets, calls, answer };
}

describe('counts when a camera leaves the catalog', () => {
  /** Counts on each day for two cameras: 2 on CAM1 and 3 on CAM2. */
  function twoCameras(days: readonly LocalDayKey[]): ActivityDays {
    const reply = countsFor(days, 5);
    return { ...reply, days: reply.days.map((day) => ({ ...day, by_camera: { [CAM1]: 2, [CAM2]: 3 } })) };
  }

  it('takes a camera out of a day’s counts, and leaves a day it did not count as it is', () => {
    const [day] = twoCameras([TODAY]).days;
    expect(withoutCameras(day, new Set([CAM1]))).toEqual({ ...day, count: 3, by_camera: { [CAM2]: 3 } });
    expect(withoutCameras(day, new Set([CAM3]))).toBe(day);
  });

  it('drops the days that counted it in every filter, and a filter that names it whole, then asks again for the current one', async () => {
    const { fetch, counts, live } = daySetup();
    counts.setQuery({ filter: { cameras: [CAM1] }, days: STRIP });
    fetch.ok(0, countsFor(STRIP, 2));
    await flush();
    counts.setQuery({ filter: { classes: [3] }, days: STRIP });
    fetch.ok(1, twoCameras(STRIP));
    await flush();
    expect(counts.days.get(TODAY)?.count).toBe(5);

    live.setGoneCameras(new Set([CAM1]));
    // The shown filter's days are asked for again; until then none of them are shown.
    expect(counts.days.size).toBe(0);
    expect(fetch.open.map((call) => call.query)).toEqual([{ classes: '3', from: STRIP[29], to: TODAY, tz: TZ }]);
    fetch.ok(2, { ...countsFor(STRIP, 3), days: countsFor(STRIP, 3).days.map((day) => ({ ...day, by_camera: { [CAM2]: 3 } })) });
    await flush();
    expect(counts.days.get(TODAY)?.by_camera).toEqual({ [CAM2]: 3 });
    // The filter that named the camera kept nothing: shown again, it is asked for.
    counts.setQuery({ filter: { cameras: [CAM1] }, days: STRIP });
    expect(counts.days.size).toBe(0);
    expect(fetch.open).toHaveLength(1);
  });

  it('does not write back a reply still under way when it left, and asks that reply’s days again', async () => {
    const { fetch, counts, live } = daySetup();
    counts.setQuery({ filter: {}, days: STRIP });
    live.setGoneCameras(new Set([CAM1]));
    fetch.ok(0, twoCameras(STRIP));
    await flush();
    expect(counts.days.get(TODAY)).toMatchObject({ count: 3, by_camera: { [CAM2]: 3 } });
    expect(fetch.open).toHaveLength(1);
    // The answer after the removal: taken as it is, and nothing asked again.
    fetch.ok(1, { ...countsFor(STRIP, 3), days: countsFor(STRIP, 3).days.map((day) => ({ ...day, by_camera: { [CAM2]: 3 } })) });
    await flush();
    expect(fetch.calls).toHaveLength(2);
  });

  it('drops its buckets from every day kept, and does not write back a reply under way', async () => {
    const { buckets, answer, live, fetch } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    buckets.setQuery({ cameras: [CAM1, CAM2], filter: {}, startUs: day.startUs, endUs: day.startUs + 1, resolutionUs: 60_000_000 });
    answer(0, { 0: 2 });
    await flush();
    expect(buckets.bucketsFor(CAM1).length).toBeGreaterThan(0);
    live.setGoneCameras(new Set([CAM1]));
    expect(buckets.bucketsFor(CAM1)).toEqual([]);
    expect(buckets.bucketsFor(CAM2).length).toBeGreaterThan(0);
    // Yesterday, asked for with CAM1 in it before it left.
    buckets.setQuery({ cameras: [CAM1, CAM2], filter: {}, startUs: day.startUs - 1, endUs: day.startUs + 1, resolutionUs: 60_000_000 });
    const yesterday = fetch.calls.length - 1;
    expect(fetch.calls[yesterday].query.cameras).toBe(`${CAM1},${CAM2}`);
    answer(yesterday, { 0: 1 });
    await flush();
    expect(buckets.bucketsFor(CAM1)).toEqual([]);
    expect(buckets.bucketsFor(CAM2).length).toBeGreaterThan(0);
  });
});

describe('ActivityBuckets', () => {
  const window: ActivityBucketsQuery = {
    cameras: [CAM2, CAM1], filter: { classes: [3] }, startUs: at(TODAY, 6) - 24 * 3_600_000_000, endUs: at(TODAY, 6), resolutionUs: 30_000_000,
  };

  it('asks a local day at a time, newest first, at no finer than 60 s, with the cameras in their order', () => {
    const { fetch, buckets } = bucketSetup();
    buckets.setQuery(window);
    const today = localDaySpan(TODAY, TZ);
    const yesterday = localDaySpan(STRIP[1], TZ);
    expect(fetch.calls.map((call) => call.query)).toEqual([
      { cameras: `${CAM2},${CAM1}`, classes: '3', start_us: today.startUs, end_us: today.endUs, resolution_us: 60_000_000 },
      { cameras: `${CAM2},${CAM1}`, classes: '3', start_us: yesterday.startUs, end_us: yesterday.endUs, resolution_us: 60_000_000 },
    ]);
  });

  it('takes the fixture reply', async () => {
    const { fetch, buckets } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    buckets.setQuery({ cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.startUs + 1, resolutionUs: 60_000_000 });
    fetch.ok(0, activityFixture as Activity);
    await flush();
    expect(buckets.bucketsFor(CAM1)).toEqual([
      { ...activityFixture.cameras[0].buckets[0], startUs: day.startUs, endUs: day.startUs + 60_000_000 },
      { ...activityFixture.cameras[0].buckets[1], startUs: day.startUs + 60_000_000, endUs: day.startUs + 120_000_000 },
    ]);
  });

  it('joins the days’ buckets per camera in time order, the 25-hour day included, the last bucket ending at midnight', async () => {
    const { buckets, answer } = bucketSetup();
    const day = localDaySpan('2026-11-01', TZ);
    buckets.setQuery({ cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.endUs + 1, resolutionUs: 7 * 60_000_000 });
    answer(0, { 0: 3 });
    answer(1, { 2: 1 });
    await flush();
    const series = buckets.bucketsFor(CAM1);
    const next = localDaySpan('2026-11-02', TZ);
    // 25 h in 7-minute buckets is 214.3: 215 buckets, the last one cut at midnight.
    expect(series).toHaveLength(215 + Math.ceil(next.durationUs / (7 * 60_000_000)));
    expect(series[214]).toMatchObject({ startUs: day.startUs + 214 * 420_000_000, endUs: day.endUs });
    expect(series[215]).toMatchObject({ startUs: next.startUs, count: 3 });
    expect(series[2]).toMatchObject({ startUs: day.startUs + 840_000_000, count: 1 });
    expect(buckets.bucketsFor(CAM1)).toBe(series);
    expect(buckets.loadedDays).toEqual(new Set(['2026-11-01', '2026-11-02']));
  });

  it('pans within loaded days without a request, and asks only for a day newly in view', async () => {
    const { fetch, buckets, answer } = bucketSetup();
    buckets.setQuery(window);
    answer(0);
    answer(1);
    await flush();
    buckets.setQuery({ ...window, startUs: window.startUs + 3_600_000_000, endUs: window.endUs + 3_600_000_000 });
    expect(fetch.calls).toHaveLength(2);
    buckets.setQuery({ ...window, startUs: window.startUs - 24 * 3_600_000_000 });
    expect(fetch.open.map((call) => call.query.start_us)).toEqual([localDaySpan(STRIP[2], TZ).startUs]);
    // Another resolution is another entry.
    buckets.setQuery({ ...window, resolutionUs: 300_000_000 });
    expect(fetch.calls[2].signal.aborted).toBe(true);
    expect(fetch.open.map((call) => call.query.resolution_us)).toEqual([300_000_000, 300_000_000]);
  });

  it('asks once when analysis.v1 returns with an incident open, not again for the incident', async () => {
    const { fetch, buckets, live, mirror, clock, answer } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    buckets.setQuery({ cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.startUs + 1, resolutionUs: 60_000_000 });
    answer(0);
    await flush();
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM1, start_us: at(TODAY, 3) }))));
    live.setInfo(INFO);
    clock.advance(0);
    expect(fetch.open).toHaveLength(1);
    answer(1);
    await flush();
    clock.advance(COUNTS_REFRESH_MS);
    expect(fetch.calls).toHaveLength(2);
  });

  it('asks again after a mirror reset when a 404 stopped it', async () => {
    const { fetch, buckets, live, mirror } = bucketSetup();
    buckets.setQuery(window);
    fetch.fail(0, 404);
    await flush();
    expect(buckets.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    live.setMirror(mirror.reset([], 'permissions_changed'));
    expect(buckets.status).toEqual({ kind: 'loading' });
    expect(fetch.open).toHaveLength(2);
  });

  it('asks again without a camera removed meanwhile: a 404 for the batch stops it until the cameras change', async () => {
    const { fetch, buckets } = bucketSetup();
    buckets.setQuery({ ...window, cameras: [CAM1, CAM2] });
    const asked = fetch.calls.length;
    fetch.fail(0, 404);
    await flush();
    expect(buckets.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    // The catalog drops CAM2: the rows' cameras change, and the rest are asked for without it.
    buckets.setQuery({ ...window, cameras: [CAM1] });
    expect(buckets.status).toEqual({ kind: 'loading' });
    const again = fetch.calls.slice(asked);
    expect(again.length).toBeGreaterThan(0);
    expect(again.every((call) => call.query.cameras === CAM1)).toBe(true);
  });

  it('notifies nobody on a pan inside the loaded days and keeps the same bucket arrays', async () => {
    const { fetch, buckets, calls, answer } = bucketSetup();
    buckets.setQuery(window);
    answer(0, { 1: 1 });
    answer(1);
    await flush();
    const before = calls.mock.calls.length;
    const series = buckets.bucketsFor(CAM1);
    buckets.setQuery({ ...window, startUs: window.startUs + 1_000_000, endUs: window.endUs + 1_000_000 });
    buckets.setQuery({ ...window, startUs: window.startUs + 3_600_000_000, endUs: window.endUs + 3_600_000_000 });
    expect(calls.mock.calls.length).toBe(before);
    expect(buckets.bucketsFor(CAM1)).toBe(series);
    expect(fetch.calls).toHaveLength(2);
  });

  it('sends a whole number of microseconds as the resolution, and keys the cache by that number', async () => {
    const { fetch, buckets, calls, answer } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    const query = { cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.startUs + 1 };
    buckets.setQuery({ ...query, resolutionUs: 86_400_000_000 / 1_000 + 0.4 });
    expect(fetch.calls.map((call) => call.query.resolution_us)).toEqual([86_400_001]);
    answer(0);
    await flush();
    const before = calls.mock.calls.length;
    buckets.setQuery({ ...query, resolutionUs: 86_400_001 });
    expect(fetch.calls).toHaveLength(1);
    expect(calls.mock.calls.length).toBe(before);
    expect(buckets.loadedDays).toEqual(new Set([TODAY]));
  });

  it('with no cameras makes no request, aborts those out and reports loaded with no days and no buckets', () => {
    const { fetch, buckets } = bucketSetup();
    buckets.setQuery({ ...window, cameras: [] });
    expect(fetch.calls).toHaveLength(0);
    expect(buckets.status).toEqual({ kind: 'loaded' });
    buckets.setQuery(window);
    expect(fetch.open).toHaveLength(2);
    buckets.setQuery({ ...window, cameras: [] });
    expect(fetch.open).toHaveLength(0);
    expect(fetch.calls.every((call) => call.signal.aborted)).toBe(true);
    expect(buckets.status).toEqual({ kind: 'loaded' });
    expect(buckets.loadedDays.size).toBe(0);
    expect(buckets.bucketsFor(CAM1)).toEqual([]);
  });

  it('asks a day again after the mirror shows a change on one of its cameras, keeping its buckets meanwhile', async () => {
    const { fetch, buckets, answer, live, mirror, clock } = bucketSetup();
    buckets.setQuery(window);
    answer(0, { 1: 1 });
    answer(1);
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM3, start_us: at(TODAY, 3) }))));
    clock.advance(0);
    expect(fetch.calls).toHaveLength(2);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM1, start_us: at(TODAY, 3) }))));
    clock.advance(0);
    expect(fetch.open.map((call) => call.query.start_us)).toEqual([localDaySpan(TODAY, TZ).startUs]);
    expect(buckets.bucketsFor(CAM1).filter((b) => b.count > 0).map((b) => b.count)).toEqual([1]);
    answer(2, { 1: 2 });
    await flush();
    expect(buckets.bucketsFor(CAM1).filter((b) => b.count > 0).map((b) => b.count)).toEqual([2]);
  });

  it('keeps a day stale until its refresh succeeds: a 503 on the refresh retries and then updates the buckets', async () => {
    const { fetch, buckets, answer, live, mirror, clock } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    buckets.setQuery({ cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.endUs, resolutionUs: 60_000_000 });
    answer(0, { 1: 1 });
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 3) }))));
    clock.advance(0);
    fetch.fail(1, 503);
    await flush();
    clock.advance(10_000);
    expect(fetch.open).toHaveLength(1);
    answer(2, { 1: 2 });
    await flush();
    expect(buckets.bucketsFor(CAM1).filter((b) => b.count > 0).map((b) => b.count)).toEqual([2]);
    expect(buckets.status).toEqual({ kind: 'loaded' });
  });

  it('asks a day once more when the mirror changed it while its refresh was out, and after a cancelled refresh', async () => {
    const { fetch, buckets, answer, live, mirror, clock } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    const query = { cameras: [CAM1], filter: {}, startUs: day.startUs, endUs: day.endUs, resolutionUs: 60_000_000 };
    buckets.setQuery(query);
    answer(0);
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 3) }))));
    clock.advance(0);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 4) }))));
    clock.advance(COUNTS_REFRESH_MS);
    answer(1);
    await flush();
    expect(fetch.open).toHaveLength(1);
    // Cancelled by a query change, then back: the day is still stale.
    buckets.setQuery({ ...query, filter: { classes: [3] } });
    expect(fetch.calls[2].signal.aborted).toBe(true);
    buckets.setQuery(query);
    expect(fetch.open.map((call) => call.query.classes)).toEqual([undefined]);
  });

  it('marks a day stale for every cached camera set the incident’s camera is in, and after a first request that was out', async () => {
    const { fetch, buckets, answer, live, mirror, clock } = bucketSetup();
    const day = localDaySpan(TODAY, TZ);
    const query = { cameras: [CAM2], filter: {}, startUs: day.startUs, endUs: day.endUs, resolutionUs: 60_000_000 };
    buckets.setQuery(query);
    answer(0);
    await flush();
    buckets.setQuery({ ...query, cameras: [CAM1] });
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM2, start_us: at(TODAY, 3) }))));
    clock.advance(0);
    // CAM1's first request was out when CAM2 changed: CAM1 is not touched, so its reply stands.
    answer(1);
    await flush();
    expect(fetch.open).toHaveLength(0);
    buckets.setQuery(query);
    expect(fetch.open.map((call) => call.query.cameras)).toEqual([CAM2]);
    answer(2);
    await flush();
    buckets.setQuery({ ...query, cameras: [CAM1, CAM2] });
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM1, start_us: at(TODAY, 4) }))));
    clock.advance(COUNTS_REFRESH_MS);
    answer(3);
    await flush();
    expect(fetch.open.map((call) => call.query.cameras)).toEqual([`${CAM1},${CAM2}`]);
  });

  it(`keeps at most ${MAX_ACTIVITY_DAYS} days, never the query’s`, async () => {
    const { fetch, buckets, answer } = bucketSetup();
    const day = 24 * 3_600_000_000;
    for (let i = 0; i < 46; i++) {
      buckets.setQuery({ ...window, startUs: window.endUs - (2 * i + 2) * day, endUs: window.endUs - 2 * i * day });
      for (const call of fetch.open) answer(fetch.calls.indexOf(call));
      await flush();
      for (const call of fetch.open) answer(fetch.calls.indexOf(call));
      await flush();
    }
    const asked = fetch.calls.length;
    expect(asked).toBeGreaterThan(MAX_ACTIVITY_DAYS);
    // The days of the last query are all kept.
    expect(buckets.loadedDays.size).toBe(3);
    // Today was the least recently used: it made room, so going back to it asks again.
    buckets.setQuery(window);
    expect(fetch.calls.length).toBeGreaterThan(asked);
  });

  it('becomes unavailable when analysis.v1 goes away mid-run, keeps its buckets, and asks again when it returns', async () => {
    const { fetch, buckets, answer, live, mirror, clock } = bucketSetup();
    buckets.setQuery(window);
    answer(0, { 5: 1 });
    await flush();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 3) }))));
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(buckets.status).toEqual({ kind: 'unavailable' });
    expect(fetch.calls[1].signal.aborted).toBe(true);
    expect(clock.pending).toBe(0);
    expect(buckets.loadedDays).toEqual(new Set([TODAY]));
    live.setInfo(INFO);
    expect(buckets.status).toEqual({ kind: 'loading' });
    expect(fetch.open.map((call) => call.query.start_us)).toEqual([TODAY, STRIP[1]].map((day) => localDaySpan(day, TZ).startUs));
  });

  it('asks nothing without analysis.v1, and leaves nothing behind after dispose', async () => {
    const off = bucketSetup(INFO_WITHOUT_ANALYSIS);
    off.buckets.setQuery(window);
    expect(off.fetch.calls).toHaveLength(0);
    expect(off.buckets.status).toEqual({ kind: 'unavailable' });

    const { fetch, buckets, clock, calls, live, mirror } = bucketSetup();
    buckets.setQuery(window);
    fetch.network(0);
    await flush();
    expect(clock.pending).toBe(1);
    const seen = calls.mock.calls.length;
    buckets.dispose();
    expect(clock.pending).toBe(0);
    expect(fetch.open).toHaveLength(0);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 3) }))));
    clock.advance(60_000);
    expect(calls).toHaveBeenCalledTimes(seen);
  });
});
