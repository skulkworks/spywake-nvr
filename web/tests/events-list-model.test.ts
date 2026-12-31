import { describe, expect, it } from 'vitest';
import infoFixture from '../../crates/sw-api/fixtures/info.json';
import type { IncidentItem, IncidentPage, IncidentsQuery, Zone } from '../src/lib/sw/api';
import {
  activeDurationText,
  Arrivals,
  buildEventRows,
  CameraEventsList,
  classNamesMap,
  classParents,
  emptyFilterMessage,
  eventHeadline,
  EVENTS_LOAD_ERROR_MESSAGE,
  eventTags,
  groupRowsByDay,
  IncidentHistory,
  INITIAL_LIST_DAYS,
  LiveIncidents,
  MAX_LIST_DAYS,
  NEW_EVENT_WASH_MS,
  NO_EVENTS_MESSAGE,
  NO_EVENTS_MESSAGE_WITH_MOTION,
  noEventsMessage,
  PAGE_MORE_DAYS,
  rowAccessibleName,
  rowDurationText,
} from '../src/ui/events';
import { incidentToTimelineEvent } from '../src/ui/timeline/track-events';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { setTimeFormat } from '../src/ui/time-format';
import { MIN_US, SEC_US } from '../src/ui/timeline/units';
import { CAM1, CAM2, FakeClock, FakeFetch, FakeMirror, flush, incident, incidentEntry, INFO, nextId } from './events-fakes';

const ZONE = 'America/Boise'; // UTC-7 in December
const CLASSES = [
  ...INFO.classes,
  { code: 101, name: 'cyclist', parent: 1 },
  { code: 201, name: 'car', parent: 2 },
  { code: 205, name: 'truck', parent: 2 },
  { code: 306, name: 'mountain lion', parent: 3 },
  { code: 4, name: 'package', parent: null },
];
const PARENTS = classParents(CLASSES);
const NAMES = classNamesMap(CLASSES);

const ZONE_STEPS = '00000000-0000-4000-8000-000000000010';
const ZONE_FENCE = '00000000-0000-4000-8000-000000000011';
const ZONE_MISSING = '00000000-0000-4000-8000-000000000012';

function boiseUs(year: number, month: number, day: number, hour: number, minute: number, second = 0): number {
  return localDateTimeToUtcUs({ year, month, day }, hour, minute, second, ZONE);
}

// Reference "now": 2026-12-15 14:30:00 in America/Boise.
const NOW = boiseUs(2026, 12, 15, 14, 30, 0);

const ZONES = new Map<string, Pick<Zone, 'name'>>([
  [ZONE_STEPS, { name: 'Porch steps' }],
  [ZONE_FENCE, { name: 'Fence line' }],
]);

const page = (items: IncidentItem[], next_cursor: string | null = null): IncidentPage => ({ items, next_cursor });

describe('event headlines and tags', () => {
  it.each([
    ['person, no zone', { kind: 'object', classes: [1], zone_ids: [] }, 'Person'],
    ['person with known zone', { kind: 'object', classes: [1], zone_ids: [ZONE_STEPS] }, 'Person · Porch steps'],
    ['person with unknown zone falls back to class alone', { kind: 'object', classes: [1], zone_ids: [ZONE_MISSING] }, 'Person'],
    ['animal species (deer) uses species name, not Animal', { kind: 'object', classes: [305], zone_ids: [] }, 'Deer'],
    ['animal parent + species uses species name with zone', { kind: 'object', classes: [3, 305], zone_ids: [ZONE_FENCE] }, 'Deer · Fence line'],
    ['multi-word species (mountain lion)', { kind: 'object', classes: [306], zone_ids: [ZONE_FENCE] }, 'Mountain lion · Fence line'],
    ['generic animal without species', { kind: 'object', classes: [3], zone_ids: [] }, 'Animal'],
    ['vehicle', { kind: 'object', classes: [2], zone_ids: [ZONE_STEPS] }, 'Vehicle · Porch steps'],
    ['person + vehicle prefers top priority class (person)', { kind: 'object', classes: [2, 1], zone_ids: [ZONE_STEPS] }, 'Person · Porch steps'],
    ['first zone wins when multiple zones are present', { kind: 'object', classes: [1], zone_ids: [ZONE_STEPS, ZONE_FENCE] }, 'Person · Porch steps'],
    ['unknown class code with a server name', { kind: 'object', classes: [4], zone_ids: [] }, 'Package'],
    ['code 0 unknown', { kind: 'object', classes: [0], zone_ids: [] }, 'Unknown'],
    ['plain motion', { kind: 'motion', classes: [], zone_ids: [] }, 'Motion'],
    ['plain motion with zone', { kind: 'motion', classes: [], zone_ids: [ZONE_STEPS] }, 'Motion · Porch steps'],
    ['left object', { kind: 'left_object', classes: [], zone_ids: [] }, 'Left object'],
    ['left object with a person', { kind: 'left_object', classes: [], zone_ids: [], with_person: true }, 'Left object · with a person'],
    ['left object with zone', { kind: 'left_object', classes: [], zone_ids: [ZONE_STEPS], with_person: false }, 'Left object · Porch steps'],
    ['left object with a person and zone', { kind: 'left_object', classes: [], zone_ids: [ZONE_STEPS], with_person: true }, 'Left object · with a person · Porch steps'],
    ['object removed', { kind: 'object_removed', classes: [], zone_ids: [] }, 'Object removed'],
    ['object removed with a person and zone', { kind: 'object_removed', classes: [], zone_ids: [ZONE_STEPS], with_person: true }, 'Object removed · with a person · Porch steps'],
  ] as const)('%s -> %s', (_, item, expected) => {
    expect(eventHeadline(item, NAMES, PARENTS, ZONES)).toBe(expected);
  });

  it('names cyclists and kinds of vehicle, and a plain person beside a cyclist as somebody else', () => {
    const headline = (classes: number[]) => eventHeadline({ kind: 'object', classes, zone_ids: [] }, NAMES, PARENTS, ZONES);
    const tags = (classes: number[]) => eventTags({ kind: 'object', classes }, NAMES, PARENTS).map((tag) => `${tag.cls} ${tag.label}`);
    expect(headline([101])).toBe('Cyclist');
    expect(headline([205])).toBe('Truck');
    expect(headline([1, 101])).toBe('Person');
    expect(tags([101, 201])).toEqual(['person Cyclist', 'vehicle Car']);
    expect(tags([1, 101])).toEqual(['person Person', 'person Cyclist']);
    // A kind `/info` does not list has its class's name.
    expect(headline([299])).toBe('Vehicle');
  });

  it('builds class tags in priority order and uses species name for animals', () => {
    expect(eventTags({ kind: 'object', classes: [305, 1, 2, 3] }, NAMES, PARENTS)).toEqual([
      { cls: 'person', label: 'Person' },
      { cls: 'vehicle', label: 'Vehicle' },
      { cls: 'animal', label: 'Deer' },
    ]);
    expect(eventTags({ kind: 'motion', classes: [] }, NAMES, PARENTS)).toEqual([
      { cls: 'motion', label: 'Motion' },
    ]);
    expect(eventTags({ kind: 'left_object', classes: [] }, NAMES, PARENTS)).toEqual([
      { cls: 'left_object', label: 'Left object' },
    ]);
    expect(eventTags({ kind: 'object_removed', classes: [] }, NAMES, PARENTS)).toEqual([
      { cls: 'left_object', label: 'Object removed' },
    ]);
  });
});

