import { describe, expect, it } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery, SnapshotRef } from '../src/lib/sw/api';
import { Arrivals, buildEventRows, CameraEventsList, classNamesMap, classParents, groupRowsByDay, IncidentHistory, LiveIncidents, rowAccessibleName } from '../src/ui/events';
import { browserIncidentFilter, classChoices, listDays } from '../src/ui/events/browser';
import { EventsBrowserList } from '../src/ui/events/browser-list';
import { compareMembers, GROUP_GAP_US, GROUP_MAX_US, groupIncidents, groupSnapshot, leadMember } from '../src/ui/events/groups';
import { clipsText, eventPrimaryClass, newEventsText, rowHas, rowIndexOf, rowOpenTarget } from '../src/ui/events/list-model';
import { MAX_ARRIVALS } from '../src/ui/events/arrivals';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { CAM1, CAM2, FakeClock, FakeFetch, FakeMirror, flush, incident, incidentEntry, INFO, nextId } from './events-fakes';
import { classParents as filterParents, matchesFilter, normalizeFilter } from '../src/ui/events/filter';

// Grouped event rows ("Grouped rows").

const ZONE = 'America/Boise';
const TODAY = '2026-12-15';
const S = 1_000_000;
const at = (day: number, hour: number, minute: number, second = 0) => localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, ZONE);
const NOW = at(15, 22, 0);
const PARENTS = classParents(INFO.classes);
const NAMES = classNamesMap(INFO.classes);
const classOf = (item: IncidentItem) => eventPrimaryClass(item, PARENTS, NAMES);
const page = (items: IncidentItem[], next_cursor: string | null = null): IncidentPage => ({ items, next_cursor });
const newestFirst = (items: IncidentItem[]) => [...items].sort((a, b) => b.start_us - a.start_us);
const ids = (groups: readonly (readonly IncidentItem[])[]) => groups.map((members) => members.map((m) => m.id));

/** An ended incident whose activity runs `activityS` seconds from `activityStartUs`, with 2 s of pre-roll and 3 s of post-roll around it. */
function clip(activityStartUs: number, activityS = 5, change: Partial<IncidentItem> = {}): IncidentItem {
  const activityEnd = activityStartUs + activityS * S;
  return incident({
    id: nextId(), camera_id: CAM1, kind: 'object', classes: [1], zone_ids: [], snapshot: null,
    start_us: activityStartUs - 2 * S, end_us: activityEnd + 3 * S,
    activity_start_us: activityStartUs, activity_end_us: activityEnd, ...change,
  });
}

function snapshot(subject: boolean, widths = [320, 640]): SnapshotRef {
  return { id: nextId(), at_us: NOW, widths, subject: subject ? { region: { x: 0.2, y: 0.2, width: 0.4, height: 0.4 }, widths: [288] } : null };
}

