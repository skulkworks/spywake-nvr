// Search an area: words, geometry and rules, read from the fixture the
// apps' `AreaSearchTests` read too, and what the web's own parts do with them.
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery, MovementPage, MovementQuery, Point } from '../src/lib/sw/api';
import { AreaMovement, movementEntries, type OpenDays } from '../src/ui/area-movement';
import {
  AREA_BOX_SLOP, AREA_CAPABILITY, AREA_CHANGE_SLOP, AREA_REACH, AREA_WORDS, areaBox, AreaDraw, areaEmptyMessage, areaGoesOn, areaHold, areaQuery, moveCorner,
  opensAtUs, OUTLINE_KEY, outlineFrom, recordedSince, toPicture, toScreen, type PicturePlace,
} from '../src/ui/area-search';
import { rowTarget } from '../src/ui/camera-event-route';
import { fitPicture, keyAction, type KeyInput } from '../src/ui/camera-screen';
import { Arrivals, CameraEventsList, IncidentHistory, LiveIncidents } from '../src/ui/events';
import { filterParams } from '../src/ui/events/filter';
import { AREA_AGAIN_MS } from '../src/ui/events/history';
import { areaFilterFor, withPlayheadDay, type EventSection, type ListClass } from '../src/ui/events/list-model';
import { PictureGestures } from '../src/ui/picture-gestures';
import { UNZOOMED, type Zoom } from '../src/ui/picture-zoom';
import { moveAll } from '../src/ui/settings/polygon';
import { localDayKeyOf, type LocalDayKey } from '../src/ui/timeline/timezone';
import { TrackEvents } from '../src/ui/timeline/track-events';
import { CAM1, FakeClock, FakeFetch, FakeMirror, flush, incident, incidentEntry, INFO, nextId } from './events-fakes';

type Pair = [number, number];
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/area-search.json', import.meta.url), 'utf8')) as {
  capability: string;
  words: Record<string, string>;
  empty: { chosen: string[]; words: string }[];
  days: { cases: { who: string; playhead: LocalDayKey; events: LocalDayKey[]; list: [LocalDayKey, number][] }[] };
  recordedSince: { zone: string; now: number; cases: { who: string; day: number; from: number | null; words: string | null; motion?: boolean }[] };
  movement: { cases: { who: string; stretches: [number, number, boolean][]; motion: { event: [number, number | null]; active: Pair; area: number }[]; entries: Pair[] }[] };
  chips: { cases: { chosen: string[]; motion?: boolean; classes: string | null; camera: boolean }[] };
  query: { points: Pair[]; query: string }[];
  address: { key: string; good: { value: string; points: Pair[] }[]; bad: string[] };
  geometry: { cases: { who: string; image: Pair; area: Pair; fill: boolean; level: number; middle: Pair; points: { picture: Pair; screen: Pair }[] }[] };
  boxes: { who: string; from: Pair; to: Pair; points: Pair[] | null }[];
  corners: { who: string; points: Pair[]; index: number; to: Pair; result: Pair[] }[];
  moves: { who: string; points: Pair[]; by: Pair; result: Pair[] }[];
  presses: { area: Pair; outline: Pair[]; cases: { at: Pair; reach: number; takes: string; index?: number }[]; reach: Record<string, number>; slop: { box: number; change: Record<string, number> } };
  opens: { who: string; start: number; area: number | null; at: number }[];
  goesOn: { cases: { who: string; began: string; open: string | null; allowed: boolean; goesOn: boolean }[] };
  escape: { still: string };
};
const p = ([x, y]: Pair): Point => ({ x, y });
const ps = (pairs: Pair[]) => pairs.map(p);