describe('rows, shared-minute seconds, day sections across midnight, and active duration', () => {
  it('orders newest first, shows seconds only for shared minutes, and places a 23:30–00:15 event on its start day', () => {
    const tTodaySameMinA = boiseUs(2026, 12, 15, 12, 47, 42);
    const tTodaySameMinB = boiseUs(2026, 12, 15, 12, 47, 10);
    const tTodayAlone = boiseUs(2026, 12, 15, 11, 15, 29);
    // Starts yesterday 23:30, ends today 00:15 (45 min): must appear under Yesterday only!
    const tCrossMidnight = boiseUs(2026, 12, 14, 23, 30, 0);
    const tOlder = boiseUs(2026, 12, 12, 8, 5, 19);

    const idA = nextId(), idB = nextId(), idC = nextId(), idCross = nextId(), idOld = nextId();
    const items: IncidentItem[] = [
      incident({ id: idA, start_us: tTodaySameMinA, end_us: tTodaySameMinA + 98 * SEC_US, classes: [1], zone_ids: [ZONE_STEPS] }),
      // Another camera's: one camera's incidents this close are one row (groups.ts), two cameras' share the minute.
      incident({ id: idB, camera_id: CAM2, start_us: tTodaySameMinB, end_us: tTodaySameMinB + 25 * SEC_US, classes: [2], zone_ids: [] }),
      incident({ id: idC, start_us: tTodayAlone, end_us: tTodayAlone + 120 * SEC_US, classes: [305], zone_ids: [] }),
      incident({ id: idCross, start_us: tCrossMidnight, end_us: tCrossMidnight + 45 * MIN_US, classes: [1], zone_ids: [] }),
      incident({ id: idOld, start_us: tOlder, end_us: tOlder + 60 * SEC_US, classes: [3], zone_ids: [] }),
    ];

    const rows = buildEventRows(items, { timeZone: ZONE, classes: CLASSES, parents: PARENTS, zones: ZONES });
    expect(rows.map((r) => [r.id, r.timeText, r.durationText, r.dayKey])).toEqual([
      [idA, '12:47:42', '1m 38s', '2026-12-15'],
      [idB, '12:47:10', '25s', '2026-12-15'],
      [idC, '11:15', '2m', '2026-12-15'],
      [idCross, '23:30', '45m', '2026-12-14'],
      [idOld, '08:05', '1m', '2026-12-12'],
    ]);

    const sections = groupRowsByDay(rows, NOW, ZONE);
    // 2026-12-13 had no events and gets no section.
    expect(sections.map((s) => ({ key: s.key, label: s.label, count: s.count, countText: s.countText, ids: s.rows.map((r) => r.id) }))).toEqual([
      { key: '2026-12-15', label: 'Today', count: 3, countText: '3 events', ids: [idA, idB, idC] },
      { key: '2026-12-14', label: 'Yesterday', count: 1, countText: '1 event', ids: [idCross] },
      { key: '2026-12-12', label: 'Sat 12 Dec', count: 1, countText: '1 event', ids: [idOld] },
    ]);
  });

  it('formats active event duration live without rebuilding rows, and builds accessible names', () => {
    const start = NOW - 12 * SEC_US;
    const [activeRow] = buildEventRows([incident({ id: nextId(), start_us: start, end_us: null, classes: [1], zone_ids: [ZONE_STEPS] })], {
      timeZone: ZONE, classes: CLASSES, parents: PARENTS, zones: ZONES,
    });
    expect(activeRow.active).toBe(true);
    expect(activeRow.durationUs).toBeNull();
    expect(activeDurationText(activeRow.startUs, NOW)).toBe('12s');
    expect(rowDurationText(activeRow, NOW + 5 * SEC_US)).toBe('17s');
    // Active row keeps a stable accessible name (no ticking duration that would re-announce every second).
    expect(rowAccessibleName(activeRow)).toBe('Person · Porch steps, started 14:29, now');

    const [endedRow] = buildEventRows([incident({ id: nextId(), start_us: start, end_us: start + 45 * SEC_US, classes: [2], zone_ids: [] })], {
      timeZone: ZONE, classes: CLASSES, parents: PARENTS, zones: ZONES,
    });
    expect(rowAccessibleName(endedRow)).toBe('Vehicle, 14:29, 45s');
  });

  it.each([
    ['Front porch', ['vehicle'], 2, 'No vehicles on Front porch in the last 2 days.'],
    ['Front porch', ['person', 'animal'], 5, 'No people or animals on Front porch in the last 5 days.'],
    ['Driveway', ['person', 'vehicle', 'animal'], 30, 'No people, vehicles or animals on Driveway in the last 30 days.'],
  ] as const)('emptyFilterMessage: %s %j (%i days)', (cam, classes, days, expected) => {
    expect(emptyFilterMessage(cam, classes, days)).toBe(expected);
  });
});

