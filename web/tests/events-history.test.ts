import { describe, expect, it, vi } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery } from '../src/lib/sw/api';
import { daysEndingWith, IncidentHistory, MAX_CACHED_DAYS, type HistoryQuery } from '../src/ui/events/history';
import { LiveIncidents } from '../src/ui/events/live';
import { localDaySpan } from '../src/ui/timeline/days';
import { addCalendarDays, localDateKey, localDateTimeToUtcUs, type LocalDayKey } from '../src/ui/timeline/timezone';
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

const TZ = INFO.timezone;
const HOUR = 3_600_000_000;

/** `count` local days ending with `newest`, newest first. */
function daysBack(newest: LocalDayKey, count: number): LocalDayKey[] {
  const [year, month, day] = newest.split('-').map(Number);
  return Array.from({ length: count }, (_, i) => localDateKey(addCalendarDays({ year, month, day }, -i)));
}

/** A server instant at a local time on a day. */
function at(dayKey: LocalDayKey, hour: number, minute = 0): number {
  const [year, month, day] = dayKey.split('-').map(Number);
  return localDateTimeToUtcUs({ year, month, day }, hour, minute, 0, TZ);
}

function page(items: IncidentItem[], next_cursor: string | null = null): IncidentPage {
  return { items, next_cursor };
}

/** Rows on a day, newest first, `count` of them an hour apart from 22:00 back. */
function rowsOn(day: LocalDayKey, count: number, change: Partial<IncidentItem> = {}): IncidentItem[] {
  return Array.from({ length: count }, (_, i) =>
    incident({ id: nextId(), start_us: at(day, 22) - i * 60_000_000, end_us: at(day, 22) - i * 60_000_000 + 10_000_000, ...change }));
}

function setup(info = INFO) {
  const clock = new FakeClock();
  const single = new FakeFetch<string, IncidentItem>('IncidentItem');
  const pages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
  const live = new LiveIncidents({ info, fetchIncident: single.fetch, clock, random: () => 0 });
  const history = new IncidentHistory({ live, fetchIncidents: pages.fetch, clock, random: () => 0 });
  const calls = vi.fn();
  history.subscribe(calls);
  return { clock, single, pages, live, history, calls };
}

const TODAY = '2026-11-12';
const DAYS = daysBack(TODAY, 30);
const camera = (want: HistoryQuery['want'], id = CAM1): HistoryQuery => ({ filter: { cameras: [id] }, days: DAYS, want });