describe('what both clients share', () => {
  it('has the words', () => {
    expect(AREA_WORDS).toEqual(shared.words);
    expect([AREA_CAPABILITY, OUTLINE_KEY]).toEqual([shared.capability, shared.address.key]);
  });

  it.each(shared.empty)('an empty list says: $words', ({ chosen, words }) => {
    expect(areaEmptyMessage(chosen)).toBe(words);
  });

  it.each(shared.recordedSince.cases)('the record $who', ({ day, from, words, motion = false }) => {
    const { zone, now } = shared.recordedSince;
    expect(recordedSince(from, localDayKeyOf(day, zone), now, zone, motion)).toBe(words);
  });

  it.each(shared.days.cases)('$who', ({ playhead, events, list }) => {
    const found: EventSection[] = [...new Set(events)].map((key) => ({ key, label: key, count: events.filter((day) => day === key).length, countText: '', rows: [] }));
    expect(withPlayheadDay(found, playhead, playhead).map((day) => [day.key, day.count])).toEqual(list);
  });

  // The motion of shadows stood before the rabbit in the list. It is in Other movement, once.
  it.each(shared.movement.cases)('Other movement: $who', ({ stretches, motion, entries }) => {
    const S = 1_000_000;
    const events = motion.map(({ event, active, area }) => incident({
      id: nextId(), kind: 'motion', classes: [], start_us: event[0] * S, end_us: event[1] === null ? null : event[1] * S, activity_start_us: active[0] * S, activity_end_us: active[1] * S, area_us: area * S,
    }));
    const found = movementEntries(stretches.map(([from, to, in_event]) => ({ start_us: from * S, end_us: to * S, in_event })), events);
    expect(found.map(({ startUs, endUs }) => [startUs / S, endUs / S])).toEqual(entries);
  });

  it('writes an outline for the server, and takes one from an address only when the server would', () => {
    for (const { points, query } of shared.query) expect(areaQuery(ps(points))).toBe(query);
    for (const { value, points } of shared.address.good) expect(outlineFrom(value)).toEqual(ps(points));
    for (const value of shared.address.bad) expect(outlineFrom(value), value).toBeNull();
  });

  it.each(shared.chips.cases)('asks for what the chips $chosen mean in an area', ({ chosen, motion, classes, camera }) => {
    const chips = { people: 'person', vehicles: 'vehicle', animals: 'animal', camera: 'camera' } as Record<string, ListClass>;
    const params = filterParams(areaFilterFor(CAM1, chosen.map((each) => chips[each]), '0,0,1,0,1,1', motion === false ? 'faint' : 'listed', true));
    expect([params.classes ?? null, params.kinds!.split(',').includes('camera'), params.kinds!.split(',').includes('motion'), params.area]).toEqual([classes, camera, motion ?? false, '0,0,1,0,1,1']);
  });

  it.each(shared.geometry.cases)('$who: the outline sits on the picture', ({ image, area, fill, level, middle, points }) => {
    const box = fitPicture(area[0], area[1], image[0] / image[1], 2, fill ? 1 : 0);
    // `middle` in the middle of the area, as the zoom keeps it: the box's own middle.
    const zoom: Zoom = level === 1 ? UNZOOMED : { level, x: middle[0] - 0.5 / level, y: middle[1] - 0.5 / level };
    for (const { picture, screen } of points) {
      const at = toScreen({ box, zoom }, p(picture)), back = toPicture({ box, zoom }, p(screen));
      // The box starts on a whole pixel of the screen.
      expect(Math.hypot(at.x - screen[0], at.y - screen[1])).toBeLessThan(1);
      expect(back.x).toBeCloseTo(picture[0], 2);
      expect(back.y).toBeCloseTo(picture[1], 2);
    }
  });

  it.each(shared.boxes)('a box $who', ({ from, to, points }) => { expect(areaBox(p(from), p(to))).toEqual(points && ps(points)); });
  it.each(shared.corners)('$who', ({ points, index, to, result }) => { expect(moveCorner(ps(points), index, p(to))).toEqual(ps(result)); });
  it.each(shared.moves)('$who', ({ points, by, result }) => { expect(moveAll(ps(points), by[0], by[1])).toEqual(ps(result)); });

  it('a press takes the corner, the outline or nothing', () => {
    const { area, outline, cases, reach, slop } = shared.presses;
    const place: PicturePlace = { box: { left: 0, top: 0, width: area[0], height: area[1] }, zoom: UNZOOMED };
    for (const { at, reach, takes, index } of cases) expect(areaHold(ps(outline), place, p(at), reach)).toEqual(index === undefined ? { takes } : { takes, index });
    expect(AREA_REACH).toEqual(reach);
    expect([AREA_BOX_SLOP, AREA_CHANGE_SLOP]).toEqual([slop.box, slop.change]);
  });

  it.each(shared.opens)('an event opens a moment before it came in: $who', ({ start, area, at }) => {
    expect(opensAtUs(start, area)).toBe(at);
    const item = incident({ id: nextId(), start_us: start, end_us: start + 90_000_000, ...(area === null ? {} : { area_us: area }) });
    const target = rowTarget(item, null);
    expect(target.opensUs ?? target.startUs).toBe(at);
  });

  it.each(shared.goesOn.cases)('$who: goes on $goesOn', ({ began, open, allowed, goesOn }) => { expect(areaGoesOn(began, open, allowed)).toBe(goesOn); });

  it('Esc ends it before it closes anything', () => {
    const open: KeyInput = { key: 'Escape', repeat: false, signedIn: true, inDialog: false, allowed: true, areaOn: true, talkOpen: true, zoomed: true, panelUp: true, eventsUp: true };
    expect(keyAction(open)).toBe(shared.escape.still);
    expect(keyAction({ ...open, areaOn: false })).toBe('close-talk');
  });
});

