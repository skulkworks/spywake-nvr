import { describe, expect, it, vi } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery } from '../src/lib/sw/api';
import { Arrivals, IncidentHistory, LiveIncidents } from '../src/ui/events';
import { browserIncidentFilter, canStepFrom, classChoices, listDays, type BrowserFilters } from '../src/ui/events/browser';
import { EventsBrowserList, partOfDay } from '../src/ui/events/browser-list';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { setTimeFormat } from '../src/ui/time-format';
import { CAM1, CAM2, FakeClock, FakeFetch, FakeMirror, flush, incident, incidentEntry, INFO, nextId, openIncident } from './events-fakes';

const ZONE = 'America/Boise';
const TODAY = '2026-12-15';
const at = (day: number, hour: number, minute: number, second = 0) => localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, ZONE);
const NOW = at(15, 22, 0);
const CHOICES = classChoices(INFO.classes);
const page = (items: IncidentItem[], next_cursor: string | null = null): IncidentPage => ({ items, next_cursor });
const ended = (camera: string, startUs: number, classes = [1]) =>
  incident({ id: nextId(), camera_id: camera, kind: 'object', classes, start_us: startUs, end_us: startUs + 20_000_000, zone_ids: [] });

function setup(filters: BrowserFilters, pageRows = 100) {
  const clock = new FakeClock();
  const mirror = new FakeMirror();
  const fetchInc = new FakeFetch<string, IncidentItem>('IncidentItem');
  const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
  const live = new LiveIncidents({ info: INFO, fetchIncident: fetchInc.fetch, clock });
  live.setMirror(mirror.state);
  const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
  const arrivals = new Arrivals({ live });
  // The list reads the clock once each time it builds its rows.
  let builds = 0;
  const list = new EventsBrowserList({ live, history, arrivals, classes: INFO.classes, nowUs: () => { builds++; return NOW; }, pageRows });
  list.setQuery({ filter: browserIncidentFilter(filters, CHOICES), days: listDays(filters, TODAY) });
  return { list, live, history, arrivals, mirror, fetchPages, clock, builds: () => builds };
}

it('writes its rows again when the time format changes, and stops once disposed (CLOCK)', async () => {
  const s = setup({ days: [TODAY], classes: [], cams: [] });
  s.fetchPages.ok(0, page([ended(CAM1, at(15, 14, 29))]));
  await flush();
  expect(s.list.rows.map((row) => row.timeText)).toEqual(['14:29']);
  let told = 0;
  s.list.subscribe(() => { told++; });
  setTimeFormat('12h');
  expect(s.list.rows.map((row) => row.timeText)).toEqual(['2:29\u00a0PM']);
  expect(told).toBe(1);
  setTimeFormat('24h');
  expect(s.list.rows.map((row) => row.timeText)).toEqual(['14:29']);
  s.list.dispose();
  setTimeFormat('12h');
  setTimeFormat('24h');
  expect(told).toBe(2);
});

it('builds its rows once for an incident, a new query and a scroll, whoever else hears of it', async () => {
  const s = setup({ days: [TODAY], classes: [], cams: [] });
  s.fetchPages.ok(0, page([ended(CAM1, at(15, 14, 29))]));
  await flush();
  const builds = (change: () => void) => { const from = s.builds(); change(); return s.builds() - from; };
  expect(builds(() => s.list.setScrolledDown(true))).toBe(1);
  // Held back while scrolled down: the history and the arrivals change with it.
  expect(builds(() => s.live.setMirror(s.mirror.upsert(incidentEntry(openIncident({ camera_id: CAM1, start_us: at(15, 21, 0) })))))).toBe(1);
  expect(s.list.newEventCount).toBe(1);
  expect(builds(() => s.list.setScrolledDown(false))).toBe(1);
  expect(s.list.rows).toHaveLength(2);
  const filters = { days: [TODAY], classes: ['person'], cams: [] };
  s.list.setScrolledDown(true);
  s.live.setMirror(s.mirror.upsert(incidentEntry(openIncident({ camera_id: CAM1, start_us: at(15, 21, 30) }))));
  expect(builds(() => s.list.setQuery({ filter: browserIncidentFilter(filters, CHOICES), days: [TODAY] }))).toBe(1);
});