describe('CameraEventsList paging, filters, plain motion, arrivals pill, and stepping', () => {
  function setup(opts: { plainMotion?: 'faint' | 'listed' | 'hidden'; includeCamera?: boolean; now?: number; reducedMotion?: boolean; classes?: typeof CLASSES | null; infoClasses?: typeof CLASSES } = {}) {
    let now = opts.now ?? NOW;
    const clock = new FakeClock();
    const mirror = new FakeMirror();
    const fetchInc = new FakeFetch<string, IncidentItem>('IncidentItem');
    const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const live = new LiveIncidents({ info: { ...INFO, classes: opts.infoClasses ?? CLASSES }, fetchIncident: fetchInc.fetch, clock });
    live.setMirror(mirror.state);
    const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
    const arrivals = new Arrivals({ live });
    const list = new CameraEventsList({
      cameraId: CAM1,
      cameraName: 'Front porch',
      live,
      history,
      arrivals,
      classes: opts.classes === null ? undefined : (opts.classes ?? CLASSES),
      zones: ZONES,
      plainMotion: opts.plainMotion,
      includeCamera: opts.includeCamera,
      nowUs: () => now,
      clock,
      reducedMotion: opts.reducedMotion,
    });
    let notifications = 0;
    list.subscribe(() => { notifications++; });
    return {
      list, live, history, arrivals, mirror, clock, fetchInc, fetchPages,
      setNow: (v: number) => { now = v; },
      get notifications() { return notifications; },
      resetNotifications: () => { notifications = 0; },
      dispose: () => { list.dispose(); arrivals.dispose(); history.dispose(); live.dispose(); },
    };
  }

  it('writes its rows again when the time format changes (CLOCK)', async () => {
    const s = setup();
    const start = boiseUs(2026, 12, 15, 14, 29);
    s.fetchPages.ok(0, page([incident({ id: nextId(), start_us: start, end_us: start + 30 * SEC_US })]));
    await flush();
    const times = () => s.list.rows.map((row) => row.timeText);
    expect(times()).toEqual(['14:29']);
    s.resetNotifications();
    setTimeFormat('12h');
    expect(times()).toEqual(['2:29\u00a0PM']);
    expect(s.notifications).toBe(1);
    setTimeFormat('24h');
    expect(times()).toEqual(['14:29']);
    s.dispose();
  });

  it('loads 2 days first, then 3 more at a time up to 30, and stops at 30', async () => {
    const s = setup();
    expect(s.list.loadedDays).toBe(INITIAL_LIST_DAYS);
    expect(s.list.loading).toBe(true);
    expect(s.fetchPages.calls).toHaveLength(2);
    // Default plainMotion ('faint') asks for object, left_object and object_removed incidents.
    expect(s.fetchPages.calls[0].query.kinds).toBe('left_object,object,object_removed');

    const tToday = boiseUs(2026, 12, 15, 10, 0);
    const tYest = boiseUs(2026, 12, 14, 18, 0);
    const idToday = nextId();
    const idYest = nextId();
    s.fetchPages.ok(0, page([incident({ id: idToday, start_us: tToday, end_us: tToday + 30 * SEC_US })]));
    s.fetchPages.ok(1, page([incident({ id: idYest, start_us: tYest, end_us: tYest + 45 * SEC_US })]));
    await flush();

    expect(s.list.loading).toBe(false);
    expect(s.list.canLoadMore).toBe(true);
    expect(s.list.rows.map((r) => r.id)).toEqual([idToday, idYest]);
    expect(s.list.sections.map((sec) => sec.label)).toEqual(['Today', 'Yesterday']);

    // Page 3 more days at a time up to 30.
    const expectedSteps: number[] = [];
    for (let d = INITIAL_LIST_DAYS + PAGE_MORE_DAYS; d < MAX_LIST_DAYS; d += PAGE_MORE_DAYS) expectedSteps.push(d);
    expectedSteps.push(MAX_LIST_DAYS);

    for (const target of expectedSteps) {
      expect(s.list.loadMore()).toBe(true);
      expect(s.list.loadedDays).toBe(target);
      expect(s.list.loadingMore).toBe(true);
      while (s.fetchPages.open.length > 0) {
        const idx = s.fetchPages.calls.indexOf(s.fetchPages.open[0]);
        s.fetchPages.ok(idx, page([]));
        await flush();
      }
      expect(s.list.loadingMore).toBe(false);
    }

    expect(s.list.loadedDays).toBe(MAX_LIST_DAYS);
    expect(s.list.canLoadMore).toBe(false);
    expect(s.list.loadMore()).toBe(false);
    s.dispose();
  });

  it('keeps loading until all 30 days are empty before showing no-events or no-matches, and reports load errors instead of reachedEnd', async () => {
    const s = setup();
    const drainAll = async () => {
      while (s.fetchPages.open.length > 0) {
        s.fetchPages.ok(s.fetchPages.calls.indexOf(s.fetchPages.open[0]), page([]));
        await flush();
      }
    };
    await drainAll();
    // Only 2 days loaded and empty: keep skeleton loading, do not claim "No events yet" yet!
    expect(s.list.loadedDays).toBe(2);
    expect(s.list.loading).toBe(true);
    expect(s.list.canLoadMore).toBe(true);
    expect(s.list.reachedEnd).toBe(false);
    expect(s.list.emptyState).toEqual({ kind: 'none' });

    // Page all the way to 30 days (as automatic paging does).
    while (s.list.loadMore()) await drainAll();
    expect(s.list.loadedDays).toBe(MAX_LIST_DAYS);
    expect(s.list.loading).toBe(false);
    expect(s.list.reachedEnd).toBe(true);
    expect(s.list.emptyState).toEqual({ kind: 'no-events', message: NO_EVENTS_MESSAGE });

    // Select Vehicles chip -> queries classes=2, kinds=object, keeps loadedDays=30.
    s.list.toggleClass('vehicle');
    expect(s.list.selectedClasses).toEqual(['vehicle']);
    const q = s.fetchPages.calls.at(-1)!.query;
    expect(q.classes).toBe('2');
    expect(q.kinds).toBe('object');
    await drainAll();
    expect(s.list.emptyState).toEqual({
      kind: 'no-matches',
      message: 'No vehicles on Front porch in the last 30 days.',
    });

    // Clear filters restores unfiltered 30-day state (cached from earlier).
    s.list.clearClasses();
    expect(s.list.selectedClasses).toEqual([]);
    expect(s.list.emptyState).toEqual({ kind: 'no-events', message: NO_EVENTS_MESSAGE });
    // The words stay true for the plain motion setting: with motion listed, movement is an event too.
    s.list.setPlainMotion('listed');
    await drainAll();
    expect(s.list.emptyState).toEqual({ kind: 'no-events', message: NO_EVENTS_MESSAGE_WITH_MOTION });
    s.list.setPlainMotion('hidden');
    await drainAll();
    expect(s.list.emptyState).toEqual({ kind: 'no-events', message: NO_EVENTS_MESSAGE });
    expect(['faint', 'listed', 'hidden'].map((setting) => noEventsMessage(setting as 'faint')))
      .toEqual([NO_EVENTS_MESSAGE, NO_EVENTS_MESSAGE_WITH_MOTION, NO_EVENTS_MESSAGE]);
    s.dispose();

    // Stopped history (404): never reports reachedEnd; exposes loadError and error empty state.
    const sErr = setup();
    sErr.fetchPages.fail(0, 404);
    await flush();
    expect(sErr.list.reachedEnd).toBe(false);
    expect(sErr.list.canLoadMore).toBe(false);
    expect(sErr.list.loadError).toBe(EVENTS_LOAD_ERROR_MESSAGE);
    expect(sErr.list.emptyState).toEqual({ kind: 'error', message: EVENTS_LOAD_ERROR_MESSAGE });
    sErr.dispose();

    // Partially loaded rows followed by a stopped/refused older day: rows stay visible, reachedEnd stays false, loadError set.
    const sPartial = setup();
    const tToday = boiseUs(2026, 12, 15, 10, 0);
    sPartial.fetchPages.ok(0, page([incident({ id: nextId(), start_us: tToday, end_us: tToday + 10 * SEC_US })]));
    sPartial.fetchPages.fail(1, 400);
    await flush();
    expect(sPartial.list.rows).toHaveLength(1);
    expect(sPartial.list.reachedEnd).toBe(false);
    expect(sPartial.list.loadError).toBe(EVENTS_LOAD_ERROR_MESSAGE);
    sPartial.dispose();
  });

  it('asks for motion along with object and left-object kinds when plainMotion is "listed"', async () => {
    const s = setup({ plainMotion: 'listed' });
    expect(s.fetchPages.calls[0].query.kinds).toBe('left_object,motion,object,object_removed');
    const t = boiseUs(2026, 12, 15, 11, 0);
    const idMotion = nextId();
    s.fetchPages.ok(0, page([incident({ id: idMotion, kind: 'motion', classes: [], zone_ids: [], start_us: t, end_us: t + 10 * SEC_US })]));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.rows.map((r) => [r.id, r.headline])).toEqual([[idMotion, 'Motion']]);

    s.list.setPlainMotion('faint');
    expect(s.fetchPages.calls.at(-1)!.query.kinds).toBe('left_object,object,object_removed');
    s.dispose();
  });

  it('adds a new event at the top with fresh orange wash when at top, and holds it behind the pill when scrolled down', async () => {
    const s = setup();
    const t1 = boiseUs(2026, 12, 15, 12, 0);
    const existing = incident({ id: nextId(), start_us: t1, end_us: t1 + 30 * SEC_US });
    s.fetchPages.ok(0, page([existing]));
    s.fetchPages.ok(1, page([]));
    await flush();

    // At the top: new event appears immediately with fresh: true.
    const t2 = boiseUs(2026, 12, 15, 12, 5);
    const openAtTop = incident({ id: nextId(), start_us: t2, end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(openAtTop)));
    expect(s.list.rows.map((r) => [r.id, r.fresh, r.active])).toEqual([
      [openAtTop.id, true, true],
      [existing.id, false, false],
    ]);
    expect(s.list.newEventCount).toBe(0);
    expect(s.list.hasActive).toBe(true);

    // Ticking server now does NOT rebuild rows or notify subscribers.
    const rowsRef = s.list.rows;
    const sectionsRef = s.list.sections;
    s.resetNotifications();
    s.setNow(NOW + 5 * SEC_US);
    expect(s.list.rows).toBe(rowsRef);
    expect(s.list.sections).toBe(sectionsRef);
    expect(s.notifications).toBe(0);
    expect(rowDurationText(s.list.rows[0], NOW + 5 * SEC_US)).toBe(activeDurationText(t2, NOW + 5 * SEC_US));

    // Scroll down: list does NOT move when two new events open; pill count grows 1 -> 2.
    s.list.setScrolledDown(true);
    const frozenRows = s.list.rows;
    const t3 = boiseUs(2026, 12, 15, 12, 10);
    const t4 = boiseUs(2026, 12, 15, 12, 12);
    const held1 = incident({ id: nextId(), start_us: t3, end_us: null });
    const held2 = incident({ id: nextId(), start_us: t4, end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(held1)));
    expect(s.list.rows).toBe(frozenRows);
    expect(s.list.newEventCount).toBe(1);
    s.live.setMirror(s.mirror.upsert(incidentEntry(held2)));
    expect(s.list.rows).toBe(frozenRows);
    expect(s.list.newEventCount).toBe(2);

    // Using the pill reveals both at the top with fresh: true and clears the count.
    s.list.revealNewEvents();
    expect(s.list.newEventCount).toBe(0);
    expect(s.list.scrolledDown).toBe(false);
    expect(s.list.rows.map((r) => [r.id, r.fresh])).toEqual([
      [held2.id, true],
      [held1.id, true],
      [openAtTop.id, true],
      [existing.id, false],
    ]);
    s.dispose();
  });

  it('steps selection across day sections with ArrowDown/ArrowUp and loads more at the end', async () => {
    const s = setup();
    const t1 = boiseUs(2026, 12, 15, 13, 0);
    const t2 = boiseUs(2026, 12, 14, 15, 0);
    const r1 = nextId(), r2 = nextId(), r3 = nextId();
    s.fetchPages.ok(0, page([incident({ id: r1, start_us: t1, end_us: t1 + 20 * SEC_US })]));
    s.fetchPages.ok(1, page([incident({ id: r2, start_us: t2, end_us: t2 + 20 * SEC_US })]));
    await flush();

    // Nothing selected: ↑ does nothing, ↓ picks newest row.
    expect(s.list.stepSelection('newer', null)).toEqual({ kind: 'none' });
    const first = s.list.stepSelection('older', null);
    expect(first.kind).toBe('pick');
    if (first.kind === 'pick') expect(first.row.id).toBe(r1);

    // From newest: ↑ does nothing, ↓ crosses into Yesterday's row.
    expect(s.list.stepSelection('newer', r1)).toEqual({ kind: 'none' });
    const second = s.list.stepSelection('older', r1);
    expect(second.kind).toBe('pick');
    if (second.kind === 'pick') expect(second.row.id).toBe(r2);

    // From Yesterday: ↑ returns to Today's row.
    const backUp = s.list.stepSelection('newer', r2);
    expect(backUp.kind).toBe('pick');
    if (backUp.kind === 'pick') expect(backUp.row.id).toBe(r1);

    // At the end of loaded rows: ↓ triggers loadMore (2 -> 5 days).
    expect(s.list.stepSelection('older', r2)).toEqual({ kind: 'load-more' });
    expect(s.list.loadedDays).toBe(5);
    const t3 = boiseUs(2026, 12, 13, 9, 0);
    s.fetchPages.ok(2, page([incident({ id: r3, start_us: t3, end_us: t3 + 20 * SEC_US })]));
    while (s.fetchPages.open.length > 0) {
      s.fetchPages.ok(s.fetchPages.calls.indexOf(s.fetchPages.open[0]), page([]));
      await flush();
    }
    const third = s.list.stepSelection('older', r2);
    expect(third.kind).toBe('pick');
    if (third.kind === 'pick') expect(third.row.id).toBe(r3);
    s.dispose();
  });

  it('expands loadedDays via ensureDayLoaded when a mark from an older day is picked', async () => {
    const s = setup();
    s.fetchPages.ok(0, page([]));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.loadedDays).toBe(2);

    const fourDaysAgo = boiseUs(2026, 12, 11, 10, 0);
    s.list.ensureDayLoaded(fourDaysAgo);
    expect(s.list.loadedDays).toBe(5);
    s.dispose();
  });

  it('reuses EventRow and EventSection references for unchanged IncidentItems and patches only timeText or fresh', async () => {
    const s = setup();
    const tToday = boiseUs(2026, 12, 15, 13, 10, 15);
    const tYest = boiseUs(2026, 12, 14, 9, 5, 0);
    const itemToday = incident({ id: nextId(), start_us: tToday, end_us: tToday + 15 * SEC_US, zone_ids: [ZONE_STEPS] });
    const itemYest = incident({ id: nextId(), start_us: tYest, end_us: tYest + 20 * SEC_US });
    s.fetchPages.ok(0, page([itemToday]));
    s.fetchPages.ok(1, page([itemYest]));
    await flush();

    const rowTodayBefore = s.list.rows[0];
    const rowYestBefore = s.list.rows[1];
    const secYestBefore = s.list.sections[1];
    expect(rowTodayBefore.timeText).toBe('13:10');

    // A new live incident arrives in a different minute: both older rows and Yesterday's section keep identical references.
    const liveOtherMin = incident({ id: nextId(), start_us: boiseUs(2026, 12, 15, 14, 0, 5), end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveOtherMin)));
    expect(s.list.rows[0].id).toBe(liveOtherMin.id);
    expect(s.list.rows[0].fresh).toBe(true);
    expect(s.list.rows[1]).toBe(rowTodayBefore);
    expect(s.list.rows[2]).toBe(rowYestBefore);
    expect(s.list.sections[1]).toBe(secYestBefore);

    // Clearing fresh on the live row changes only that row; older rows stay identical.
    s.list.clearFresh(liveOtherMin.id);
    expect(s.list.rows[0].fresh).toBe(false);
    expect(s.list.rows[1]).toBe(rowTodayBefore);
    expect(s.list.rows[2]).toBe(rowYestBefore);

    // A new incident of this camera in itemToday's minute joins its row (one camera's incidents this close are one row)
    // and changes only that row, keeping itemYest identical.
    const sameMin = incident({ id: nextId(), start_us: boiseUs(2026, 12, 15, 13, 10, 42), end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(sameMin)));
    const rowTodayAfter = s.list.rows.find((r) => r.id === itemToday.id)!;
    expect(rowTodayAfter).not.toBe(rowTodayBefore);
    expect(rowTodayAfter.members.map((m) => m.id)).toEqual([itemToday.id, sameMin.id]);
    expect(rowTodayAfter.timeText).toBe('13:10');
    expect(s.list.rows.find((r) => r.id === itemYest.id)).toBe(rowYestBefore);

    // Updating zones invalidates cached headlines.
    s.list.setZones(new Map([[ZONE_STEPS, { name: 'Front walk' }]]));
    expect(s.list.rows.find((r) => r.id === itemToday.id)!.headline).toBe('Person · Front walk');
    s.dispose();
  });

  it('rolls over across local midnight with no active events, moving section labels and picking up new-day incidents', async () => {
    const beforeMidnight = boiseUs(2026, 12, 15, 23, 59, 30);
    const s = setup({ now: beforeMidnight });
    const tDec15 = boiseUs(2026, 12, 15, 20, 0, 0);
    const tDec14 = boiseUs(2026, 12, 14, 15, 0, 0);
    const idDec15 = nextId();
    const idDec14 = nextId();
    s.fetchPages.ok(0, page([incident({ id: idDec15, start_us: tDec15, end_us: tDec15 + 20 * SEC_US })]));
    s.fetchPages.ok(1, page([incident({ id: idDec14, start_us: tDec14, end_us: tDec14 + 20 * SEC_US })]));
    await flush();

    expect(s.list.hasActive).toBe(false);
    expect(s.list.sections.map((sec) => [sec.key, sec.label])).toEqual([
      ['2026-12-15', 'Today'],
      ['2026-12-14', 'Yesterday'],
    ]);

    // Advance clock past local midnight with no manual syncDay() call and no active event.
    const afterMidnight = boiseUs(2026, 12, 16, 0, 0, 5);
    s.setNow(afterMidnight);
    s.clock.advance(35_000);
    // New day 2026-12-16 is queried; complete its initial empty fetch.
    expect(s.fetchPages.open).toHaveLength(1);
    s.fetchPages.ok(s.fetchPages.calls.indexOf(s.fetchPages.open[0]), page([]));
    await flush();

    // Section labels shifted (Dec 15 is now Yesterday; Dec 14 fell out of the 2-day window).
    expect(s.list.sections.map((sec) => [sec.key, sec.label])).toEqual([
      ['2026-12-15', 'Yesterday'],
    ]);

    // A new incident opens on Dec 16 -> appears under Today immediately!
    const tDec16 = boiseUs(2026, 12, 16, 0, 1, 0);
    const idDec16 = nextId();
    s.live.setMirror(s.mirror.upsert(incidentEntry(incident({ id: idDec16, start_us: tDec16, end_us: null }))));
    expect(s.list.sections.map((sec) => [sec.key, sec.label])).toEqual([
      ['2026-12-16', 'Today'],
      ['2026-12-15', 'Yesterday'],
    ]);
    expect(s.list.rows[0].id).toBe(idDec16);

    // Tab hidden across the next midnight: timer pauses while hidden and rolls over immediately on returning visible.
    s.list.setVisible(false);
    expect(s.clock.pending).toBe(0);
    s.setNow(boiseUs(2026, 12, 17, 0, 5, 0));
    s.list.setVisible(true);
    expect(s.fetchPages.open).toHaveLength(1);
    s.fetchPages.ok(s.fetchPages.calls.indexOf(s.fetchPages.open[0]), page([]));
    await flush();
    expect(s.list.sections.map((sec) => [sec.key, sec.label])).toEqual([
      ['2026-12-16', 'Yesterday'],
    ]);

    s.dispose();
    expect(s.clock.pending).toBe(0);
  });

  it('steps by startUs when selection is not in the list, keeps loading past empty batches on ArrowDown, and resolves cached loads immediately', async () => {
    const s = setup();
    const tNewer = boiseUs(2026, 12, 15, 13, 0);
    const tHidden = boiseUs(2026, 12, 15, 11, 0); // e.g. faint motion mark or row hidden by a chip
    const tOlder = boiseUs(2026, 12, 14, 15, 0);
    const tDay7 = boiseUs(2026, 12, 9, 10, 0); // day index 6 (requires 2 -> 5 -> 8 days)
    const rNewer = nextId(), rHidden = nextId(), rOlder = nextId(), rDay7 = nextId();

    s.fetchPages.ok(0, page([incident({ id: rNewer, start_us: tNewer, end_us: tNewer + 20 * SEC_US })]));
    s.fetchPages.ok(1, page([incident({ id: rOlder, start_us: tOlder, end_us: tOlder + 20 * SEC_US })]));
    await flush();

    // Unlisted selection between tNewer and tOlder: ↑ picks rNewer, ↓ picks rOlder.
    const up = s.list.stepSelection('newer', { id: rHidden, startUs: tHidden });
    expect(up.kind).toBe('pick');
    if (up.kind === 'pick') expect(up.row.id).toBe(rNewer);

    const down = s.list.stepSelection('older', { id: rHidden, startUs: tHidden });
    expect(down.kind).toBe('pick');
    if (down.kind === 'pick') expect(down.row.id).toBe(rOlder);

    // ↓ at rOlder when days 3..5 are empty keeps loading into days 6..8 and picks rDay7 once it lands.
    const asyncPicked: string[] = [];
    expect(s.list.stepSelection('older', { id: rOlder, startUs: tOlder }, (row) => asyncPicked.push(row.id))).toEqual({ kind: 'load-more' });
    expect(s.list.loadedDays).toBe(5);
    // Answer days 3..5 empty -> model automatically loads days 6..8 without another keypress.
    while (s.fetchPages.open.length > 0 && s.list.loadedDays === 5) {
      s.fetchPages.ok(s.fetchPages.calls.indexOf(s.fetchPages.open[0]), page([]));
      await flush();
    }
    expect(s.list.loadedDays).toBe(8);
    expect(asyncPicked).toEqual([]);
    // Answer day 6 empty, day 7 with rDay7, day 8 empty.
    for (let step = 0; step < 3; step++) {
      const idx = s.fetchPages.calls.indexOf(s.fetchPages.open[0]);
      const dayItems = step === 1 ? [incident({ id: rDay7, start_us: tDay7, end_us: tDay7 + 15 * SEC_US })] : [];
      s.fetchPages.ok(idx, page(dayItems));
      await flush();
    }
    expect(asyncPicked).toEqual([rDay7]);

    // When days 3..8 are already cached (e.g. after a filter reset to a smaller loaded window? Or via a fresh list sharing history):
    // Verify synchronous cache hit returns { kind: 'pick', row } immediately and never fires a dangling callback later.
    const list2 = new CameraEventsList({
      cameraId: CAM1,
      cameraName: 'Front porch',
      live: s.live,
      history: s.history,
      arrivals: s.arrivals,
      classes: CLASSES,
      zones: ZONES,
      nowUs: () => NOW,
      clock: s.clock,
    });
    expect(list2.loadedDays).toBe(2);
    const dangling: string[] = [];
    const syncRes = list2.stepSelection('older', { id: rOlder, startUs: tOlder }, (row) => dangling.push(row.id));
    expect(syncRes.kind).toBe('pick');
    if (syncRes.kind === 'pick') expect(syncRes.row.id).toBe(rDay7);
    expect(dangling).toEqual([]);
    list2.dispose();
    s.dispose();
  });

  it('clears fresh via a timer under normal motion, clears at once under reduced motion, and prunes closed open IDs', async () => {
    const s = setup();
    s.fetchPages.ok(0, page([]));
    s.fetchPages.ok(1, page([]));
    await flush();

    // New live incident at top -> fresh is true, cleared automatically after NEW_EVENT_WASH_MS without animationend.
    const liveInc = incident({ id: nextId(), start_us: boiseUs(2026, 12, 15, 14, 25), end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveInc)));
    expect(s.list.rows[0].fresh).toBe(true);
    s.clock.advance(NEW_EVENT_WASH_MS - 1);
    expect(s.list.rows[0].fresh).toBe(true);
    s.clock.advance(1);
    expect(s.list.rows[0].fresh).toBe(false);

    // Turning on reduced motion while a wash timer is pending cancels the timer and clears fresh immediately.
    const liveInc2 = incident({ id: nextId(), start_us: boiseUs(2026, 12, 15, 14, 26), end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveInc2)));
    expect(s.list.rows[0].fresh).toBe(true);
    s.list.setReducedMotion(true);
    expect(s.list.rows[0].fresh).toBe(false);

    // Under reduced motion, new events never set fresh or a wash timer.
    const timersBefore = s.clock.pending;
    const liveInc3 = incident({ id: nextId(), start_us: boiseUs(2026, 12, 15, 14, 27), end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveInc3)));
    expect(s.list.rows[0].fresh).toBe(false);
    expect(s.clock.pending).toBe(timersBefore);

    // Closing incidents prunes them from knownOpenIds (re-opening the same ID in a synthetic replay treats it as newly open).
    s.list.setReducedMotion(false);
    const closed = incident({ ...liveInc, end_us: liveInc.start_us + 20 * SEC_US });
    s.live.setMirror(s.mirror.end(closed, 2));
    expect(s.live.open.has(liveInc.id)).toBe(false);
    // Re-upserting an open incident with that ID (proving it was pruned from knownOpenIds) marks it fresh again.
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveInc, 3)));
    expect(s.list.rows.find((r) => r.id === liveInc.id)?.fresh).toBe(true);

    s.dispose();
    expect(s.clock.pending).toBe(0);
  });

  it('invalidates the row cache and updates row tags when live.setInfo changes parents with no explicit classes prop', async () => {
    const baseClasses = [
      { code: 1, name: 'person', parent: null },
      { code: 2, name: 'vehicle', parent: null },
      { code: 3, name: 'animal', parent: null },
    ];
    const s = setup({ classes: null, infoClasses: baseClasses });
    const t = boiseUs(2026, 12, 15, 11, 0);
    const id = nextId();
    s.fetchPages.ok(0, page([incident({ id, start_us: t, end_us: t + 20 * SEC_US, classes: [900] })]));
    s.fetchPages.ok(1, page([]));
    await flush();

    // Code 900 has no parent in live.parents yet -> classified as unknown.
    expect(s.list.rows[0].primaryClass).toBe('unknown');
    expect(s.list.rows[0].tags).toEqual([{ cls: 'unknown', label: 'Unknown' }]);

    // setInfo updates live.parents so 900 is a child of 2 (vehicle): row cache must invalidate and tags must update.
    s.live.setInfo({ ...INFO, classes: [...baseClasses, { code: 900, name: 'delivery van', parent: 2 }] });
    expect(s.list.rows[0].primaryClass).toBe('vehicle');
    expect(s.list.rows[0].tags).toEqual([{ cls: 'vehicle', label: 'Vehicle' }]);

    s.dispose();
  });

  it('reschedules the midnight timer when the server time zone changes even if the day key stays the same', async () => {
    // 2026-12-15 16:30:00 America/Boise == 2026-12-15 23:30:00 UTC (same day key in both zones).
    const startNow = boiseUs(2026, 12, 15, 16, 30, 0);
    const s = setup({ now: startNow });
    const tEvent = boiseUs(2026, 12, 15, 10, 0, 0);
    s.fetchPages.ok(0, page([incident({ id: nextId(), start_us: tEvent, end_us: tEvent + 20 * SEC_US })]));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.sections[0].label).toBe('Today');

    // Change server timezone to UTC: day key is still 2026-12-15, but local midnight is now 30 min away instead of 7.5 h.
    s.live.setInfo({ ...INFO, classes: CLASSES, timezone: 'UTC' });
    while (s.fetchPages.open.length > 0) {
      const idx = s.fetchPages.calls.indexOf(s.fetchPages.open[0]);
      const items = idx === 2 ? [incident({ id: nextId(), start_us: tEvent, end_us: tEvent + 20 * SEC_US })] : [];
      s.fetchPages.ok(idx, page(items));
      await flush();
    }
    expect(s.list.sections[0].label).toBe('Today');

    // Advance 31 minutes past UTC midnight: rescheduled timer must fire and roll Today -> Yesterday.
    s.setNow(startNow + 31 * MIN_US);
    s.clock.advance(31 * 60 * 1_000);
    expect(s.list.sections[0].label).toBe('Yesterday');

    s.dispose();
    expect(s.clock.pending).toBe(0);
  });

  it('replaceHistory retries only the list history while preserving loadedDays, filters and scrolledDown state', async () => {
    const s = setup();
    const tToday = boiseUs(2026, 12, 15, 10, 0);
    const tDay3 = boiseUs(2026, 12, 13, 10, 0);
    const idToday = nextId();
    const idDay3 = nextId();
    s.fetchPages.ok(0, page([incident({ id: idToday, start_us: tToday, end_us: tToday + 20 * SEC_US })]));
    s.fetchPages.ok(1, page([]));
    await flush();

    // Load 3 more days (total 5), then fail day 3 with a 404 stop so loadError appears.
    expect(s.list.loadMore()).toBe(true);
    expect(s.list.loadedDays).toBe(5);
    s.fetchPages.fail(2, 404);
    await flush();
    expect(s.list.loadError).toBe(EVENTS_LOAD_ERROR_MESSAGE);

    // Replace only the list's IncidentHistory: loadedDays stays 5 and the replacement history loads all 5 days.
    const nextFetch = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const nextHistory = new IncidentHistory({ live: s.live, fetchIncidents: nextFetch.fetch, clock: s.clock });
    s.list.replaceHistory(nextHistory);
    s.history.dispose();
    expect(s.list.loadedDays).toBe(5);
    expect(s.list.loadError).toBeNull();
    let dayIdx = 0;
    while (nextFetch.open.length > 0) {
      const idx = nextFetch.calls.indexOf(nextFetch.open[0]);
      const items = dayIdx === 0
        ? [incident({ id: idToday, start_us: tToday, end_us: tToday + 20 * SEC_US })]
        : dayIdx === 2
          ? [incident({ id: idDay3, start_us: tDay3, end_us: tDay3 + 20 * SEC_US })]
          : [];
      nextFetch.ok(idx, page(items));
      dayIdx++;
      await flush();
    }
    expect(dayIdx).toBe(5);
    expect(s.list.rows.map((r) => r.id)).toEqual([idToday, idDay3]);

    nextHistory.dispose();
    s.dispose();
  });

  it('heads a 303 incident as "Dog", colours it as animal, and counts it under the Animals chip with the full class table', async () => {
    const fullClasses = infoFixture.classes;
    const s = setup({ classes: fullClasses, infoClasses: fullClasses });
    const tDog = boiseUs(2026, 12, 15, 13, 15);
    const tPerson = boiseUs(2026, 12, 15, 12, 0);
    const dogItem = incident({ id: nextId(), start_us: tDog, end_us: tDog + 30 * SEC_US, classes: [303], zone_ids: [] });
    const personItem = incident({ id: nextId(), start_us: tPerson, end_us: tPerson + 20 * SEC_US, classes: [1], zone_ids: [] });

    s.fetchPages.ok(0, page([dogItem, personItem]));
    s.fetchPages.ok(1, page([]));
    await flush();

    const dogRow = s.list.rows.find((r) => r.id === dogItem.id)!;
    expect(dogRow.headline).toBe('Dog');
    expect(dogRow.primaryClass).toBe('animal');
    expect(dogRow.tags).toEqual([{ cls: 'animal', label: 'Dog' }]);

    // Timeline mark uses parent colour ('animal') and species headline ('Dog').
    const fullParents = classParents(fullClasses);
    const fullNames = classNamesMap(fullClasses);
    const mark = incidentToTimelineEvent(dogItem, fullParents, { classNames: fullNames });
    expect(mark.classes).toEqual(['animal']);
    expect(mark.headline).toBe('Dog');

    // Selecting the Animals chip queries parent code 3 and matches live 303 incidents by parent.
    s.list.toggleClass('animal');
    expect(s.list.selectedClasses).toEqual(['animal']);
    expect(s.fetchPages.calls.at(-1)!.query.classes).toBe('3');
    const animalsCalls = s.fetchPages.open.map((call) => s.fetchPages.calls.indexOf(call));
    s.fetchPages.ok(animalsCalls[0], page([dogItem]));
    s.fetchPages.ok(animalsCalls[1], page([]));
    await flush();
    expect(s.list.rows.map((r) => [r.id, r.headline])).toEqual([[dogItem.id, 'Dog']]);
    expect(s.list.sections[0].count).toBe(1);

    // A live 303 incident opening on the mirror counts under the Animals chip (and increments arrivals when scrolled down).
    s.list.setScrolledDown(true);
    const tLiveDog = boiseUs(2026, 12, 15, 14, 10);
    const liveDog = incident({ id: nextId(), start_us: tLiveDog, end_us: null, classes: [303], zone_ids: [] });
    s.live.setMirror(s.mirror.upsert(incidentEntry(liveDog)));
    expect(s.list.newEventCount).toBe(1);
    s.list.revealNewEvents();
    expect(s.list.rows.map((r) => [r.id, r.headline, r.primaryClass])).toEqual([
      [liveDog.id, 'Dog', 'animal'],
      [dogItem.id, 'Dog', 'animal'],
    ]);
    expect(s.list.sections[0].count).toBe(2);

    s.dispose();
  });

  it('publishes updated species tags when setClasses supplies species names on a multi-class row whose headline stays the same', async () => {
    const topOnly = infoFixture.classes.filter((c) => c.parent === null);
    const s = setup({ classes: topOnly, infoClasses: topOnly });
    const t = boiseUs(2026, 12, 15, 11, 30);
    const multi = incident({ id: nextId(), start_us: t, end_us: t + 20 * SEC_US, classes: [1, 303], zone_ids: [] });

    s.fetchPages.ok(0, page([multi]));
    s.fetchPages.ok(1, page([]));
    await flush();

    expect(s.list.rows[0].headline).toBe('Person');
    expect(s.list.rows[0].tags).toEqual([
      { cls: 'person', label: 'Person' },
      { cls: 'animal', label: 'Animal' },
    ]);

    s.resetNotifications();
    s.list.setClasses(infoFixture.classes);
    expect(s.notifications).toBe(1);
    expect(s.list.rows[0].headline).toBe('Person');
    expect(s.list.rows[0].tags).toEqual([
      { cls: 'person', label: 'Person' },
      { cls: 'animal', label: 'Dog' },
    ]);

    s.dispose();
  });

  it('asks for camera incidents when includeCamera is true and titles them by camera_kind with no thumbnail', async () => {
    const s = setup({ includeCamera: true });
    expect(s.fetchPages.calls[0].query.kinds).toBe('camera,left_object,object,object_removed');
    const base = boiseUs(2026, 12, 15, 11, 0);
    const kinds = [
      ['person', 'Person (camera)'],
      ['line_crossing', 'Line crossing (camera)'],
      ['motion', 'Motion (camera)'],
      ['intrusion', 'Intrusion (camera)'],
      ['vehicle', 'Vehicle (camera)'],
    ] as const;
    const items = kinds.map(([camera_kind], i) => incident({
      id: nextId(),
      kind: 'camera',
      camera_kind,
      topic: `topic/${camera_kind}`,
      classes: [],
      zone_ids: [],
      snapshot: null,
      start_us: base + i * 120 * SEC_US,
      end_us: base + i * 120 * SEC_US + 15 * SEC_US,
      activity_start_us: base + i * 120 * SEC_US,
      activity_end_us: base + i * 120 * SEC_US + 15 * SEC_US,
    }));
    s.fetchPages.ok(0, page([...items].reverse()));
    s.fetchPages.ok(1, page([]));
    await flush();

    expect(s.list.rows.map((r) => [r.headline, r.primaryClass, r.snapshot, r.tags])).toEqual(
      [...kinds].reverse().map(([, label]) => [label, 'camera', null, [{ cls: 'camera', label }]]),
    );

    s.list.setPlainMotion('listed');
    expect(s.fetchPages.calls.at(-1)!.query.kinds).toBe('camera,left_object,motion,object,object_removed');
    s.dispose();
  });

  it('keeps distinct camera tags when camera incidents group together', () => {
    const base = boiseUs(2026, 12, 15, 11, 0);
    const rows = buildEventRows([
      incident({ id: nextId(), kind: 'camera', camera_kind: 'line_crossing', classes: [], zone_ids: [], snapshot: null, start_us: base + 20 * SEC_US, end_us: base + 30 * SEC_US, activity_start_us: base + 20 * SEC_US, activity_end_us: base + 30 * SEC_US }),
      incident({ id: nextId(), kind: 'camera', camera_kind: 'person', classes: [], zone_ids: [], snapshot: null, start_us: base, end_us: base + 10 * SEC_US, activity_start_us: base, activity_end_us: base + 10 * SEC_US }),
    ], { timeZone: ZONE, classes: CLASSES, parents: PARENTS, zones: ZONES });
    expect(rows).toHaveLength(1);
    expect(rows[0].primaryClass).toBe('camera');
    expect(rows[0].tags).toEqual([
      { cls: 'camera', label: 'Person (camera)' },
      { cls: 'camera', label: 'Line crossing (camera)' },
    ]);
  });
});