describe('the grouping rule', () => {
  it('joins activities less than a minute apart, and not a minute apart exactly', () => {
    const a = clip(at(15, 10, 0), 5);
    const joined = clip(a.activity_end_us + GROUP_GAP_US - 1);
    const b = clip(at(15, 11, 0), 5);
    const apart = clip(b.activity_end_us + GROUP_GAP_US);
    expect(ids(groupIncidents(newestFirst([a, joined]), ZONE))).toEqual([[a.id, joined.id]]);
    expect(ids(groupIncidents(newestFirst([b, apart]), ZONE))).toEqual([[apart.id], [b.id]]);
  });

  it('measures from the activity, not the rolls: long post-rolls do not join activities a minute apart', () => {
    const a = clip(at(15, 10, 0), 5, {});
    // The padded ranges are 10 s apart; the activities 70 s.
    const b = clip(a.activity_end_us + 70 * S, 5);
    const padded = [{ ...a, end_us: a.activity_end_us + 30 * S }, { ...b, start_us: b.activity_start_us - 30 * S }];
    expect(groupIncidents(newestFirst(padded), ZONE)).toHaveLength(2);
  });

  it('orders the pass by activity: a longer pre-roll on the later incident does not join activities more than a minute apart', () => {
    // Activity at 0–2 s with no pre-roll, then activity at 70–72 s after the pre-roll went up to
    // 80 s. By start_us the later incident sorts first; by activity they are 68 s apart.
    const t0 = at(15, 10, 0);
    const a = clip(t0, 2, { start_us: t0, end_us: t0 + 2 * S + 3 * S });
    const b = clip(t0 + 70 * S, 2, { start_us: t0 + 70 * S - 80 * S, end_us: t0 + 72 * S + 3 * S });
    expect(b.start_us).toBeLessThan(a.start_us);
    const groups = groupIncidents(newestFirst([a, b]), ZONE);
    expect(ids(groups)).toEqual([[a.id], [b.id]]);
    // Both lists: two rows, each opening at its own recorded start.
    const rows = buildEventRows(newestFirst([a, b]), { timeZone: ZONE, classes: INFO.classes });
    expect(rows.map((row) => [row.id, row.startUs, row.clipCount])).toEqual([[a.id, a.start_us, 1], [b.id, b.start_us, 1]]);
  });

  it('members are in activity order, ties by ID, and the row keeps its first member\'s recorded start', () => {
    const t0 = at(15, 10, 0);
    // The second activity's pre-roll reaches back before the first's start: by start_us it sorts first.
    const a = clip(t0, 5, { start_us: t0 - 2 * S });
    const b = clip(t0 + 20 * S, 5, { start_us: t0 - 10 * S });
    const groups = groupIncidents(newestFirst([a, b]), ZONE);
    expect(ids(groups)).toEqual([[a.id, b.id]]);
    const [row] = buildEventRows(newestFirst([a, b]), { timeZone: ZONE, classes: INFO.classes });
    expect([row.id, row.startUs]).toEqual([a.id, a.start_us]);
    // Equal activity starts on two cameras' worth of IDs: the lower ID first.
    const c = clip(t0 + 40 * S, 5);
    const d = clip(t0 + 40 * S, 5);
    expect(ids(groupIncidents(newestFirst([d, c, a, b]), ZONE))).toEqual([[a.id, b.id, c.id, d.id]]);
  });

  it('keeps cameras apart even when their incidents interleave, newest first by each group’s start', () => {
    const a1 = clip(at(15, 10, 0));
    const b1 = clip(at(15, 10, 0, 20), 5, { camera_id: CAM2 });
    const a2 = clip(at(15, 10, 0, 40));
    const b2 = clip(at(15, 10, 1, 0), 5, { camera_id: CAM2 });
    const a3 = clip(at(15, 10, 1, 20));
    expect(ids(groupIncidents(newestFirst([a1, b1, a2, b2, a3]), ZONE))).toEqual([
      [b1.id, b2.id],
      [a1.id, a2.id, a3.id],
    ]);
  });

  it('chains incident to incident, but no member starts 30 minutes or more after its group’s first', () => {
    const chain: IncidentItem[] = [];
    // Every 50 s for 40 minutes: each under a minute from the last.
    for (let t = at(15, 9, 0); t < at(15, 9, 40); t += 50 * S) chain.push(clip(t, 5));
    const groups = groupIncidents(newestFirst(chain), ZONE);
    expect(groups).toHaveLength(2);
    const [second, first] = groups;
    expect(first[0].id).toBe(chain[0].id);
    expect(first[first.length - 1].activity_start_us - first[0].activity_start_us).toBeLessThan(GROUP_MAX_US);
    expect(second[0].activity_start_us - first[0].activity_start_us).toBeGreaterThanOrEqual(GROUP_MAX_US);
    expect(first.length + second.length).toBe(chain.length);
  });

  it('never crosses midnight in the server’s zone', () => {
    const late = clip(at(14, 23, 59, 30), 5);
    const early = clip(at(15, 0, 0, 10), 5);
    expect(ids(groupIncidents(newestFirst([late, early]), ZONE))).toEqual([[early.id], [late.id]]);
  });

  it('keeps left_object and object_removed incidents in rows of their own so each keeps its label and crop', () => {
    const person = clip(at(15, 10, 0), 5, { snapshot: snapshot(false) });
    const leftSnap = snapshot(true);
    const left = clip(at(15, 10, 0, 10), 30, { kind: 'left_object', classes: [], with_person: true, snapshot: leftSnap });
    const removed = clip(at(15, 10, 0, 45), 30, { kind: 'object_removed', classes: [], with_person: false, snapshot: snapshot(true) });
    const after = clip(at(15, 10, 0, 50), 5);
    const groups = groupIncidents(newestFirst([person, left, removed, after]), ZONE);
    expect(ids(groups)).toEqual([[removed.id], [left.id], [person.id, after.id]]);
    const rows = buildEventRows(newestFirst([person, left, removed, after]), { timeZone: ZONE, classes: INFO.classes });
    const leftRow = rows.find((r) => r.id === left.id)!;
    expect(leftRow.headline).toBe('Left object · with a person');
    expect(leftRow.snapshot).toBe(leftSnap);
  });

  it('measures from the latest activity of the group so far: an open member’s latest activity', () => {
    const long = clip(at(15, 10, 0), 120);
    // Starts inside the first one's activity: no gap at all.
    const inside = clip(at(15, 10, 0, 30), 5);
    const after = clip(long.activity_end_us + 50 * S, 5);
    expect(ids(groupIncidents(newestFirst([long, inside, after]), ZONE))).toEqual([[long.id, inside.id, after.id]]);
  });
});