describe('a failed load (an error from the server)', () => {
  it('says the server failed while it tries again, until rows arrive; Retry now asks at once', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] });
    expect(s.list.failing).toBe(false);
    s.fetchPages.fail(0, 500);
    await flush();
    expect(s.list.loading).toBe(true);
    expect(s.list.failing).toBe(true);
    // A try under way still counts as failing: the words do not flicker between tries.
    s.clock.advance(10_000);
    await flush();
    expect(s.fetchPages.calls).toHaveLength(2);
    expect(s.list.failing).toBe(true);
    s.fetchPages.network(1);
    await flush();
    expect(s.list.failing).toBe(true);
    s.list.retry();
    await flush();
    expect(s.fetchPages.calls).toHaveLength(3);
    s.fetchPages.ok(2, page([ended(CAM1, at(15, 20, 5))]));
    await flush();
    expect(s.list.failing).toBe(false);
    expect(s.list.loading).toBe(false);
    expect(s.list.rows).toHaveLength(1);
  });

  it('a day the server refuses is an error until Try again asks for it once more', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] });
    s.fetchPages.fail(0, 400);
    await flush();
    expect(s.list.error).toBe(true);
    expect(s.list.failing).toBe(false);
    s.clock.advance(60_000);
    await flush();
    expect(s.fetchPages.calls).toHaveLength(1);
    s.list.retry();
    await flush();
    expect(s.fetchPages.calls).toHaveLength(2);
    expect(s.list.error).toBe(false);
    expect(s.list.loading).toBe(true);
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.error).toBe(false);
    expect(s.list.complete).toBe(true);
  });
});

describe('a refused next page', () => {
  it('keeps the rows already shown and their cursor, says some could not be loaded, and Try again asks for that cursor in place', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] }, 1);
    const first = ended(CAM1, at(15, 20, 5));
    s.fetchPages.ok(0, page([first], 'c1'));
    await flush();
    expect(s.list.rows).toHaveLength(1);
    expect(s.list.loadMore()).toBe(true);
    await flush();
    const asked = s.fetchPages.calls.length - 1;
    expect(s.fetchPages.calls[asked].query.cursor).toBe('c1');
    s.fetchPages.fail(asked, 400);
    await flush();
    // The row stays, with the error under it rather than in its place.
    expect(s.list.rows).toHaveLength(1);
    expect(s.list.error).toBe(true);
    expect(s.list.loading).toBe(false);
    s.list.retry();
    await flush();
    const again = s.fetchPages.calls.length - 1;
    expect(again).toBe(asked + 1);
    expect(s.fetchPages.calls[again].query.cursor).toBe('c1');
    expect(s.list.rows).toHaveLength(1);
    s.fetchPages.ok(again, page([ended(CAM2, at(15, 13, 0))]));
    await flush();
    expect(s.list.rows).toHaveLength(2);
    expect(s.list.error).toBe(false);
    expect(s.list.complete).toBe(true);
  });
});