describe('IncidentHistory loading order', () => {
  it('asks for the two newest days first with the exact query, and nothing more', () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    const today = localDaySpan(TODAY, TZ);
    const yesterday = localDaySpan(DAYS[1], TZ);
    expect(pages.calls.map((call) => call.query)).toEqual([
      { cameras: CAM1, start_us: today.startUs, end_us: today.endUs, order: 'desc', limit: 100 },
      { cameras: CAM1, start_us: yesterday.startUs, end_us: yesterday.endUs, order: 'desc', limit: 100 },
    ]);
    expect(history.status).toEqual({ kind: 'loading' });
    expect(history.days.map((day) => day.state).slice(0, 3)).toEqual(['loading', 'loading', 'waiting']);
  });

  it('then three more days at a time as the list asks, never more than two out', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.ok(0, page(rowsOn(DAYS[0], 2)));
    pages.ok(1, page([]));
    await flush();
    expect(history.status).toEqual({ kind: 'loaded' });
    history.setQuery(camera({ days: 5 }));
    expect(pages.open.map((call) => call.query.start_us)).toEqual([2, 3].map((i) => localDaySpan(DAYS[i], TZ).startUs));
    pages.ok(2, page([]));
    await flush();
    expect(pages.open.map((call) => call.query.start_us)).toEqual([3, 4].map((i) => localDaySpan(DAYS[i], TZ).startUs));
    pages.ok(3, page([]));
    pages.ok(4, page([]));
    await flush();
    expect(pages.calls).toHaveLength(5);
    expect(history.days.map((day) => day.state).slice(0, 6)).toEqual(['complete', 'complete', 'complete', 'complete', 'complete', 'waiting']);
    expect(history.complete).toBe(false);
  });

  it('pages within a day with the cursor, newest first, and joins the rows without a hole', async () => {
    const { pages, history } = setup();
    history.setQuery({ ...camera({ days: 1 }), pageSize: 2 });
    const rows = rowsOn(TODAY, 3);
    pages.ok(0, page(rows.slice(0, 2), 'next+1'));
    await flush();
    expect(pages.calls[1].query).toMatchObject({ cursor: 'next+1', limit: 2, start_us: localDaySpan(TODAY, TZ).startUs });
    expect(history.days[0].state).toBe('partial');
    expect(history.rows).toEqual(rows.slice(0, 2));
    pages.ok(1, page(rows.slice(2)));
    await flush();
    expect(history.days[0]).toMatchObject({ state: 'complete', items: rows });
    expect(history.rows).toEqual(rows);
    expect(pages.calls).toHaveLength(2);
  });

  it('loads by rows: pages until the rows wanted are here, starting the next day while the rows so far fall short', async () => {
    const { pages, history } = setup();
    const query: HistoryQuery = { filter: {}, days: DAYS, want: { rows: 4 }, pageSize: 2 };
    history.setQuery(query);
    expect(pages.open).toHaveLength(2);
    expect(pages.calls[0].query).toEqual({ start_us: localDaySpan(TODAY, TZ).startUs, end_us: localDaySpan(TODAY, TZ).endUs, order: 'desc', limit: 2 });
    const today = rowsOn(TODAY, 5);
    const yesterday = rowsOn(DAYS[1], 2);
    pages.ok(0, page(today.slice(0, 2), 'a'));
    await flush();
    // Two rows of four: today's next page and yesterday's first.
    expect(pages.open.map((call) => [call.query.start_us, call.query.cursor])).toEqual([
      [localDaySpan(DAYS[1], TZ).startUs, undefined], [localDaySpan(TODAY, TZ).startUs, 'a'],
    ]);
    pages.ok(2, page(today.slice(2, 4), 'b'));
    pages.ok(1, page(yesterday));
    await flush();
    // Four rows of today are here: nothing more is asked for, and yesterday's rows wait behind today's.
    expect(pages.open).toHaveLength(0);
    expect(history.rows).toEqual(today.slice(0, 4));
    history.setQuery({ ...query, want: { rows: 6 } });
    expect(pages.open.map((call) => call.query.cursor)).toEqual(['b']);
    pages.ok(3, page(today.slice(4)));
    await flush();
    // Seven rows in two complete days cover six.
    expect(history.rows).toEqual([...today, ...yesterday]);
    expect(pages.open).toHaveLength(0);
    // One row short: the next day, and while it is out the day after, since the rows so far still fall short.
    history.setQuery({ ...query, want: { rows: 8 } });
    expect(pages.open.map((call) => call.query.start_us)).toEqual([2, 3].map((i) => localDaySpan(DAYS[i], TZ).startUs));
  });

  it('always asks for a day’s first page, whatever rows the mirror put in it meanwhile', async () => {
    const { pages, history, live, clock } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery({ filter: {}, days: [TODAY], want: { rows: 1 } });
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 23) }))));
    pages.fail(0, 503);
    await flush();
    clock.advance(10_000);
    expect(pages.calls).toHaveLength(2);
    expect(history.days[0].state).toBe('loading');
    const rows = rowsOn(TODAY, 2);
    pages.ok(1, page(rows));
    await flush();
    expect(history.days[0].state).toBe('complete');
    expect(history.rows).toHaveLength(3);
  });

  it('notifies once per change and never for the same query again', async () => {
    const { pages, history, calls } = setup();
    history.setQuery(camera({ days: 2 }));
    expect(calls).toHaveBeenCalledTimes(1);
    history.setQuery({ filter: { cameras: [CAM1] }, days: [...DAYS], want: { days: 2 }, pageSize: 100 });
    expect(calls).toHaveBeenCalledTimes(1);
    pages.ok(0, page([]));
    await flush();
    expect(calls).toHaveBeenCalledTimes(2);
  });
});

describe('IncidentHistory days', () => {
  it('lists days back across a month end, newest first', () => {
    expect(daysEndingWith('2026-11-02', 4)).toEqual(['2026-11-02', '2026-11-01', '2026-10-31', '2026-10-30']);
    expect(daysEndingWith(TODAY, 30)).toEqual(DAYS);
  });

  it('lists an incident that runs through midnight on the day it starts, and only there', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    const late = incident({ id: nextId(), start_us: at(DAYS[1], 23, 58), end_us: at(TODAY, 0, 3) });
    const early = incident({ id: nextId(), start_us: at(TODAY, 0, 10), end_us: at(TODAY, 0, 12) });
    // The server matches by overlap, so today's page carries yesterday's late incident too, last in its order.
    pages.ok(0, page([early, late], 'more'));
    pages.ok(1, page([late]));
    await flush();
    expect(history.days[0]).toMatchObject({ state: 'complete', items: [early] });
    expect(history.days[1]).toMatchObject({ state: 'complete', items: [late] });
    // A row that starts before the day ends the day even with a cursor: no request for the rest.
    expect(pages.calls).toHaveLength(2);
  });

  it.each([
    { day: '2026-11-01', hours: 25 },
    { day: '2026-03-08', hours: 23 },
    { day: '2026-03-09', hours: 24 },
  ])('asks for $day at its true length of $hours hours', ({ day, hours }) => {
    const { pages, history } = setup();
    history.setQuery({ filter: {}, days: [day], want: { days: 1 } });
    const { start_us, end_us } = pages.calls[0].query;
    expect(end_us! - start_us!).toBe(hours * HOUR);
    expect(start_us).toBe(at(day, 0));
    expect(history.days[0]).toMatchObject({ startUs: start_us, endUs: end_us });
  });
});