describe('the best member', () => {
  it('ranks by class, then a snapshot, then a subject crop, then the longest activity, then the earliest', () => {
    const t = at(15, 10, 0);
    const vehicle = clip(t, 50, { classes: [2], snapshot: snapshot(true) });
    const personBare = clip(t + 60 * S, 5, { classes: [1] });
    const personWhole = clip(t + 70 * S, 30, { classes: [1], snapshot: snapshot(false) });
    const personCropShort = clip(t + 110 * S, 5, { classes: [1], snapshot: snapshot(true) });
    const personCropLong = clip(t + 120 * S, 20, { classes: [1], snapshot: snapshot(true) });
    const personCropLongLater = clip(t + 150 * S, 20, { classes: [1], snapshot: snapshot(true) });
    const ranked = [vehicle, personBare, personWhole, personCropShort, personCropLongLater, personCropLong]
      .sort((a, b) => compareMembers(a, b, classOf));
    expect(ranked.map((m) => m.id)).toEqual([
      personCropLong.id, personCropLongLater.id, personCropShort.id, personWhole.id, personBare.id, vehicle.id,
    ]);
    const members = [vehicle, personBare, personWhole, personCropShort, personCropLong, personCropLongLater];
    expect(leadMember(members, classOf)).toBe(personCropLong);
    expect(groupSnapshot(members, classOf)).toBe(personCropLong.snapshot);
  });

  it('names the row by the best class even with no snapshot, and takes the thumbnail from the best member that has one', () => {
    const t = at(15, 10, 0);
    const vehicle = clip(t, 5, { classes: [2], snapshot: snapshot(false) });
    const person = clip(t + 20 * S, 5, { classes: [1], snapshot: null });
    const [row] = buildEventRows(newestFirst([vehicle, person]), { timeZone: ZONE, classes: INFO.classes });
    expect(row.headline).toBe('Person');
    expect(row.primaryClass).toBe('person');
    expect(row.snapshot).toBe(vehicle.snapshot);
  });

  it('a group of plain motion shows the longest motion with a snapshot, and the Motion tag', () => {
    const t = at(15, 10, 0);
    const short = clip(t, 3, { kind: 'motion', classes: [], snapshot: snapshot(false) });
    const long = clip(t + 20 * S, 9, { kind: 'motion', classes: [], snapshot: snapshot(false) });
    const none = clip(t + 40 * S, 20, { kind: 'motion', classes: [], snapshot: null });
    const [row] = buildEventRows(newestFirst([short, long, none]), { timeZone: ZONE, classes: INFO.classes });
    expect(row.snapshot).toBe(long.snapshot);
    expect(row.primaryClass).toBe('motion');
    expect(row.tags).toEqual([{ cls: 'motion', label: 'Motion' }]);
  });
});