describe('a refused reload keeps the whole visible list', () => {
  it('two days loaded, a mirror reset reloads them, and the newer day’s second page is refused: every row of both days stays, and Try again asks for that page from its cursor', async () => {
    const s = setup({ days: [TODAY, '2026-12-14'], classes: [], cams: [] }, 2);
    const call = (day: number, cursor?: string) => {
      const index = s.fetchPages.calls.findLastIndex((c) => c.query.start_us === at(day, 0, 0) && c.query.cursor === cursor);
      expect(index).toBeGreaterThanOrEqual(0);
      return index;
    };
    const [a, b, c, d] = [ended(CAM1, at(15, 20, 0)), ended(CAM2, at(15, 9, 0)), ended(CAM1, at(14, 18, 0)), ended(CAM2, at(14, 7, 0))];
    s.fetchPages.ok(call(15), page([a], 'c1'));
    s.fetchPages.ok(call(14), page([c, d]));
    await flush();
    s.fetchPages.ok(call(15, 'c1'), page([b]));
    await flush();
    const all = [a, b, c, d].map((item) => item.id);
    expect(s.list.rows.map((row) => row.id)).toEqual(all);
    expect(s.list.complete).toBe(true);

    // The reset reloads both days from their first pages, the old rows shown meanwhile.
    s.live.setMirror(s.mirror.reset([]));
    await flush();
    const reloads = s.fetchPages.calls.length;
    s.fetchPages.ok(call(15), page([a], 'r1'));
    s.fetchPages.ok(call(14), page([c, d]));
    await flush();
    expect(s.fetchPages.calls.length).toBeGreaterThan(reloads);
    s.fetchPages.fail(call(15, 'r1'), 400);
    await flush();
    expect(s.history.days.map((day) => day.state)).toEqual(['refused', 'complete']);
    expect(s.history.rows.map((row) => row.id)).toEqual(all);
    expect(s.list.rows.map((row) => row.id)).toEqual(all);
    expect(s.list.error).toBe(true);
    expect(s.list.loading).toBe(false);

    // Try again: the same reload cursor, in place, every row still shown while it is out.
    const before = s.fetchPages.calls.length;
    s.list.retry();
    await flush();
    expect(s.fetchPages.calls.length).toBe(before + 1);
    expect(s.fetchPages.calls[before].query).toMatchObject({ start_us: at(15, 0, 0), cursor: 'r1' });
    expect(s.list.rows.map((row) => row.id)).toEqual(all);
    expect(s.list.error).toBe(false);
    s.fetchPages.ok(before, page([b]));
    await flush();
    expect(s.list.rows.map((row) => row.id)).toEqual(all);
    expect(s.list.error).toBe(false);
    expect(s.list.complete).toBe(true);
    expect(s.history.days.map((day) => day.state)).toEqual(['complete', 'complete']);
  });
});