describe('drawing on the picture', () => {
  function drawing(zoom: Zoom = UNZOOMED) {
    let points: readonly Point[] | null = null;
    const done: (readonly Point[])[] = [];
    const place: PicturePlace = { box: { left: 0, top: 0, width: 1000, height: 500 }, zoom };
    const draw = new AreaDraw({ place: () => place, points: () => points, show: (next) => { points = next; }, done: (next) => { done.push(next); } });
    const drag = (from: Pair, to: Pair, kind = 'mouse') => {
      draw.down({ id: 1, x: from[0], y: from[1], kind });
      draw.move({ id: 1, x: (from[0] + to[0]) / 2, y: (from[1] + to[1]) / 2, kind });
      return draw.up({ id: 1, x: to[0], y: to[1], kind });
    };
    return { draw, drag, done, get points() { return points; } };
  }

  it('a drag makes a box, searched for when the hand lets go; a click does nothing', () => {
    const d = drawing();
    expect(d.drag([200, 100], [208, 106])).toBe(false);
    expect([d.points, d.done]).toEqual([null, []]);
    d.draw.down({ id: 1, x: 200, y: 100, kind: 'mouse' });
    d.draw.move({ id: 1, x: 600, y: 400, kind: 'mouse' });
    expect(d.done).toEqual([]);
    expect(d.draw.up({ id: 1, x: 600, y: 400, kind: 'mouse' })).toBe(true);
    expect(d.done).toEqual([ps([[0.2, 0.2], [0.6, 0.2], [0.6, 0.8], [0.2, 0.8]])]);
  });

  it('then a corner, all of it, or a new one; one too small leaves the last', () => {
    const d = drawing();
    d.drag([200, 100], [600, 400]);
    d.drag([602, 398], [702, 448]);
    expect(d.points![2]).toEqual({ x: 0.7, y: 0.9 });
    expect(d.points![0]).toEqual({ x: 0.2, y: 0.2 });
    d.drag([400, 250], [500, 250]);
    expect(d.points![0]).toEqual({ x: 0.3, y: 0.2 });
    const before = d.points;
    expect(d.drag([850, 20], [950, 20])).toBe(true);
    expect(d.points).toEqual(before);
    d.drag([850, 20], [950, 120]);
    expect(d.points).toEqual(ps([[0.85, 0.04], [0.95, 0.04], [0.95, 0.24], [0.85, 0.24]]));
    expect(d.done).toHaveLength(4);
  });

  it('draws in the part of the picture that a zoom shows', () => {
    const d = drawing({ level: 4, x: 0.5, y: 0.25 });
    d.drag([0, 0], [1000, 500]);
    expect(d.points).toEqual(ps([[0.5, 0.25], [0.75, 0.25], [0.75, 0.5], [0.5, 0.5]]));
  });

  it('Esc, a second finger or a lost pointer puts a drag back', () => {
    const d = drawing();
    d.drag([200, 100], [600, 400]);
    const before = d.points;
    d.draw.down({ id: 1, x: 400, y: 250, kind: 'touch' });
    d.draw.move({ id: 1, x: 500, y: 250, kind: 'touch' });
    expect(d.points).not.toEqual(before);
    expect(d.draw.down({ id: 2, x: 700, y: 250, kind: 'touch' })).toBe(false);
    expect(d.points).toEqual(before);
    expect(d.draw.up({ id: 1, x: 500, y: 250, kind: 'touch' })).toBe(false);
    expect(d.draw.putBack()).toBe(false);
    expect(d.done).toHaveLength(1);
  });

  it('one finger that stayed down from a pinch and another begin the next one, and draw nothing', () => {
    const d = drawing();
    d.drag([200, 100], [600, 400]);
    const before = d.points;
    d.draw.down({ id: 1, x: 700, y: 100, kind: 'touch' });
    d.draw.down({ id: 2, x: 900, y: 100, kind: 'touch' }, false);
    d.draw.up({ id: 2, x: 950, y: 200, kind: 'touch' });
    expect(d.draw.down({ id: 2, x: 700, y: 50, kind: 'touch' }, false)).toBe(false);
    d.draw.move({ id: 2, x: 950, y: 450, kind: 'touch' });
    expect(d.draw.up({ id: 2, x: 950, y: 450, kind: 'touch' })).toBe(false);
    expect([d.points, d.done.length]).toEqual([before, 1]);
  });

  it('a small nudge moves it for a mouse and is a tap for a finger', () => {
    const d = drawing();
    d.drag([200, 100], [600, 400]);
    expect(d.drag([400, 250], [407, 250], 'touch')).toBe(false);
    expect(d.drag([400, 250], [409, 250], 'touch')).toBe(true);
    expect(d.drag([400, 250], [405, 250])).toBe(true);
  });

  it('meanwhile a drag neither selects nor moves the picture, and a pinch, the wheel and a ⌘ drag still do', () => {
    let zoom: Zoom = { level: 2, x: 0.25, y: 0.25 };
    const gestures = new PictureGestures({
      box: () => ({ left: 0, top: 0, width: 1000, height: 500 }), zoom: () => zoom, max: () => 16, set: (next) => { zoom = next; }, selection: () => {}, drawing: () => true,
    });
    const at = (id: number, x: number, y: number, kind = 'touch', modifier = false) => ({ id, x, y, kind, button: 0, modifier });
    expect(gestures.down(at(1, 200, 100, 'mouse'))).toBe(false);
    gestures.down(at(2, 300, 200));
    gestures.move(at(2, 400, 300));
    expect(zoom).toEqual({ level: 2, x: 0.25, y: 0.25 });
    gestures.down(at(3, 500, 300));
    gestures.move(at(3, 600, 300));
    expect(zoom.level).toBeCloseTo(4);
    gestures.cancel();
    gestures.wheel({ x: 500, y: 250, dx: 0, dy: -100, mode: 0, zoomKey: true, shift: false });
    expect(zoom.level).toBeGreaterThan(4);
    expect(gestures.down(at(1, 200, 100, 'mouse', true))).toBe(true);
  });
});