describe('IncidentHistory cache and cancellation', () => {
  it('aborts the old camera’s requests on a camera change and shows a camera loaded before without a request', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    const rows = rowsOn(TODAY, 1);
    pages.ok(0, page(rows));
    await flush();
    const yesterday = pages.calls[1];
    history.setQuery(camera({ days: 2 }, CAM2));
    expect(yesterday.signal.aborted).toBe(true);
    expect(pages.open.map((call) => call.query.cameras)).toEqual([CAM2, CAM2]);
    pages.ok(2, page([]));
    pages.ok(3, page([]));
    await flush();
    history.setQuery(camera({ days: 2 }));
    // Today is cached; yesterday was aborted, so only it is asked for.
    expect(history.days[0]).toMatchObject({ state: 'complete', items: rows });
    expect(pages.open.map((call) => [call.query.cameras, call.query.start_us])).toEqual([[CAM1, localDaySpan(DAYS[1], TZ).startUs]]);
  });

  it('aborts on a filter change and keys the cache by filter', async () => {
    const { pages, history } = setup();
    const query: HistoryQuery = { filter: { classes: [3] }, days: DAYS, want: { days: 1 } };
    history.setQuery(query);
    expect(pages.calls[0].query).toMatchObject({ classes: '3' });
    history.setQuery({ ...query, filter: { classes: [3, 1], kinds: ['object'] } });
    expect(pages.calls[0].signal.aborted).toBe(true);
    expect(pages.calls[1].query).toMatchObject({ classes: '1,3', kinds: 'object' });
    // The same filter written differently is the same entry.
    pages.ok(1, page([]));
    await flush();
    history.setQuery({ ...query, filter: { kinds: ['object'], classes: [1, 3, 3] } });
    expect(pages.calls).toHaveLength(2);
  });

  it('with a class and the camera’s own events chosen together, asks for both kinds and lists only those', async () => {
    const { pages, history } = setup();
    history.setQuery({ filter: { cameras: [CAM1], classes: [1], kinds: ['camera', 'object'], cameraToo: true }, days: DAYS, want: { days: 1 } });
    expect(pages.calls[0].query).toMatchObject({ kinds: 'camera,object' });
    expect(pages.calls[0].query.classes).toBeUndefined();
    const [person] = rowsOn(TODAY, 1, { classes: [1] }), [car] = rowsOn(TODAY, 1, { classes: [2] }), [own] = rowsOn(TODAY, 1, { kind: 'camera', classes: [] });
    pages.ok(0, page([person, car, own]));
    await flush();
    expect(history.rows.map((item) => item.id).sort()).toEqual([person.id, own.id].sort());
  });

  it('makes no cache entry for a day it has no free request for', async () => {
    const { pages, history } = setup();
    const cams = [1, 2, 3, 4].map((n) => `00000000-0000-4000-8000-0000000002${n}0`);
    for (const id of cams.slice(0, 3)) {
      history.setQuery(camera({ days: 30 }, id));
      for (let i = 0; i < 30; i++) {
        pages.ok(pages.calls.indexOf(pages.open[0]), page([]));
        await flush();
      }
    }
    // A fourth camera's first two days take two loaded entries' places, and no more.
    history.setQuery(camera({ days: 30 }, cams[3]));
    history.setQuery(camera({ days: 30 }, cams[0]));
    expect(history.days.filter((day) => day.state === 'complete')).toHaveLength(28);
  });

  it(`keeps at most ${MAX_CACHED_DAYS} filter-days, dropping the least recently used, never the current query’s`, async () => {
    const { pages, history } = setup();
    const ask = async (id: string) => {
      history.setQuery(camera({ days: 30 }, id));
      for (let i = 0; i < 30; i++) {
        pages.ok(pages.calls.indexOf(pages.open[0]), page([]));
        await flush();
      }
    };
    const cams = [1, 2, 3, 4].map((n) => `00000000-0000-4000-8000-0000000001${n}0`);
    await ask(cams[0]);
    await ask(cams[1]);
    await ask(cams[2]);
    expect(pages.calls).toHaveLength(90);
    await ask(cams[3]);
    expect(pages.calls).toHaveLength(120);
    // The first camera's 30 days made room for the fourth's.
    history.setQuery(camera({ days: 30 }, cams[1]));
    history.setQuery(camera({ days: 30 }, cams[2]));
    expect(pages.calls).toHaveLength(120);
    history.setQuery(camera({ days: 30 }, cams[0]));
    expect(pages.open).toHaveLength(2);
    expect(pages.open[0].query.cameras).toBe(cams[0]);
  });
});