describe('the browser list', () => {
  it('splits one day into parts of the day, newest first, with counts', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] });
    expect(s.list.loading).toBe(true);
    expect(s.fetchPages.calls).toHaveLength(1);
    const q = s.fetchPages.calls[0].query;
    expect(q).toMatchObject({ kinds: 'camera,left_object,object,object_removed', order: 'desc', limit: 100 });
    expect(q.cameras).toBeUndefined();
    const rows = [ended(CAM1, at(15, 20, 5)), ended(CAM2, at(15, 13, 0)), ended(CAM1, at(15, 12, 0)), ended(CAM2, at(15, 8, 30)), ended(CAM1, at(15, 2, 0))];
    s.fetchPages.ok(0, page(rows));
    await flush();
    expect(s.list.loading).toBe(false);
    expect(s.list.complete).toBe(true);
    expect(s.list.sections.map((section) => [section.label, section.countText])).toEqual([
      ['Evening', '1 event'], ['Afternoon', '2 events'], ['Morning', '1 event'], ['Night', '1 event'],
    ]);
    expect(s.list.sections[0].key).toBe(`${TODAY}|evening`);
    expect(s.list.rows.map((row) => row.id)).toEqual(rows.map((row) => row.id));
    expect(s.list.rows[0].headline).toBe('Person');
  });

  it('splits several days by day, and asks only for days until the page is full', async () => {
    const filters: BrowserFilters = { days: [TODAY, '2026-12-14', '2026-12-12'], classes: ['animal'], cams: [CAM2] };
    const s = setup(filters, 2);
    // Two days at once (the history's two requests), the newest first.
    expect(s.fetchPages.calls).toHaveLength(2);
    expect(s.fetchPages.calls[0].query).toMatchObject({ cameras: CAM2, classes: '3', kinds: 'object', limit: 2, start_us: at(15, 0, 0) });
    expect(s.fetchPages.calls[1].query.start_us).toBe(at(14, 0, 0));
    s.fetchPages.ok(0, page([ended(CAM2, at(15, 9, 0), [305])]));
    s.fetchPages.ok(1, page([ended(CAM2, at(14, 18, 0), [3]), ended(CAM2, at(14, 7, 0), [3])], 'next'));
    await flush();
    // Today's one row left a request free while yesterday's was out, and the history used it for the last day.
    expect(s.fetchPages.calls[2].query.start_us).toBe(at(12, 0, 0));
    s.fetchPages.ok(2, page([]));
    await flush();
    expect(s.list.sections.map((section) => section.label)).toEqual(['Today', 'Yesterday']);
    expect(s.list.rows.map((row) => row.headline)).toEqual(['Deer', 'Animal', 'Animal']);
    expect(s.list.canLoadMore).toBe(true);
    expect(s.fetchPages.open).toHaveLength(0);
    // The next page: the cursor on the same day.
    expect(s.list.loadMore()).toBe(true);
    expect(s.list.loadingMore).toBe(true);
    expect(s.fetchPages.calls[3].query.cursor).toBe('next');
    s.fetchPages.ok(3, page([]));
    await flush();
    expect(s.list.complete).toBe(true);
    expect(s.list.canLoadMore).toBe(false);
  });

  it('↓ walks the rows and loads the next page past the last one, ↑ walks back', async () => {
    const s = setup({ days: 'all', classes: [], cams: [] }, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.stepSelection('older', null, () => {})).toEqual({ kind: 'pick', row: s.list.rows[0] });
    expect(s.list.stepSelection('older', first[0].id, () => {})).toMatchObject({ kind: 'pick', row: { id: first[1].id } });
    expect(s.list.stepSelection('newer', first[1].id, () => {})).toMatchObject({ kind: 'pick', row: { id: first[0].id } });
    expect(s.list.stepSelection('newer', first[0].id, () => {})).toEqual({ kind: 'none' });
    const picked: string[] = [];
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    const third = ended(CAM1, at(15, 8, 0));
    expect(s.fetchPages.calls[2].query.cursor).toBe('c1');
    s.fetchPages.ok(2, page([third]));
    await flush();
    expect(picked).toEqual([third.id]);
  });

  it('the player’s previous and next buttons are enabled exactly where ↑ and ↓ would go', async () => {
    const s = setup({ days: 'all', classes: [], cams: [] }, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    const can = (direction: 'older' | 'newer', id: string | null) => canStepFrom(s.list.rows, id, s.list.canLoadMore || s.list.loadingMore, direction);
    // At the newest row: nothing before it, and a row after it.
    expect(can('newer', first[0].id)).toBe(false);
    expect(can('older', first[0].id)).toBe(true);
    // At the last loaded row with another page to come: next is there, as ↓ asks for the page.
    expect(s.list.canLoadMore).toBe(true);
    expect(can('newer', first[1].id)).toBe(true);
    expect(can('older', first[1].id)).toBe(true);
    // Nothing selected: ↓ picks the newest row, ↑ has nothing to go back to.
    expect(can('newer', null)).toBe(false);
    expect(can('older', null)).toBe(true);
    // Every key agrees with its button.
    for (const direction of ['older', 'newer'] as const) {
      for (const id of [null, first[0].id, first[1].id]) {
        const key = s.list.stepSelection(direction, id, () => {});
        expect(can(direction, id), `${direction} from ${id}`).toBe(key.kind !== 'none');
        s.list.cancelPendingStep();
      }
    }
  });

  it('↓ and Next at the last row while a page is already on its way wait for it, as the first press does (review: Next enabled while loading)', async () => {
    const s = setup({ days: 'all', classes: [], cams: [] }, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    // A page asked for by the scroll, not by a key.
    expect(s.list.loadMore()).toBe(true);
    expect(s.list.loadingMore).toBe(true);
    const calls = s.fetchPages.calls.length;
    const picked: string[] = [];
    // The button is enabled, so the key it stands for waits for the page and asks for no other.
    expect(canStepFrom(s.list.rows, first[1].id, s.list.canLoadMore || s.list.loadingMore, 'older')).toBe(true);
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    expect(s.fetchPages.calls).toHaveLength(calls);
    const third = ended(CAM1, at(15, 8, 0));
    s.fetchPages.ok(s.fetchPages.calls.findIndex((call) => call.query.cursor === 'c1'), page([third]));
    await flush();
    expect(picked).toEqual([third.id]);
  });

  it('a second press while the first press’s page is on its way keeps the wait: the row is picked when it comes', async () => {
    const s = setup({ days: 'all', classes: [], cams: [] }, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(`first ${row.id}`))).toEqual({ kind: 'load-more' });
    const calls = s.fetchPages.calls.length;
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(`second ${row.id}`))).toEqual({ kind: 'load-more' });
    expect(s.fetchPages.calls).toHaveLength(calls);
    const third = ended(CAM1, at(15, 8, 0));
    s.fetchPages.ok(s.fetchPages.calls.findIndex((call) => call.query.cursor === 'c1'), page([third]));
    await flush();
    expect(picked).toEqual([`second ${third.id}`]);
  });

  // Eight days, the newest with a second page: after the second day answers, the newest day is partial, the rest
  // are still waiting and nothing is out, so a page that adds no row after the anchor would ask for more.
  const MANY_DAYS = { days: [TODAY, '2026-12-14', '2026-12-13', '2026-12-12', '2026-12-11', '2026-12-10', '2026-12-09', '2026-12-08'], classes: [], cams: [] } as unknown as BrowserFilters;
  /**
   * Answers each request still out, a few rounds over, with `rows` incidents of its own day (and no more pages), as a
   * server with a busy week would: enough rows that the list stops asking by itself while days still wait.
   */
  async function answerEverythingOut(s: ReturnType<typeof setup>, rows = 0) {
    for (let round = 0; round < 6; round++) {
      await flush();
      for (const call of s.fetchPages.open) {
        const start = call.query.start_us ?? 0;
        const items = Array.from({ length: rows }, (_, i) => ended(CAM1, start + (i + 1) * 600_000_000));
        s.fetchPages.ok(s.fetchPages.calls.indexOf(call), page(items, call.query.cursor === undefined && rows ? null : null));
      }
    }
    await flush();
  }

  async function lastRowOfPartialDay() {
    const s = setup(MANY_DAYS, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM2, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.canLoadMore).toBe(true);
    expect(s.fetchPages.open).toHaveLength(0);
    return { s, first };
  }

  it('a step waiting for a page is dropped when its anchor row leaves, and asks for nothing more', async () => {
    const { s, first } = await lastRowOfPartialDay();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    await flush();
    const asksMore = vi.spyOn(s.list, 'loadMore');
    // The anchor's camera leaves the catalog while its page is on its way: the list narrows in place.
    s.list.setQuery({ filter: { ...browserIncidentFilter(MANY_DAYS, CHOICES), removed: [CAM2] }, days: listDays(MANY_DAYS, TODAY) });
    expect(s.list.rows.map((row) => row.id)).toEqual([first[0].id]);
    // The pages land with rows of other cameras only, none after the anchor, enough that the list stops by itself.
    for (const call of s.fetchPages.open) {
      s.fetchPages.ok(s.fetchPages.calls.indexOf(call), page([ended(CAM1, at(15, 8, 0)), ended(CAM1, at(15, 7, 0)), ended(CAM1, at(15, 6, 0))], 'c2'));
    }
    await answerEverythingOut(s);
    expect(picked).toEqual([]);
    expect(asksMore).not.toHaveBeenCalled();
  });

  it('a step waiting for a page is dropped, not repeated through the hidden days, when a day’s next page is refused', async () => {
    const { s, first } = await lastRowOfPartialDay();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    await flush();
    const asksMore = vi.spyOn(s.list, 'loadMore');
    const index = s.fetchPages.calls.findIndex((call) => call.query.cursor === 'c1');
    s.fetchPages.fail(index, 400);
    await flush();
    await answerEverythingOut(s, 2);
    expect(s.list.rows).toHaveLength(2);
    expect(picked).toEqual([]);
    // The days after the refused one are held back, and no page is asked for on the step's behalf.
    expect(asksMore).not.toHaveBeenCalled();
  });

  it('a step whose anchor left with no row loaded is dropped, not answered by asking for a page: -1 is not the last row', async () => {
    const s = setup(MANY_DAYS, 2);
    const only = ended(CAM2, at(15, 10, 0));
    s.fetchPages.ok(0, page([only], 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', only.id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    await flush();
    // The camera leaves the catalog while its page is on its way: the only row goes.
    s.live.setGoneCameras(new Set([CAM2]));
    await flush();
    expect(s.list.rows).toHaveLength(0);
    // The list pumps the days on by itself while it has no rows, so the moment the step is looked at with nothing out and
    // more to come cannot be reached through the pages; it is put there, to see what the step does at that moment.
    const inner = s.list as unknown as { pendingStep: unknown; canLoadMoreValue: boolean; resolveStep(pending: boolean): void };
    expect(inner.pendingStep).not.toBeNull();
    inner.canLoadMoreValue = true;
    const asksMore = vi.spyOn(s.list, 'loadMore');
    inner.resolveStep(false);
    expect(asksMore).not.toHaveBeenCalled();
    expect(inner.pendingStep).toBeNull();
    expect(picked).toEqual([]);
  });

  it('Next is disabled at the last row once every page is in, and Previous at the first', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] }, 2);
    const rows = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(rows));
    await flush();
    expect(s.list.canLoadMore || s.list.loadingMore).toBe(false);
    const can = (direction: 'older' | 'newer', id: string | null) => canStepFrom(s.list.rows, id, s.list.canLoadMore || s.list.loadingMore, direction);
    expect(can('older', rows[1].id)).toBe(false);
    expect(can('newer', rows[1].id)).toBe(true);
    expect(can('newer', rows[0].id)).toBe(false);
    expect(can('older', rows[0].id)).toBe(true);
    // A selection no row holds (a day not listed): next goes to the first row, previous nowhere.
    expect(can('older', 'not-listed')).toBe(true);
    expect(can('newer', 'not-listed')).toBe(false);
  });

  it('a ↓ waiting for the next page is cancelled: its row is never picked', async () => {
    const s = setup({ days: 'all', classes: [], cams: [] }, 2);
    const first = [ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))];
    s.fetchPages.ok(0, page(first, 'c1'));
    s.fetchPages.ok(1, page([]));
    await flush();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', first[1].id, (row) => picked.push(row.id))).toEqual({ kind: 'load-more' });
    s.list.cancelPendingStep();
    s.fetchPages.ok(2, page([ended(CAM1, at(15, 8, 0))]));
    await flush();
    expect(s.list.rows).toHaveLength(3);
    expect(picked).toEqual([]);
  });

  it('holds new events back while scrolled down and counts them for the pill', async () => {
    const s = setup({ days: [TODAY], classes: ['person'], cams: [] });
    s.fetchPages.ok(0, page([ended(CAM1, at(15, 10, 0))]));
    await flush();
    s.list.setScrolledDown(true);
    const arriving = openIncident({ id: nextId(), camera_id: CAM2, kind: 'object', classes: [1], start_us: at(15, 21, 59), zone_ids: [] });
    const vehicle = openIncident({ id: nextId(), camera_id: CAM2, kind: 'object', classes: [2], start_us: at(15, 21, 58), zone_ids: [] });
    s.live.setMirror(s.mirror.upsert(incidentEntry(arriving), incidentEntry(vehicle)));
    await flush();
    expect(s.list.newEventCount).toBe(1);
    expect(s.list.rows).toHaveLength(1);
    s.list.revealNewEvents();
    expect(s.list.newEventCount).toBe(0);
    expect(s.list.rows.map((row) => row.id)).toEqual([arriving.id, s.list.rows[1].id]);
    expect(s.list.rows[0].active).toBe(true);
    expect(s.list.hasActive).toBe(true);
  });

  it('the pill counts only arrivals on the days chosen', async () => {
    const s = setup({ days: ['2026-12-14'], classes: [], cams: [] });
    s.fetchPages.ok(0, page([ended(CAM1, at(14, 10, 0))]));
    await flush();
    s.list.setScrolledDown(true);
    // Today's arrival is not on the list's day: no pill for it.
    const today = openIncident({ id: nextId(), camera_id: CAM2, kind: 'object', classes: [1], start_us: at(15, 21, 59), zone_ids: [] });
    s.live.setMirror(s.mirror.upsert(incidentEntry(today)));
    await flush();
    expect(s.list.newEventCount).toBe(0);
    expect(s.list.rows.map((row) => row.id)).not.toContain(today.id);
  });

  it('a new query starts again at one page; the same query changes nothing', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] }, 2);
    s.fetchPages.ok(0, page([ended(CAM1, at(15, 10, 0)), ended(CAM1, at(15, 9, 0))], 'c'));
    await flush();
    s.list.loadMore();
    expect(s.list.wantedRows).toBe(4);
    s.list.setQuery({ filter: browserIncidentFilter({ days: [TODAY], classes: [], cams: [] }, CHOICES), days: [TODAY] });
    expect(s.list.wantedRows).toBe(4);
    s.list.setQuery({ filter: browserIncidentFilter({ days: [TODAY], classes: ['vehicle'], cams: [] }, CHOICES), days: [TODAY] });
    expect(s.list.wantedRows).toBe(2);
    expect(s.list.loading).toBe(true);
    // Restoring a list's extent (back from the camera view) asks for its pages at once.
    s.list.setQuery({ filter: browserIncidentFilter({ days: [TODAY], classes: ['vehicle'], cams: [] }, CHOICES), days: [TODAY] }, 3);
    expect(s.list.wantedRows).toBe(6);
  });

  it('drops a camera that left the catalog at once, keeping its extent, its place and its cursor, without asking again', async () => {
    const all: BrowserFilters = { days: [TODAY], classes: [], cams: [] };
    const s = setup(all, 3);
    const rows = [ended(CAM1, at(15, 10, 0)), ended(CAM2, at(15, 9, 0)), ended(CAM1, at(15, 8, 0))];
    s.fetchPages.ok(0, page(rows, 'c'));
    await flush();
    s.list.setScrolledDown(true);
    expect(s.list.rows.map((row) => row.cameraId)).toEqual([CAM1, CAM2, CAM1]);
    const asked = s.fetchPages.calls.length;
    let told = 0;
    s.list.subscribe(() => { told++; });
    s.list.setQuery({ filter: browserIncidentFilter(all, CHOICES, 'faint', new Set([CAM2])), days: [TODAY] });
    // At once: the rows go, with no skeleton, and the list stays scrolled down.
    expect(told).toBeGreaterThan(0);
    expect(s.list.rows.map((row) => row.id)).toEqual([rows[0].id, rows[2].id]);
    expect(s.list.loading).toBe(false);
    expect(s.list.scrolledDown).toBe(true);
    // The page is a row short now, so the list goes on from the same cursor, with the same request (the left-out
    // camera is never sent); nothing is asked again from the top.
    expect(s.fetchPages.calls).toHaveLength(asked + 1);
    const next = s.fetchPages.calls[asked].query;
    expect(next.cursor).toBe('c');
    expect(next.cameras).toBeUndefined();
    // A row of that camera arriving late in a page (asked before the removal) is left out too.
    s.fetchPages.ok(asked, page([ended(CAM2, at(15, 7, 0)), ended(CAM1, at(15, 6, 0))]));
    await flush();
    expect(s.list.rows.every((row) => row.cameraId === CAM1)).toBe(true);
    expect(s.list.rows).toHaveLength(3);
  });

  it('a mirror incident of a camera that left the catalog is not added', async () => {
    const all: BrowserFilters = { days: [TODAY], classes: [], cams: [] };
    const s = setup(all);
    s.fetchPages.ok(0, page([ended(CAM1, at(15, 10, 0))]));
    await flush();
    s.list.setQuery({ filter: browserIncidentFilter(all, CHOICES, 'faint', new Set([CAM2])), days: [TODAY] });
    const late = openIncident({ id: nextId(), camera_id: CAM2, kind: 'object', classes: [1], start_us: at(15, 11, 0), zone_ids: [] });
    s.live.setMirror(s.mirror.upsert(incidentEntry(late)));
    await flush();
    expect(s.list.rows.map((row) => row.cameraId)).toEqual([CAM1]);
  });

  it('says the list failed when a day is refused', async () => {
    const s = setup({ days: [TODAY], classes: [], cams: [] });
    s.fetchPages.fail(0, 400);
    await flush();
    expect(s.list.error).toBe(true);
    expect(s.list.loading).toBe(false);
    expect(s.list.rows).toHaveLength(0);
  });

  it('places a time in its part of the day in the server’s zone', () => {
    expect(partOfDay(at(15, 5, 59), ZONE)).toBe('night');
    expect(partOfDay(at(15, 6, 0), ZONE)).toBe('morning');
    expect(partOfDay(at(15, 12, 0), ZONE)).toBe('afternoon');
    expect(partOfDay(at(15, 18, 0), ZONE)).toBe('evening');
    expect(partOfDay(at(15, 23, 59), ZONE)).toBe('evening');
  });
});