describe('the list and the timeline', () => {
  const AREA = '0.4,0.5,0.6,0.5,0.6,0.9,0.4,0.9';
  const NOW = 1_797_370_200_000_000; // 2026-12-15 14:30 in Boise
  const TODAY = localDayKeyOf(NOW, INFO.timezone);
  const MIN = 60_000_000;
  const parts: { dispose(): void }[] = [];
  afterEach(() => { for (const part of parts.splice(0)) part.dispose(); });
  const page = (...items: IncidentItem[]): IncidentPage => ({ items, next_cursor: null });

  function setup() {
    const clock = new FakeClock(), mirror = new FakeMirror();
    const single = new FakeFetch<string, IncidentItem>('IncidentItem'), pages = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const live = new LiveIncidents({ info: INFO, fetchIncident: single.fetch, clock });
    live.setMirror(mirror.state);
    const history = new IncidentHistory({ live, fetchIncidents: pages.fetch, clock }), arrivals = new Arrivals({ live });
    parts.push(history, arrivals, live);
    return { clock, mirror, pages, live, history, arrivals };
  }
  function listOf(s: ReturnType<typeof setup>, now = NOW) {
    const list = new CameraEventsList({ cameraId: CAM1, cameraName: 'Garden', live: s.live, history: s.history, arrivals: s.arrivals, classes: INFO.classes, nowUs: () => now });
    parts.unshift(list);
    return list;
  }

  /** Answers what the list asks for until it has all it wants: with what `found` has of the day, else with nothing. */
  async function answer(s: ReturnType<typeof setup>, list: CameraEventsList, ...found: IncidentItem[]) {
    do {
      for (let [ask] = s.pages.open; ask; [ask] = s.pages.open) {
        const items = found.filter((item) => item.start_us >= ask.query.start_us! && item.start_us < ask.query.end_us!);
        s.pages.ok(s.pages.calls.indexOf(ask), page(...items));
        await flush();
      }
    } while (list.loadMore());
  }

  // The camera's usual list had a cat on Saturday the 26th, and the area search said nothing was there.
  it('a search started today lists the event of 26 December, under its day', async () => {
    const now = Date.UTC(2026, 11, 30, 19) * 1000, s = setup(), list = listOf(s, now);
    const cat = incident({ id: nextId(), camera_id: CAM1, classes: [3], start_us: now - 4 * 1440 * MIN, end_us: now - 4 * 1440 * MIN + MIN, area_us: now - 4 * 1440 * MIN });
    list.setArea({ query: AREA, day: '2026-12-30' });
    await answer(s, list, cat);
    const days = () => list.sections.map((section) => [section.key, section.label, section.countText]);
    expect(days()).toEqual([['2026-12-30', 'Today', 'No events'], ['2026-12-26', 'Sat 26 Dec', '1 event']]);
    expect([list.emptyState.kind, list.reachedEnd, list.loadedDays]).toEqual(['none', true, 30]);

    // Opened, its day is the playhead's, and the list stays where it is.
    const asked = s.pages.calls.length;
    list.setScrolledDown(true);
    list.setArea({ query: AREA, day: '2026-12-26' });
    expect([days(), list.scrolledDown, s.pages.calls.length]).toEqual([[['2026-12-26', 'Sat 26 Dec', '1 event']], true, asked]);
    // A day from before the 30 is asked for too, and stands last.
    list.setArea({ query: AREA, day: '2026-11-20' });
    await answer(s, list, cat);
    expect(days().map(([key]) => key)).toEqual(['2026-12-26', '2026-11-20']);
    list.setArea(null);
    expect(list.loadedDays).toBe(2);
  });

  it('the motion of shadows does not stand before the rabbit, by the same setting as in the usual list', async () => {
    const s = setup(), list = listOf(s);
    const rabbit = incident({ id: nextId(), camera_id: CAM1, classes: [3], start_us: NOW - 4 * 1440 * MIN, end_us: NOW - 4 * 1440 * MIN + MIN, area_us: NOW - 4 * 1440 * MIN });
    list.setArea({ query: AREA, day: TODAY });
    await answer(s, list, rabbit);
    expect(list.sections.map((section) => [section.key, section.count])).toEqual([[TODAY, 0], ['2026-12-11', 1]]);
    expect(s.pages.calls.every((call) => !call.query.kinds!.includes('motion'))).toBe(true);
    list.setPlainMotion('listed');
    expect(s.pages.open[0].query.kinds).toBe('left_object,motion,object,object_removed');
  });

  it('an empty page with a cursor is not the end of a day', async () => {
    const s = setup(), list = listOf(s);
    s.pages.ok(0, page());
    s.pages.ok(1, page());
    await flush();
    list.setArea({ query: AREA, day: TODAY });
    const ask = s.pages.open.find((call) => call.query.end_us! > NOW)!;
    s.pages.ok(s.pages.calls.indexOf(ask), { items: [], next_cursor: 'more' });
    await flush();
    expect([list.loading, list.emptyState.kind, list.sections]).toEqual([true, 'none', []]);
    const more = s.pages.open.find((call) => call.query.cursor === 'more')!;
    s.pages.ok(s.pages.calls.indexOf(more), page(incident({ id: nextId(), camera_id: CAM1, start_us: NOW - 5 * MIN, end_us: NOW - 4 * MIN, area_us: NOW - 5 * MIN })));
    await flush();
    expect(list.rows).toHaveLength(1);
  });

  it('the list is of what reached the area, and comes back as it was', async () => {
    const s = setup(), list = listOf(s);
    const other = incident({ id: nextId(), camera_id: CAM1, start_us: NOW - 5 * MIN, end_us: NOW - 4 * MIN });
    s.pages.ok(0, page(other));
    s.pages.ok(1, page());
    await flush();
    expect(list.rows).toHaveLength(1);

    list.setArea({ query: AREA, day: TODAY });
    expect(list.loading).toBe(true);
    expect(s.pages.open[0].query).toMatchObject({ area: AREA, cameras: CAM1, kinds: 'left_object,object,object_removed' });
    await answer(s, list);
    expect(list.emptyState).toEqual({ kind: 'no-events', message: 'No events in this area in the last 30 days.' });
    expect(list.sections.map((section) => [section.key, section.count])).toEqual([[TODAY, 0]]);
    expect([list.canLoadMore, list.loading]).toEqual([false, false]);

    // Another outline is another list, and starts at its top.
    list.setScrolledDown(true);
    list.setArea({ query: '0,0,1,0,1,1', day: TODAY });
    expect(list.scrolledDown).toBe(false);
    list.setArea({ query: AREA, day: TODAY });
    await flush();

    list.toggleClass('person');
    await answer(s, list);
    expect(list.emptyState).toEqual({ kind: 'no-matches', message: 'No people in this area in the last 30 days.' });
    list.clearClasses();

    list.setArea(null);
    expect(list.rows.map((row) => row.id)).toEqual([other.id]);
    expect(s.pages.open).toHaveLength(0);
  });

  it('an event the mirror tells of is asked about again, and one already found keeps its moment', async () => {
    const s = setup(), list = listOf(s);
    list.setArea({ query: AREA, day: TODAY });
    const known = incident({ id: nextId(), camera_id: CAM1, start_us: NOW - 5 * MIN, end_us: null, area_us: NOW - 4 * MIN });
    await answer(s, list, known);
    const asked = s.pages.calls.length;
    const { area_us: _, ...plain } = known;
    s.live.setMirror(s.mirror.upsert(incidentEntry({ ...plain, activity_end_us: NOW - 3 * MIN }, 1)));
    expect(list.rows[0].item).toMatchObject({ area_us: known.area_us, activity_end_us: NOW - 3 * MIN });
    s.clock.advance(AREA_AGAIN_MS);
    expect(s.pages.calls).toHaveLength(asked);

    const fresh = incident({ id: nextId(), camera_id: CAM1, start_us: NOW - MIN, end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(fresh, 1)));
    // Nothing says yet that it came into the area.
    expect(list.rows).toHaveLength(1);
    s.clock.advance(AREA_AGAIN_MS);
    expect(s.pages.calls).toHaveLength(asked + 1);
    s.pages.ok(asked, page({ ...fresh, area_us: fresh.start_us }, known));
    await flush();
    expect(list.rows.map((row) => row.members.length).reduce((a, b) => a + b)).toBe(2);
  });

  it('the timeline has only what reached the area, and each mark knows where it opens', async () => {
    const s = setup(), track = new TrackEvents({ live: s.live, history: s.history });
    parts.unshift(track);
    const open = incident({ id: nextId(), camera_id: CAM1, start_us: NOW - 2 * MIN, end_us: null });
    s.live.setMirror(s.mirror.upsert(incidentEntry(open, 1)));
    const range = { cameraId: CAM1, startUs: NOW - 60 * MIN, endUs: NOW, nowUs: NOW };
    track.setRange(range);
    expect(track.events.map((event) => event.id)).toEqual([open.id]);
    track.setRange({ ...range, area: AREA });
    expect(track.events).toEqual([]);
    const found = incident({ id: nextId(), camera_id: CAM1, start_us: NOW - 30 * MIN, end_us: NOW - 20 * MIN, area_us: NOW - 25 * MIN });
    const today = s.pages.calls.findIndex((call) => !call.signal.aborted && call.query.area === AREA && call.query.end_us! > NOW);
    s.pages.ok(today, page(found));
    await flush();
    expect(track.events.map((event) => [event.id, event.opensUs])).toEqual([[found.id, NOW - 25 * MIN - 1_000_000]]);
  });
});