describe('IncidentHistory kept current from the mirror', () => {
  async function loadedToday(filter = { cameras: [CAM1] }) {
    const env = setup();
    const mirror = new FakeMirror();
    env.live.setMirror(mirror.state);
    env.history.setQuery({ filter, days: DAYS, want: { days: 1 } });
    const rows = rowsOn(TODAY, 1);
    env.pages.ok(0, page(rows));
    await flush();
    return { ...env, mirror, rows };
  }

  it('puts an incident that opens today at the top of today without a request, and moves its end into the day', async () => {
    const { live, history, pages, single, mirror, rows, calls } = await loadedToday();
    const before = calls.mock.calls.length;
    const now = openIncident({ id: nextId(), start_us: at(TODAY, 23) });
    live.setMirror(mirror.upsert(incidentEntry(now)));
    expect(history.days[0].items).toEqual([now, ...rows]);
    expect(calls).toHaveBeenCalledTimes(before + 1);
    const grown = { ...now, classes: [1, 305] };
    live.setMirror(mirror.upsert(incidentEntry(grown, 2)));
    expect(history.days[0].items[0]).toEqual(grown);
    const final = { ...grown, end_us: grown.start_us + 30_000_000 };
    live.setMirror(mirror.end(final, 3));
    single.ok(0, final);
    await flush();
    expect(history.days[0].items).toEqual([final, ...rows]);
    expect(history.rows).toEqual([final, ...rows]);
    expect(pages.calls).toHaveLength(1);
  });

  it('applies the filter to what the mirror brings, and adds an incident once a class makes it match', async () => {
    const { live, history, mirror, rows } = await loadedToday({ cameras: [CAM1], classes: [3], kinds: ['object'] } as never);
    const person = openIncident({ id: nextId(), start_us: at(TODAY, 23), classes: [1] });
    const elsewhere = openIncident({ id: nextId(), start_us: at(TODAY, 23), camera_id: CAM2, classes: [305] });
    live.setMirror(mirror.upsert(incidentEntry(person), incidentEntry(elsewhere)));
    // The page's rows are the server's answer to the filter; only rows from the mirror are matched here.
    expect(history.days[0].items).toEqual(rows);
    const deer = { ...person, classes: [1, 305] };
    live.setMirror(mirror.upsert(incidentEntry(deer, 2)));
    expect(history.days[0].items).toEqual([deer, ...rows]);
    live.setMirror(mirror.upsert(incidentEntry({ ...deer, kind: 'motion' }, 3)));
    expect(history.days[0].items).toEqual(rows);
  });

  it("keeps a page's row of an open incident over the mirror's, as nothing tells which is newer, until the next mirror update", async () => {
    const { live, history, pages } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const older = openIncident({ id: nextId(), start_us: at(TODAY, 9), classes: [1] });
    live.setMirror(mirror.upsert(incidentEntry(older)));
    history.setQuery(camera({ days: 1 }));
    const newer = { ...older, classes: [1, 3] };
    pages.ok(0, page([newer]));
    await flush();
    expect(history.days[0].items).toEqual([newer]);
    const next = { ...older, classes: [1, 3, 305] };
    live.setMirror(mirror.upsert(incidentEntry(next, 2)));
    expect(history.days[0].items).toEqual([next]);
  });

  it('drops an incident the server no longer has', async () => {
    const { live, history, single, mirror, rows } = await loadedToday();
    const now = openIncident({ id: nextId(), start_us: at(TODAY, 23) });
    live.setMirror(mirror.upsert(incidentEntry(now)));
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: now.id }]));
    single.fail(0, 404);
    await flush();
    expect(history.days[0].items).toEqual(rows);
  });

  it('corrects a page asked for before an incident ended that lands after the end', async () => {
    const { live, history, pages, single } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const now = openIncident({ id: nextId(), start_us: at(TODAY, 23) });
    live.setMirror(mirror.upsert(incidentEntry(now)));
    history.setQuery(camera({ days: 1 }));
    const final = { ...now, end_us: now.start_us + 5_000_000 };
    live.setMirror(mirror.end(final, 2));
    single.ok(0, final);
    await flush();
    pages.ok(0, page([now]));
    await flush();
    expect(history.days[0].items).toEqual([final]);
  });

  it('keeps a row older than a partial day’s last page for that page', async () => {
    const { live, history, pages, single } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const long = openIncident({ id: nextId(), start_us: at(TODAY, 1) });
    live.setMirror(mirror.upsert(incidentEntry(long)));
    history.setQuery({ ...camera({ days: 1 }), pageSize: 2 });
    const rows = rowsOn(TODAY, 2);
    pages.ok(0, page(rows, 'more'));
    await flush();
    const final = { ...long, end_us: at(TODAY, 3) };
    live.setMirror(mirror.end(final, 2));
    single.ok(0, final);
    await flush();
    expect(history.days[0].items).toEqual(rows);
    pages.ok(1, page([final]));
    await flush();
    expect(history.days[0].items).toEqual([...rows, final]);
  });

  it('accepts a mirror row at the same start as a partial day’s last row: the client cannot see the server’s tie order', async () => {
    const { live, history, pages } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const t = at(TODAY, 12);
    // The server's row order puts b (row 10) before a (row 11) going down, whatever their IDs.
    const a = openIncident({ id: '00000000-0000-4000-8000-000000000001', start_us: t, classes: [1] });
    const b = openIncident({ id: '00000000-0000-4000-8000-000000000009', start_us: t, classes: [3] });
    live.setMirror(mirror.upsert(incidentEntry(a), incidentEntry(b)));
    history.setQuery({ filter: { classes: [3] }, days: [TODAY], want: { days: 1 }, pageSize: 1 });
    pages.ok(0, page([b], 'after-b'));
    await flush();
    live.setMirror(mirror.upsert(incidentEntry({ ...a, classes: [1, 3] }, 2)));
    pages.ok(1, page([]));
    await flush();
    expect(history.days[0].items.map((item) => item.id).sort()).toEqual([a.id, b.id]);
    expect(history.days[0].state).toBe('complete');
  });

  it('asks the loaded days again after a reset, showing the old rows until the new ones land, and drops other cached entries', async () => {
    const { live, history, pages, mirror, rows } = await loadedToday();
    history.setQuery({ ...camera({ days: 1 }), filter: { cameras: [CAM2] } });
    pages.ok(1, page([]));
    await flush();
    history.setQuery(camera({ days: 1 }));
    expect(pages.calls).toHaveLength(2);
    const missed = incident({ id: nextId(), start_us: at(TODAY, 23), end_us: at(TODAY, 23, 1) });
    live.setMirror(mirror.reset([]));
    expect(pages.open.map((call) => [call.query.cameras, call.query.cursor])).toEqual([[CAM1, undefined]]);
    expect(history.days[0]).toMatchObject({ state: 'complete', items: rows });
    pages.ok(2, page([missed, ...rows]));
    await flush();
    expect(history.days[0].items).toEqual([missed, ...rows]);
    // The other camera's day was dropped: going back asks for it.
    history.setQuery({ ...camera({ days: 1 }), filter: { cameras: [CAM2] } });
    expect(pages.open).toHaveLength(1);
  });

  it('asks a reloaded day for as many pages as it had', async () => {
    const { live, history, pages } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery({ ...camera({ days: 1 }), pageSize: 1 });
    const rows = rowsOn(TODAY, 3);
    pages.ok(0, page([rows[0]], 'p2'));
    await flush();
    pages.ok(1, page([rows[1]], 'p3'));
    await flush();
    pages.ok(2, page([rows[2]]));
    await flush();
    live.setMirror(mirror.reset([]));
    pages.ok(3, page([rows[0]], 'q2'));
    await flush();
    expect(history.days[0].items).toEqual(rows);
    pages.ok(4, page([rows[1]], 'q3'));
    await flush();
    pages.ok(5, page([rows[2]]));
    await flush();
    expect(pages.calls.slice(3).map((call) => call.query.cursor)).toEqual([undefined, 'q2', 'q3']);
    expect(history.days[0]).toMatchObject({ state: 'complete', items: rows });
  });
});