describe('a grouped row', () => {
  it('spans its members, counts its clips, takes every class in order, and opens at the first clip', () => {
    const t = at(15, 10, 0);
    const first = clip(t, 5, { classes: [3] });
    const second = clip(t + 30 * S, 5, { classes: [2] });
    const third = clip(t + 60 * S, 10, { classes: [1, 2] });
    const alone = clip(t - 10 * 60 * S, 5);
    const rows = buildEventRows(newestFirst([first, second, third, alone]), { timeZone: ZONE, classes: INFO.classes });
    expect(rows).toHaveLength(2);
    const [row] = rows;
    expect(row.id).toBe(first.id);
    expect(row.item).toBe(first);
    expect(row.members).toEqual([first, second, third]);
    expect(row.clipCount).toBe(3);
    expect(clipsText(row)).toBe('3 clips');
    expect(clipsText(rows[1])).toBe('');
    expect(row.startUs).toBe(first.start_us);
    expect(row.endUs).toBe(third.end_us);
    expect(row.durationUs).toBe(third.end_us! - first.start_us);
    expect(row.tags.map((tag) => tag.cls)).toEqual(['person', 'vehicle', 'animal']);
    expect(rowAccessibleName(row)).toBe(`Person, ${row.timeText}, ${row.durationText}, 3 clips`);
    expect(rowHas(row, second.id)).toBe(true);
    expect(rowHas(row, alone.id)).toBe(false);
    expect(rowIndexOf(rows, third.id)).toBe(0);
    expect(rowIndexOf(rows, alone.id)).toBe(1);
    expect(rowIndexOf(rows, 'nothing')).toBe(-1);
    // Sections count incidents, as the day strip and the server's counts do.
    expect(groupRowsByDay(rows, NOW, ZONE).map((s) => [s.count, s.countText])).toEqual([[4, '4 events']]);
  });

  it('is active while any member is, and adds Motion only when every member is plain motion', () => {
    const t = at(15, 10, 0);
    const person = clip(t, 5);
    const motion = clip(t + 20 * S, 5, { kind: 'motion', classes: [], end_us: null });
    const [row] = buildEventRows(newestFirst([person, motion]), { timeZone: ZONE, classes: INFO.classes });
    expect(row.active).toBe(true);
    expect(row.endUs).toBeNull();
    expect(row.tags).toEqual([{ cls: 'person', label: 'Person' }]);
  });

  it('follows the plain motion setting: motion joins a group only while it is listed, and the Motion chip groups motion alone', () => {
    const t = at(15, 10, 0);
    const person = clip(t, 5);
    const motion = clip(t + 20 * S, 5, { kind: 'motion', classes: [] });
    const later = clip(t + 50 * S, 5, { kind: 'motion', classes: [] });
    const rowsFor = (setting: 'faint' | 'listed' | 'hidden', classes: string[] = []) => {
      const choices = classChoices(INFO.classes, setting);
      const filter = normalizeFilter(browserIncidentFilter({ days: [TODAY], classes, cams: [] }, choices, setting));
      const passed = [person, motion, later].filter((item) => matchesFilter(item, filter, filterParents(INFO.classes)));
      return buildEventRows(newestFirst(passed), { timeZone: ZONE, classes: INFO.classes }).map((row) => [row.members.length, row.tags.map((tag) => tag.label)]);
    };
    expect(rowsFor('faint')).toEqual([[1, ['Person']]]);
    expect(rowsFor('hidden')).toEqual([[1, ['Person']]]);
    expect(rowsFor('listed')).toEqual([[3, ['Person']]]);
    expect(rowsFor('listed', ['motion'])).toEqual([[2, ['Motion']]]);
  });

  it('groups only what passes the filters: a filter that drops the middle clip splits the row', () => {
    const t = at(15, 10, 0);
    const a = clip(t, 5, { classes: [1] });
    const b = clip(t + 40 * S, 5, { classes: [2] });
    const c = clip(t + 85 * S, 5, { classes: [1] });
    expect(buildEventRows(newestFirst([a, b, c]), { timeZone: ZONE, classes: INFO.classes })).toHaveLength(1);
    // People only: a and c are 80 s apart, two rows.
    const people = buildEventRows(newestFirst([a, c]), { timeZone: ZONE, classes: INFO.classes });
    expect(people.map((row) => row.members.map((m) => m.id))).toEqual([[c.id], [a.id]]);
  });
});