describe('Other movement', () => {
  const search = { camera: CAM1, area: '0,0,1,0,1,1', timeZone: 'Etc/UTC', motion: false }, DAY = 86_400_000_000;
  const day: LocalDayKey = '1970-01-02', next: LocalDayKey = '1970-01-03';
  const stretch = (at: number, in_event = false) => ({ start_us: at * 1_000_000, end_us: (at + 1) * 1_000_000, in_event });
  function setup() {
    const fetch = new FakeFetch<MovementQuery, MovementPage>('MovementPage');
    let days!: OpenDays;
    const incidents = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
    const movement = new AreaMovement({ movement: fetch.fetch, incidents: incidents.fetch }, (next) => { days = next; });
    return { fetch, incidents, movement, get days() { return days; } };
  }
  const settled = async () => { await flush(); await flush(); };

  it('a day is asked for only when opened, page after page, and leaves out what the events have', async () => {
    const s = setup();
    s.movement.of(search);
    expect(s.fetch.calls).toHaveLength(0);
    s.movement.toggle(day);
    s.fetch.ok(0, { items: [stretch(7), stretch(5, true)], recorded_from_us: 2_000_000, next_cursor: 'more' });
    await settled();
    expect(s.fetch.calls[1].query).toMatchObject({ cursor: 'more', camera: CAM1, area: search.area, start_us: DAY, end_us: 2 * DAY });
    s.fetch.ok(1, { items: [stretch(2)], recorded_from_us: 2_000_000, next_cursor: null });
    await settled();
    const listed = { kind: 'listed', entries: [{ startUs: 7_000_000, endUs: 8_000_000 }, { startUs: 2_000_000, endUs: 3_000_000 }], recordedFromUs: 2_000_000 };
    expect(s.days.get(day)).toEqual(listed);
    // Each day has its own, and closing one leaves the others.
    s.movement.toggle(next);
    expect([...s.days.values()]).toEqual([listed, { kind: 'loading' }]);
    s.movement.of({ ...search });
    expect(s.fetch.calls).toHaveLength(3);
    s.movement.toggle(next);
    expect([[...s.days.keys()], s.fetch.calls[2].signal.aborted]).toEqual([[day], true]);

    // Another outline: what is open is asked for again.
    s.movement.of({ ...search, area: '0,0,1,0,0,1' });
    expect(s.days).toEqual(new Map([[day, { kind: 'loading' }]]));
    expect(s.fetch.calls).toHaveLength(4);
    expect(s.incidents.calls).toHaveLength(0);
    s.movement.of(null);
    expect(s.days).toEqual(new Map());
  });

  it('where the list leaves plain motion out, an open day has it', async () => {
    const s = setup();
    s.movement.of({ ...search, motion: true });
    s.movement.toggle(day);
    expect(s.incidents.calls[0].query).toMatchObject({ cameras: CAM1, area: search.area, kinds: 'motion', start_us: DAY, end_us: 2 * DAY });
    s.fetch.ok(0, { items: [], recorded_from_us: null, next_cursor: null });
    const motion = (at: number) => incident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], start_us: at, end_us: at + 60_000_000, activity_start_us: at + 5_000_000, activity_end_us: at + 50_000_000, area_us: at });
    s.incidents.ok(0, { items: [motion(DAY + 60_000_000), motion(DAY - 1_000_000)], next_cursor: null });
    await settled();
    // The one that began the day before is in that day's.
    expect(s.days.get(day)).toEqual({ kind: 'listed', entries: [{ startUs: DAY + 65_000_000, endUs: DAY + 110_000_000 }], recordedFromUs: null });
  });

  it('says when it could not be asked, and asks again', async () => {
    const s = setup();
    s.movement.of(search);
    s.movement.toggle(day);
    s.fetch.network(0);
    await settled();
    expect(s.days.get(day)).toEqual({ kind: 'failed' });
    s.movement.retry(day);
    expect(s.fetch.calls).toHaveLength(2);
    s.movement.dispose();
    expect(s.fetch.calls[1].signal.aborted).toBe(true);
  });
});