describe('IncidentHistory states', () => {
  it('retries a failed day with backoff while the next day loads', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 503);
    await flush();
    expect(history.status).toEqual({ kind: 'loading' });
    pages.network(1);
    await flush();
    expect(history.status).toEqual({ kind: 'failed', message: 'The server could not be reached.', heldUntil: null });
    expect(clock.delays).toEqual([125, 250]);
    clock.advance(125);
    expect(pages.open.map((call) => call.query.start_us)).toEqual([localDaySpan(TODAY, TZ).startUs]);
    pages.ok(2, page([]));
    await flush();
    clock.advance(125);
    pages.ok(3, page([]));
    await flush();
    expect(history.status).toEqual({ kind: 'loaded' });
  });

  it('uses Retry-After as the least delay', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 1 }));
    pages.fail(0, 429, 7);
    await flush();
    expect(clock.delays).toEqual([7_000]);
  });

  it('Retry now waits out the server’s Retry-After, and says until when', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 1 }));
    pages.fail(0, 429, 7);
    await flush();
    expect(history.status).toEqual({ kind: 'failed', message: 'HTTP 429', heldUntil: 7_000 });
    clock.advance(3_000);
    history.retryNow();
    expect(pages.calls).toHaveLength(1);
    expect(history.status).toMatchObject({ kind: 'failed', heldUntil: 7_000 });
    clock.advance(3_999);
    expect(pages.calls).toHaveLength(1);
    clock.advance(1);
    expect(pages.open).toHaveLength(1);
    expect(history.status).toEqual({ kind: 'loading' });
  });

  it('a request out elsewhere keeps the held day’s countdown', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 429, 60);
    await flush();
    expect(pages.open).toHaveLength(1);
    expect(history.status).toEqual({ kind: 'failed', message: 'HTTP 429', heldUntil: 60_000 });
    pages.ok(1, page([]));
    await flush();
    expect(history.status).toEqual({ kind: 'failed', message: 'HTTP 429', heldUntil: 60_000 });
    clock.advance(60_000);
    expect(pages.open.map((call) => call.query.start_us)).toEqual([localDaySpan(TODAY, TZ).startUs]);
  });

  it('a 404 on one day keeps the other day’s 429 hold; Try again asks for the 404 day and not the held one', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 429, 60);
    await flush();
    pages.fail(1, 404);
    await flush();
    expect(history.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    clock.advance(10_000);
    history.retryNow();
    expect(pages.open.map((call) => call.query.start_us)).toEqual([localDaySpan(DAYS[1], TZ).startUs]);
    expect(history.status).toEqual({ kind: 'failed', message: 'HTTP 429', heldUntil: 60_000 });
    pages.ok(2, page([]));
    await flush();
    history.retryNow();
    clock.advance(49_999);
    expect(pages.calls).toHaveLength(3);
    expect(history.status).toMatchObject({ kind: 'failed', heldUntil: 60_000 });
    clock.advance(1);
    expect(pages.open.map((call) => call.query.start_us)).toEqual([localDaySpan(TODAY, TZ).startUs]);
    expect(history.status).toEqual({ kind: 'loading' });
  });

  it('off screen and back before the hold ends: nothing asked until it does, and the countdown kept', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 1 }));
    pages.fail(0, 429, 60);
    await flush();
    clock.advance(10_000);
    history.pause();
    clock.advance(20_000);
    history.resume();
    history.retryNow();
    expect(pages.calls).toHaveLength(1);
    expect(history.status).toEqual({ kind: 'failed', message: 'HTTP 429', heldUntil: 60_000 });
    clock.advance(29_999);
    expect(pages.calls).toHaveLength(1);
    clock.advance(1);
    expect(pages.open).toHaveLength(1);
  });

  it('a mirror reset reloading the days keeps a running hold', async () => {
    const { live, pages, history, clock } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery({ ...camera({ rows: 3 }), days: [TODAY] });
    pages.ok(0, page(rowsOn(TODAY, 1), 'c1'));
    await flush();
    expect(pages.open.map((call) => call.query.cursor)).toEqual(['c1']);
    pages.fail(1, 429, 60);
    await flush();
    // The reset reloads the day from its first page: not before the server's time is over.
    live.setMirror(mirror.reset([]));
    clock.advance(59_999);
    expect(pages.calls).toHaveLength(2);
    expect(history.days[0].items).toHaveLength(1);
    expect(history.status).toMatchObject({ kind: 'failed', heldUntil: 60_000 });
    clock.advance(1);
    expect(pages.open.map((call) => call.query.cursor)).toEqual([undefined]);
  });

  it('Try again after a 404 on the first page asks again', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 1 }));
    pages.fail(0, 404);
    await flush();
    expect(history.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    history.retryNow();
    expect(pages.open).toHaveLength(1);
    expect(pages.open[0].query).toEqual(pages.calls[0].query);
    expect(history.status).toEqual({ kind: 'loading' });
    pages.ok(1, page([]));
    await flush();
    expect(history.status).toEqual({ kind: 'loaded' });
  });

  it('paused, nothing is out or waiting; resumed, what was out is asked again and a retry waits only what was left', async () => {
    const { pages, history, clock } = setup();
    history.setQuery(camera({ days: 2 }));
    const rows = rowsOn(TODAY, 1);
    pages.ok(0, page(rows));
    pages.fail(1, 503);
    await flush();
    expect(clock.delays).toEqual([125]);
    expect(history.status).toMatchObject({ kind: 'failed' });
    // Paused with the retry 100 ms off and a later page out.
    clock.advance(25);
    history.setQuery(camera({ days: 3 }));
    expect(pages.open).toHaveLength(1);
    const out = pages.open[0];
    history.pause();
    expect(out.signal.aborted).toBe(true);
    expect(clock.pending).toBe(0);
    clock.advance(40);
    expect(pages.open).toHaveLength(0);
    // What was loaded is kept.
    expect(history.rows).toEqual(rows);
    // Back 40 ms later: the page that was out is asked again at once, and the retry is due when it was, 60 ms on.
    history.resume();
    expect(pages.open.map((call) => call.query.start_us)).toEqual([out.query.start_us]);
    expect(clock.delays.at(-1)).toBe(60);
    clock.advance(59);
    expect(pages.open).toHaveLength(1);
    clock.advance(1);
    expect(pages.open).toHaveLength(2);
    // A retry whose time ran out while away is asked for at once on return.
    pages.fail(pages.calls.length - 1, 503);
    await flush();
    history.pause();
    clock.advance(60_000);
    history.resume();
    expect(clock.delays.at(-1)).toBe(0);
  });

  it('marks a refused day failed and lists past it', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    const rows = rowsOn(DAYS[1], 1);
    pages.fail(0, 422);
    pages.ok(1, page(rows));
    await flush();
    expect(history.failedDays).toEqual(new Set([TODAY]));
    expect(history.days[0].state).toBe('refused');
    expect(history.rows).toEqual(rows);
    expect(history.status).toEqual({ kind: 'loaded' });
  });

  it('adds no rows for a refused day, not even mirror rows it holds', async () => {
    const { pages, history, live } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery(camera({ days: 2 }));
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 9) }))));
    const rows = rowsOn(DAYS[1], 1);
    pages.fail(0, 422);
    pages.ok(1, page(rows));
    await flush();
    expect(history.days[0].state).toBe('refused');
    expect(history.rows).toEqual(rows);
  });

  it('stops on 404 until another filter, and on 401 for good', async () => {
    const { pages, history } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 404);
    await flush();
    expect(history.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    expect(pages.calls[1].signal.aborted).toBe(true);
    history.setQuery(camera({ days: 2 }, CAM2));
    expect(history.status).toEqual({ kind: 'loading' });
    pages.fail(2, 401);
    await flush();
    expect(history.status).toEqual({ kind: 'stopped', reason: 'unauthenticated' });
    history.setQuery(camera({ days: 2 }));
    expect(pages.open).toHaveLength(0);
  });

  it('asks again after a mirror reset when a 404 stopped it, as the reset may have granted the camera', async () => {
    const { pages, history, live } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 404);
    await flush();
    expect(history.status).toEqual({ kind: 'stopped', reason: 'not_found' });
    live.setMirror(mirror.reset([], 'permissions_changed'));
    expect(history.status).toEqual({ kind: 'loading' });
    expect(pages.open).toHaveLength(2);
  });

  it('reports unavailable ahead of a 404 stop, and a 401 stop ahead of unavailable', async () => {
    const { pages, history, live } = setup();
    history.setQuery(camera({ days: 2 }));
    pages.fail(0, 404);
    await flush();
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(history.status).toEqual({ kind: 'unavailable' });

    const signedOut = setup();
    signedOut.history.setQuery(camera({ days: 2 }));
    signedOut.pages.fail(0, 401);
    await flush();
    signedOut.live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(signedOut.history.status).toEqual({ kind: 'stopped', reason: 'unauthenticated' });
  });

  it('asks nothing while analysis.v1 is absent', () => {
    const { pages, history } = setup(INFO_WITHOUT_ANALYSIS);
    history.setQuery(camera({ days: 2 }));
    expect(history.status).toEqual({ kind: 'unavailable' });
    expect(pages.calls).toHaveLength(0);
    expect(history.days[0].state).toBe('waiting');
  });

  it('becomes unavailable when the capability goes away mid-run, keeps its rows, and asks again when it returns', async () => {
    const { pages, history, live } = setup();
    history.setQuery(camera({ days: 2 }));
    const rows = rowsOn(TODAY, 1);
    pages.ok(0, page(rows));
    await flush();
    live.setInfo(INFO_WITHOUT_ANALYSIS);
    expect(history.status).toEqual({ kind: 'unavailable' });
    expect(pages.calls[1].signal.aborted).toBe(true);
    expect(history.rows).toEqual(rows);
    live.setInfo(INFO);
    expect(pages.open.map((call) => call.query.start_us)).toEqual([0, 1].map((i) => localDaySpan(DAYS[i], TZ).startUs));
  });

  it('leaves no request, timer or listener behind after dispose', async () => {
    const { pages, history, clock, calls, live } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery(camera({ days: 2 }));
    pages.network(0);
    await flush();
    const seen = calls.mock.calls.length;
    history.dispose();
    expect(clock.pending).toBe(0);
    expect(pages.open).toHaveLength(0);
    pages.ok(1, page(rowsOn(DAYS[1], 1)));
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), start_us: at(TODAY, 23) }))));
    history.setQuery(camera({ days: 5 }));
    await flush();
    expect(calls).toHaveBeenCalledTimes(seen);
    expect(pages.calls).toHaveLength(2);
  });
});