describe('the camera’s list', () => {
  function setup() {
    const clock = new FakeClock();
    const mirror = new FakeMirror();
    const fetchInc = new FakeFetch<string, IncidentItem>('IncidentItem');
    const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const live = new LiveIncidents({ info: INFO, fetchIncident: fetchInc.fetch, clock });
    live.setMirror(mirror.state);
    const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
    const arrivals = new Arrivals({ live });
    const list = new CameraEventsList({ cameraId: CAM1, cameraName: 'Porch', live, history, arrivals, classes: INFO.classes, nowUs: () => NOW, clock });
    const arrive = (item: IncidentItem) => live.setMirror(mirror.upsert(incidentEntry(item)));
    const arriveAll = (items: IncidentItem[]) => live.setMirror(mirror.upsert(...items.map((item) => incidentEntry(item))));
    return { list, fetchPages, arrive, arriveAll };
  }

  it('a live arrival joins the newest group in place, or starts a new row at the top', async () => {
    const s = setup();
    const first = clip(at(15, 21, 0), 5);
    s.fetchPages.ok(0, page([first]));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.rows).toHaveLength(1);
    const joining = clip(first.activity_end_us + 30 * S, 5, { end_us: null, activity_end_us: first.activity_end_us + 32 * S });
    s.arrive(joining);
    expect(s.list.rows.map((row) => [row.id, row.clipCount, row.active])).toEqual([[first.id, 2, true]]);
    const later = clip(at(15, 21, 10), 5, { end_us: null });
    s.arrive(later);
    expect(s.list.rows.map((row) => [row.id, row.clipCount])).toEqual([[later.id, 1], [first.id, 2]]);
  });

  it('scrolled down, an arrival that joins a shown row updates it and is not counted; new rows are counted as rows', async () => {
    const s = setup();
    const first = clip(at(15, 21, 0), 5);
    s.fetchPages.ok(0, page([first]));
    s.fetchPages.ok(1, page([]));
    await flush();
    s.list.setScrolledDown(true);
    const joining = clip(first.activity_end_us + 30 * S, 5, { end_us: null });
    s.arrive(joining);
    expect(s.list.rows.map((row) => [row.id, row.clipCount])).toEqual([[first.id, 2]]);
    expect(s.list.newEventCount).toBe(0);
    // Two arrivals 20 s apart, ten minutes later: one new row behind the pill.
    const n1 = clip(at(15, 21, 10), 5, { end_us: null });
    const n2 = clip(n1.activity_end_us + 20 * S, 5, { end_us: null });
    s.arrive(n1);
    s.arrive(n2);
    expect(s.list.rows.map((row) => row.id)).toEqual([first.id]);
    expect(s.list.newEventCount).toBe(1);
    s.list.revealNewEvents();
    expect(s.list.rows.map((row) => [row.id, row.clipCount])).toEqual([[n1.id, 2], [first.id, 2]]);
    expect(s.list.newEventCount).toBe(0);
  });

  it('↑ ↓ step by row, from any member of the selected row', async () => {
    const s = setup();
    const old = clip(at(15, 20, 0), 5);
    const g1 = clip(at(15, 21, 0), 5);
    const g2 = clip(g1.activity_end_us + 30 * S, 5);
    const top = clip(at(15, 21, 30), 5);
    s.fetchPages.ok(0, page(newestFirst([old, g1, g2, top])));
    s.fetchPages.ok(1, page([]));
    await flush();
    expect(s.list.rows.map((row) => row.id)).toEqual([top.id, g1.id, old.id]);
    const pick = (result: ReturnType<typeof s.list.stepSelection>) => (result.kind === 'pick' ? result.row.id : result.kind);
    expect(pick(s.list.stepSelection('older', top.id))).toBe(g1.id);
    expect(pick(s.list.stepSelection('older', g1.id))).toBe(old.id);
    // The second clip of the group (picked on the timeline) steps as its row does.
    expect(pick(s.list.stepSelection('older', { id: g2.id, startUs: g2.start_us }))).toBe(old.id);
    expect(pick(s.list.stepSelection('newer', { id: g2.id, startUs: g2.start_us }))).toBe(top.id);
  });
});