describe('IncidentHistory when a camera leaves the catalog', () => {
  const all = (want: HistoryQuery['want']): HistoryQuery => ({ filter: {}, days: DAYS, want });

  it('drops its rows from every cached filter, and keeps the other rows, the days loaded and their cursors', async () => {
    const { pages, history, live } = setup();
    // All cameras, today: a page with a cursor, rows of both cameras, enough for the two rows wanted.
    const both = [...rowsOn(TODAY, 2, { camera_id: CAM1 }), ...rowsOn(TODAY, 2, { camera_id: CAM2 })];
    history.setQuery(all({ rows: 2 }));
    pages.ok(0, page(both, 'next'));
    await flush();
    // CAM1 alone, under another key.
    history.setQuery(camera({ days: 1 }));
    const own = rowsOn(TODAY, 1, { camera_id: CAM1 });
    pages.ok(pages.calls.length - 1, page(own));
    await flush();
    history.setQuery(all({ rows: 2 }));
    const asked = pages.calls.length;

    live.setGoneCameras(new Set([CAM1]));
    expect(history.days[0].items.map((item) => item.camera_id)).toEqual([CAM2, CAM2]);
    expect(history.days[0].state).toBe('partial');
    expect(pages.calls).toHaveLength(asked);
    // The camera's own key holds none of its rows either.
    history.setQuery(camera({ days: 1 }));
    expect(history.days[0]).toMatchObject({ state: 'complete', items: [] });
    // The next page goes on from the cursor kept.
    history.setQuery(all({ rows: 10 }));
    expect(pages.open.map((call) => call.query)).toContainEqual(expect.objectContaining({ start_us: localDaySpan(TODAY, TZ).startUs, cursor: 'next' }));
  });

  it('does not write back the rows of a page still under way when it left', async () => {
    const { pages, history, live } = setup();
    history.setQuery(all({ days: 1 }));
    live.setGoneCameras(new Set([CAM1]));
    pages.ok(0, page([...rowsOn(TODAY, 1, { camera_id: CAM1 }), ...rowsOn(TODAY, 1, { camera_id: CAM2 })]));
    await flush();
    expect(history.days[0].items.map((item) => item.camera_id)).toEqual([CAM2]);
  });

  it('takes nothing of it from the mirror, and lists it again once it is back in the catalog', async () => {
    const { pages, history, live } = setup();
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    history.setQuery(all({ days: 1 }));
    pages.ok(0, page([]));
    await flush();
    live.setGoneCameras(new Set([CAM1]));
    const opened = openIncident({ id: nextId(), camera_id: CAM1, start_us: at(TODAY, 23) });
    live.setMirror(mirror.upsert(incidentEntry(opened)));
    await flush();
    expect(history.days[0].items).toEqual([]);
    live.setGoneCameras(new Set());
    const again = openIncident({ id: nextId(), camera_id: CAM1, start_us: at(TODAY, 23, 30) });
    live.setMirror(mirror.upsert(incidentEntry(again)));
    await flush();
    expect(history.days[0].items.map((item) => item.id)).toContain(again.id);
  });
});