describe('the browser’s list', () => {
  function setup(pageRows = 100, classes: string[] = []) {
    const clock = new FakeClock();
    const mirror = new FakeMirror();
    const fetchInc = new FakeFetch<string, IncidentItem>('IncidentItem');
    const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const live = new LiveIncidents({ info: INFO, fetchIncident: fetchInc.fetch, clock });
    live.setMirror(mirror.state);
    const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
    const arrivals = new Arrivals({ live });
    const list = new EventsBrowserList({ live, history, arrivals, classes: INFO.classes, nowUs: () => NOW, pageRows });
    const filters = { days: [TODAY], classes, cams: [] };
    list.setQuery({ filter: browserIncidentFilter(filters, classChoices(INFO.classes)), days: listDays(filters, TODAY) });
    const arrive = (item: IncidentItem) => live.setMirror(mirror.upsert(incidentEntry(item)));
    const arriveAll = (items: IncidentItem[]) => live.setMirror(mirror.upsert(...items.map((item) => incidentEntry(item))));
    return { list, fetchPages, arrive, arriveAll };
  }

  it('a group split across a page boundary joins when the next page arrives: no duplicate rows, the selection stays on its row', async () => {
    const s = setup(2);
    const a = clip(at(15, 21, 0), 5);
    const b = clip(a.activity_end_us + 20 * S, 5);
    const c = clip(b.activity_end_us + 20 * S, 5);
    const other = clip(at(15, 21, 0, 10), 5, { camera_id: CAM2 });
    // Newest first: c, b, other, a; the first page of two holds c and b.
    s.fetchPages.ok(0, page([c, b], 'next'));
    await flush();
    expect(s.list.rows.map((row) => row.members.map((m) => m.id))).toEqual([[b.id, c.id]]);
    // The selected incident is the row's first clip as the row was then.
    const selected = b.id;
    expect(s.list.loadMore()).toBe(true);
    s.fetchPages.ok(1, page([other, a]));
    await flush();
    expect(s.list.rows.map((row) => row.members.map((m) => m.id))).toEqual([[other.id], [a.id, b.id, c.id]]);
    expect(new Set(s.list.rows.map((row) => row.id)).size).toBe(s.list.rows.length);
    expect(rowIndexOf(s.list.rows, selected)).toBe(1);
    // ↑ from the selected clip's row goes to the row above it, ↓ to nothing more.
    const step = s.list.stepSelection('newer', selected, () => {});
    expect(step.kind === 'pick' && step.row.id).toBe(other.id);
    expect(s.list.stepSelection('older', selected, () => {}).kind).toBe('none');
  });

  it('a ↓ waiting for the next page picks the row after the anchor’s row, even when that row grew older members', async () => {
    const s = setup(2);
    const a = clip(at(15, 20, 0), 5);
    const b = clip(at(15, 21, 0), 5);
    const c = clip(b.activity_end_us + 20 * S, 5);
    const d = clip(c.activity_end_us + 20 * S, 5);
    s.fetchPages.ok(0, page([d, c], 'next'));
    await flush();
    const picked: string[] = [];
    expect(s.list.stepSelection('older', c.id, (row) => picked.push(row.id)).kind).toBe('load-more');
    s.fetchPages.ok(1, page([b, a]));
    await flush();
    expect(s.list.rows.map((row) => row.id)).toEqual([b.id, a.id]);
    expect(picked).toEqual([a.id]);
  });

  it('pages on to a linked incident behind the first page until its row is here', async () => {
    const s = setup(2);
    const a = clip(at(15, 18, 0), 5);
    const b = clip(at(15, 19, 0), 5);
    const c = clip(at(15, 20, 0), 5);
    const d = clip(at(15, 21, 0), 5);
    const e = clip(at(15, 21, 30), 5);
    s.fetchPages.ok(0, page([e, d], 'p2'));
    await flush();
    // The address names `a` (a notification): its lookup found it, on the day shown and matching the filters.
    s.list.findIncident(a);
    expect(s.fetchPages.open).toHaveLength(1);
    s.fetchPages.ok(1, page([c, b], 'p3'));
    await flush();
    expect(s.fetchPages.open).toHaveLength(1);
    s.fetchPages.ok(2, page([a]));
    await flush();
    expect(rowIndexOf(s.list.rows, a.id)).toBe(4);
    expect(s.fetchPages.open).toHaveLength(0);
  });

  it('does not page for a linked incident on another day or outside the filters, and stops at 2,000 incidents', async () => {
    const other = setup(2);
    other.fetchPages.ok(0, page([clip(at(15, 21, 0), 5), clip(at(15, 20, 0), 5)], 'p2'));
    await flush();
    other.list.findIncident(clip(at(14, 12, 0), 5));
    expect(other.fetchPages.open).toHaveLength(0);
    const vehicles = setup(2, ['vehicle']);
    vehicles.fetchPages.ok(0, page([clip(at(15, 21, 0), 5, { classes: [2] }), clip(at(15, 20, 0), 5, { classes: [2] })], 'p2'));
    await flush();
    vehicles.list.findIncident(clip(at(15, 12, 0), 5, { classes: [1] }));
    expect(vehicles.fetchPages.open).toHaveLength(0);

    const s = setup(1_000);
    const many = (hour: number) => Array.from({ length: 1_000 }, (_, i) => clip(at(15, hour, 0) - i * 2 * S, 1));
    s.fetchPages.ok(0, page(many(21), 'p2'));
    await flush();
    s.list.findIncident(clip(at(15, 1, 0), 5));
    expect(s.fetchPages.open).toHaveLength(1);
    s.fetchPages.ok(1, page(many(19), 'p3'));
    await flush();
    // 2,000 loaded and not found: the clip still plays, its row is not looked for further.
    expect(s.fetchPages.open).toHaveLength(0);
  });

  it('scrolled down, the pill counts the rows the arrivals would add', async () => {
    const s = setup();
    const first = clip(at(15, 21, 0), 5);
    s.fetchPages.ok(0, page([first]));
    await flush();
    s.list.setScrolledDown(true);
    s.arrive(clip(first.activity_end_us + 30 * S, 5, { end_us: null }));
    expect(s.list.rows.map((row) => row.clipCount)).toEqual([2]);
    expect(s.list.newEventCount).toBe(0);
    const n1 = clip(at(15, 21, 20), 5, { end_us: null });
    s.arrive(n1);
    s.arrive(clip(n1.activity_end_us + 10 * S, 5, { end_us: null }));
    s.arrive(clip(at(15, 21, 20), 5, { camera_id: CAM2, end_us: null }));
    expect(s.list.rows).toHaveLength(1);
    expect(s.list.newEventCount).toBe(2);
  });
});

describe('the pill past the arrivals kept', () => {
  /** Three open incidents of one camera, each over a minute after the last: three rows. */
  const apart = () => [0, 1, 2].map((i) => clip(at(15, 4, 0) + i * 61 * S, 1, { end_us: null }));
  /** Enough more to pass MAX_ARRIVALS, 20 s apart: a few dozen rows of up to 30 minutes each. */
  const chained = () => Array.from({ length: MAX_ARRIVALS + 2 }, (_, i) => clip(at(15, 5, 0) + i * 20 * S, 1, { end_us: null }));

  it('says the count while it is known, and the same capped words in both lists once it is not', async () => {
    expect(newEventsText(0)).toBeNull();
    expect(newEventsText(1)).toBe('1 new event ↑');
    expect(newEventsText(3)).toBe('3 new events ↑');

    const lists: { newEventCount: number }[] = [];
    {
      const clock = new FakeClock();
      const mirror = new FakeMirror();
      const live = new LiveIncidents({ info: INFO, fetchIncident: new FakeFetch<string, IncidentItem>('IncidentItem').fetch, clock });
      live.setMirror(mirror.state);
      const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
      const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
      const arrivals = new Arrivals({ live });
      const list = new CameraEventsList({ cameraId: CAM1, cameraName: 'Porch', live, history, arrivals, classes: INFO.classes, nowUs: () => NOW, clock });
      fetchPages.ok(0, page([clip(at(15, 3, 0), 5)]));
      fetchPages.ok(1, page([]));
      await flush();
      list.setScrolledDown(true);
      // Exactly as many as are kept: the count is known.
      live.setMirror(mirror.upsert(...apart().map((item) => incidentEntry(item))));
      expect(newEventsText(list.newEventCount)).toBe('3 new events ↑');
      live.setMirror(mirror.upsert(...chained().map((item) => incidentEntry(item))));
      lists.push(list);
    }
    {
      const clock = new FakeClock();
      const mirror = new FakeMirror();
      const live = new LiveIncidents({ info: INFO, fetchIncident: new FakeFetch<string, IncidentItem>('IncidentItem').fetch, clock });
      live.setMirror(mirror.state);
      const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
      const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
      const arrivals = new Arrivals({ live });
      const list = new EventsBrowserList({ live, history, arrivals, classes: INFO.classes, nowUs: () => NOW, pageRows: 100 });
      const filters = { days: [TODAY], classes: [], cams: [] };
      list.setQuery({ filter: browserIncidentFilter(filters, classChoices(INFO.classes)), days: listDays(filters, TODAY) });
      fetchPages.ok(0, page([clip(at(15, 3, 0), 5)]));
      await flush();
      list.setScrolledDown(true);
      live.setMirror(mirror.upsert(...apart().map((item) => incidentEntry(item))));
      expect(newEventsText(list.newEventCount)).toBe('3 new events ↑');
      live.setMirror(mirror.upsert(...chained().map((item) => incidentEntry(item))));
      lists.push(list);
    }
    // Scrolled down on yesterday while today's arrivals pass the cap: none of them is on the list's days, so no pill.
    {
      const clock = new FakeClock();
      const mirror = new FakeMirror();
      const live = new LiveIncidents({ info: INFO, fetchIncident: new FakeFetch<string, IncidentItem>('IncidentItem').fetch, clock });
      live.setMirror(mirror.state);
      const fetchPages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
      const history = new IncidentHistory({ live, fetchIncidents: fetchPages.fetch, clock });
      const arrivals = new Arrivals({ live });
      const list = new EventsBrowserList({ live, history, arrivals, classes: INFO.classes, nowUs: () => NOW, pageRows: 100 });
      const filters = { days: ['2026-12-14'], classes: [], cams: [] };
      list.setQuery({ filter: browserIncidentFilter(filters, classChoices(INFO.classes)), days: listDays(filters, TODAY) });
      fetchPages.ok(0, page([clip(at(14, 9, 0), 5)]));
      await flush();
      list.setScrolledDown(true);
      live.setMirror(mirror.upsert(...apart().map((item) => incidentEntry(item))));
      live.setMirror(mirror.upsert(...chained().map((item) => incidentEntry(item))));
      expect(newEventsText(list.newEventCount)).toBeNull();
    }
    // Past MAX_ARRIVALS the oldest arrivals are let go and only counted, so how many rows they make is not known: both
    // lists say so in the same words (where before the camera's list added the let-go incidents to its rows, and the
    // browser's counted only the rows it still knew of).
    expect(lists.map((list) => newEventsText(list.newEventCount))).toEqual(['999+ new events ↑', '999+ new events ↑']);
  });
});

describe('what a row opens', () => {
  it('its first clip, or the clip the address names when the row holds it (a notification for a later clip)', () => {
    const a = clip(at(15, 10, 0), 5);
    const b = clip(a.activity_end_us + 20 * S, 5);
    const other = clip(at(15, 11, 0), 5);
    const [group] = buildEventRows(newestFirst([a, b]), { timeZone: ZONE, classes: INFO.classes });
    expect(rowOpenTarget(group, null).id).toBe(a.id);
    expect(rowOpenTarget(group, b.id).id).toBe(b.id);
    expect(rowOpenTarget(group, a.id).id).toBe(a.id);
    expect(rowOpenTarget(group, other.id).id).toBe(a.id);
  });
});
