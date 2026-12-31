import { describe, expect, it } from 'vitest';
import infoFixture from '../../crates/sw-api/fixtures/info.json';
import type { IncidentItem, IncidentPage, IncidentsQuery } from '../src/lib/sw/api';
import { IncidentHistory, LiveIncidents, classNamesMap, classParents, eventHeadline } from '../src/ui/events';
import { buildPreviewCard } from '../src/ui/timeline/card';
import { buildTrackItems, effectiveEventEndUs } from '../src/ui/timeline/events';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { TrackEvents, incidentToTimelineEvent } from '../src/ui/timeline/track-events';
import { DAY_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';
import {
  CAM1,
  CAM2,
  FakeClock,
  FakeFetch,
  FakeMirror,
  INFO,
  INFO_WITHOUT_ANALYSIS,
  fixtureOpened,
  flush,
  incident,
  incidentEntry,
  nextId,
  openIncident,
} from './events-fakes';

const BOISE = INFO.timezone;
const boiseAt = (day: number, hour: number, minute = 0, second = 0) =>
  localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, BOISE);

function harness(info = INFO) {
  const clock = new FakeClock();
  const fetchIncident = new FakeFetch<string, IncidentItem>('IncidentItem');
  const fetchIncidents = new FakeFetch<IncidentsQuery, IncidentPage>('IncidentPage');
  const mirror = new FakeMirror();
  const live = new LiveIncidents({ info, fetchIncident: fetchIncident.fetch, clock, random: () => 0 });
  live.setMirror(mirror.state);
  const history = new IncidentHistory({ live, fetchIncidents: fetchIncidents.fetch, clock, random: () => 0 });
  const adapter = new TrackEvents({ live, history, classes: infoFixture.classes });
  return { clock, fetchIncident, fetchIncidents, mirror, live, history, adapter };
}

describe('TrackEvents adapter (incidents -> timeline track)', () => {
  it('loads the day before so an incident starting at 23:30 and crossing midnight is drawn on the new day', async () => {
    const { fetchIncidents, adapter } = harness();
    const viewStart = boiseAt(13, 0, 5);
    const viewEnd = boiseAt(13, 1, 5);

    let notices = 0;
    adapter.subscribe(() => notices++);
    adapter.setRange({ cameraId: CAM1, startUs: viewStart, endUs: viewEnd });

    // IncidentHistory requests newest day (Dec 13) and day before (Dec 12) in parallel (MAX_IN_FLIGHT = 2).
    expect(fetchIncidents.calls).toHaveLength(2);
    expect(fetchIncidents.calls[0].query.cameras).toBe(CAM1);

    const midnightCrossing = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object',
      classes: [305], // deer (parent 3 = animal)
      start_us: boiseAt(12, 23, 30),
      end_us: boiseAt(13, 0, 15),
      activity_start_us: boiseAt(12, 23, 30, 5),
      activity_end_us: boiseAt(13, 0, 14, 50),
    });
    const earlyMorning = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object',
      classes: [1],
      start_us: boiseAt(13, 0, 40),
      end_us: boiseAt(13, 0, 42),
      activity_start_us: boiseAt(13, 0, 40, 5),
      activity_end_us: boiseAt(13, 0, 41, 50),
    });

    fetchIncidents.ok(0, { items: [earlyMorning], next_cursor: null });
    fetchIncidents.ok(1, { items: [midnightCrossing], next_cursor: null });
    await flush();

    expect(notices).toBeGreaterThan(0);
    expect(adapter.events.map((e) => e.id)).toEqual([midnightCrossing.id, earlyMorning.id]);
    // Uses start_us..end_us (server pre/post-roll, no client padding) and maps species 305 -> animal + Deer headline
    expect(adapter.events[0]).toEqual({
      id: midnightCrossing.id,
      startUs: boiseAt(12, 23, 30),
      endUs: boiseAt(13, 0, 15),
      classes: ['animal'],
      headline: 'Deer',
    });
  });

  it('draws open events from the fixture mirror transaction as active, growing with now, then settles on final row', async () => {
    const { live, fetchIncident, fetchIncidents, adapter } = harness();
    const openedState = fixtureOpened(); // opens incident 00000000-0000-4000-8000-00000000000d on CAM1 at 1799999995000000
    const startUs = 1799999900_000_000;
    const endUs = 1800003500_000_000;

    adapter.setRange({ cameraId: CAM1, startUs, endUs });
    fetchIncidents.ok(0, { items: [], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();
    expect(adapter.events).toEqual([]);

    live.setMirror(openedState);
    expect(adapter.events).toHaveLength(1);
    const activeEv = adapter.events[0];
    expect(activeEv.id).toBe('00000000-0000-4000-8000-00000000000d');
    expect(activeEv.active).toBe(true);
    expect(activeEv.startUs).toBe(1799999995_000_000);
    // Open incident uses activity_end_us as floor and grows with nowUs via effectiveEventEndUs
    expect(activeEv.endUs).toBe(1800000002_000_000);
    expect(effectiveEventEndUs(activeEv, 1800000020_000_000)).toBe(1800000020_000_000);

    // When the incident leaves the mirror (closing) and final row lands from GET /incidents/{id}
    const mirror2 = new FakeMirror([incidentEntry(openIncident({ id: activeEv.id, camera_id: CAM1 }))]);
    live.setMirror(mirror2.state);
    const finalRow = incident({ id: activeEv.id, camera_id: CAM1, start_us: 1799999995_000_000, end_us: 1800000012_000_000 });
    live.setMirror(mirror2.end(finalRow, 2));
    expect(adapter.events[0].active).toBeUndefined(); // closing, no longer pulsing

    expect(fetchIncident.calls).toHaveLength(1);
    fetchIncident.ok(0, finalRow);
    await flush();
    expect(adapter.events).toHaveLength(1);
    expect(adapter.events[0].active).toBeUndefined();
    expect(adapter.events[0].startUs).toBe(1799999995_000_000);
    expect(adapter.events[0].endUs).toBe(1800000012_000_000);
  });

  it('maps species with parents and orders multi-class incidents by PRIMARY_CLASS_ORDER', () => {
    const { live } = harness();
    const names = new Map(infoFixture.classes.map((c) => [c.code, c.name]));

    // Species 306 = mountain lion (parent 3 = animal) + 1 = person
    const multi = incident({
      id: nextId(),
      classes: [306, 1],
      start_us: boiseAt(13, 10),
      end_us: boiseAt(13, 10, 1),
    });
    const ev = incidentToTimelineEvent(multi, live.parents, { classNames: names });
    expect(ev.classes).toEqual(['person', 'animal']);
    expect(ev.headline).toBe('Person');

    // Unknown species code 399 falls back through topClass (Math.floor(399/100) = 3 -> animal)
    const unknownSpecies = incident({
      id: nextId(),
      classes: [399],
      start_us: boiseAt(13, 11),
      end_us: boiseAt(13, 11, 1),
    });
    expect(incidentToTimelineEvent(unknownSpecies, live.parents, { classNames: names }).classes).toEqual(['animal']);

    // Motion kind becomes plain motion
    const mot = incident({
      id: nextId(),
      kind: 'motion',
      classes: [],
      motion_peak: 0.4,
      start_us: boiseAt(13, 12),
      end_us: boiseAt(13, 12, 1),
    });
    expect(incidentToTimelineEvent(mot, live.parents, { classNames: names }).classes).toEqual(['motion']);
    // A rider is drawn as a person and marked as one more vehicle for the counts; not where a vehicle is there already.
    const rider = incident({ classes: [101] });
    expect(incidentToTimelineEvent(rider, live.parents, { classNames: names })).toMatchObject({ classes: ['person'], rider: true });
    expect(incidentToTimelineEvent({ ...rider, classes: [101, 202] }, live.parents, { classNames: names }).rider).toBeUndefined();
    expect(incidentToTimelineEvent({ ...rider, classes: [1] }, live.parents, { classNames: names }).rider).toBeUndefined();
  });

  it('respects plain motion on (faint/listed) and off (hidden)', async () => {
    const { fetchIncidents, adapter } = harness();
    const startUs = boiseAt(13, 10);
    const endUs = boiseAt(13, 11);

    const obj = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [2], start_us: boiseAt(13, 10, 15), end_us: boiseAt(13, 10, 16) });
    const mot = incident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], motion_peak: 0.3, start_us: boiseAt(13, 10, 30), end_us: boiseAt(13, 10, 31) });

    adapter.setRange({ cameraId: CAM1, startUs, endUs, plainMotion: 'faint' });
    expect(fetchIncidents.calls[0].query.kinds).toBe('left_object,motion,object,object_removed');
    fetchIncidents.ok(0, { items: [mot, obj], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();
    expect(adapter.events.map((e) => e.id)).toEqual([obj.id, mot.id]);

    // Switching to hidden requests object and left-object kinds and omits plain motion
    adapter.setRange({ cameraId: CAM1, startUs, endUs, plainMotion: 'hidden' });
    expect(fetchIncidents.calls[2].query.kinds).toBe('left_object,object,object_removed');
    fetchIncidents.ok(2, { items: [obj], next_cursor: null });
    fetchIncidents.ok(3, { items: [], next_cursor: null });
    await flush();
    expect(adapter.events.map((e) => e.id)).toEqual([obj.id]);
  });

  it('maps left_object and object_removed incidents to left_object marks with with_person in the headline', () => {
    const { live } = harness();
    const left = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'left_object',
      classes: [],
      with_person: true,
      start_us: boiseAt(13, 10, 0),
      end_us: boiseAt(13, 10, 30),
    });
    const removed = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object_removed',
      classes: [],
      with_person: false,
      start_us: boiseAt(13, 10, 40),
      end_us: boiseAt(13, 11, 10),
    });
    expect(incidentToTimelineEvent(left, live.parents)).toEqual({
      id: left.id,
      startUs: left.start_us,
      endUs: left.end_us,
      classes: ['left_object'],
      headline: 'Left object · with a person',
    });
    expect(incidentToTimelineEvent(removed, live.parents)).toEqual({
      id: removed.id,
      startUs: removed.start_us,
      endUs: removed.end_us,
      classes: ['left_object'],
      headline: 'Object removed',
    });
  });

  it('gives the exact same real incidents on a 24 h view, with clustering left to buildTrackItems', async () => {
    const { fetchIncidents, adapter } = harness();
    const startUs = boiseAt(13, 0, 0);
    const endUs = startUs + DAY_US;

    // A 4 min 40 s single incident (would have been inflated to 6 events by overlap buckets) plus a real 3-event cluster
    const longSingle = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object',
      classes: [1],
      start_us: boiseAt(13, 8, 0),
      end_us: boiseAt(13, 8, 4, 40),
    });
    const c1 = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [1], start_us: boiseAt(13, 14, 0), end_us: boiseAt(13, 14, 1) });
    const c2 = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [2], start_us: boiseAt(13, 14, 5), end_us: boiseAt(13, 14, 6) });
    const c3 = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [305], start_us: boiseAt(13, 14, 10), end_us: boiseAt(13, 14, 11) });
    const prevDay = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [2], start_us: boiseAt(12, 23, 50), end_us: boiseAt(13, 0, 5) });

    adapter.setRange({ cameraId: CAM1, startUs, endUs });
    // Queries Dec 13 and Dec 12 (the day before)
    expect(fetchIncidents.calls).toHaveLength(2);
    fetchIncidents.ok(0, { items: [c3, c2, c1, longSingle], next_cursor: null });
    fetchIncidents.ok(1, { items: [prevDay], next_cursor: null });
    await flush();

    expect(adapter.events.map((e) => e.id)).toEqual([prevDay.id, longSingle.id, c1.id, c2.id, c3.id]);
    const view = createTimelineView({ model: 'moving', playheadUs: endUs, spanUs: DAY_US, widthPx: 1000, viewEndUs: endUs });
    const layout = buildTrackItems(adapter.events, view, 'mouse', endUs);
    // prevDay is 1 mark, longSingle stays 1 mark (NOT a cluster of 6!), and c1+c2+c3 form 1 cluster of 3
    expect(layout.items.map((it) => (it.type === 'cluster' ? `cluster:${it.count}` : it.event.id))).toEqual([
      prevDay.id,
      longSingle.id,
      'cluster:3',
    ]);
  });

  it('allocates nothing and notifies nobody when panning inside loaded days or when another camera changes', async () => {
    const { fetchIncidents, mirror, live, adapter } = harness();
    const startUs = boiseAt(13, 10, 0);
    const endUs = boiseAt(13, 11, 0);

    adapter.setRange({ cameraId: CAM1, startUs, endUs });
    const ev1 = incident({ id: nextId(), camera_id: CAM1, start_us: boiseAt(13, 10, 20), end_us: boiseAt(13, 10, 21) });
    fetchIncidents.ok(0, { items: [ev1], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    const ref = adapter.events;
    let notices = 0;
    const unsub = adapter.subscribe(() => notices++);

    // Pan by 5 minutes within the same local day -> exact same array, 0 notices, 0 new requests
    adapter.setRange({ cameraId: CAM1, startUs: startUs + 5 * MIN_US, endUs: endUs + 5 * MIN_US });
    expect(adapter.events).toBe(ref);
    expect(notices).toBe(0);
    expect(fetchIncidents.calls).toHaveLength(2);

    // An incident opens on CAM2 -> CAM1's adapter allocates nothing and notifies nobody
    const otherCam = openIncident({ id: nextId(), camera_id: CAM2, start_us: boiseAt(13, 10, 30) });
    live.setMirror(mirror.upsert(incidentEntry(otherCam)));
    expect(adapter.events).toBe(ref);
    expect(notices).toBe(0);

    // Unsubscribe stops notifications cleanly
    unsub();
    const onCam1 = openIncident({ id: nextId(), camera_id: CAM1, start_us: boiseAt(13, 10, 45) });
    live.setMirror(mirror.upsert(incidentEntry(onCam1)));
    expect(adapter.events).toHaveLength(2);
    expect(notices).toBe(0);
  });

  it('returns empty events when analysis.v1 is absent and stops cleanly on dispose', () => {
    const { mirror, live, adapter } = harness(INFO_WITHOUT_ANALYSIS);
    expect(adapter.isAvailable).toBe(false);
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10), endUs: boiseAt(13, 11) });
    expect(adapter.events).toEqual([]);

    let notices = 0;
    adapter.subscribe(() => notices++);
    adapter.dispose();
    live.setInfo(INFO);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM1 }))));
    expect(notices).toBe(0);
  });

  it('turns object incidents of unknown or future classes into marks (never plain motion) and keeps them when motion is hidden', async () => {
    const extraClasses = [...infoFixture.classes, { code: 4, name: 'package', parent: null }];
    const { fetchIncidents, live, history } = harness();
    const adapter = new TrackEvents({ live, history, classes: extraClasses });

    const unkCode0 = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [0], start_us: boiseAt(13, 10, 5), end_us: boiseAt(13, 10, 6) });
    const futureCls = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [4], start_us: boiseAt(13, 10, 15), end_us: boiseAt(13, 10, 16) });
    const emptyObj = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [], start_us: boiseAt(13, 10, 25), end_us: boiseAt(13, 10, 26) });
    const plainMot = incident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], start_us: boiseAt(13, 10, 35), end_us: boiseAt(13, 10, 36) });

    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10, 0), endUs: boiseAt(13, 11, 0), plainMotion: 'faint' });
    fetchIncidents.ok(0, { items: [plainMot, emptyObj, futureCls, unkCode0], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    expect(adapter.events.map((e) => ({ id: e.id, classes: e.classes, headline: e.headline }))).toEqual([
      { id: unkCode0.id, classes: ['unknown'], headline: 'Unknown' },
      { id: futureCls.id, classes: ['unknown'], headline: 'Package' },
      { id: emptyObj.id, classes: ['unknown'], headline: 'Unknown' },
      { id: plainMot.id, classes: ['motion'], headline: undefined },
    ]);

    // Switching plainMotion to 'hidden' hides ONLY kind:'motion', keeping every unknown/future object incident
    const callIdx = fetchIncidents.calls.length;
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10, 0), endUs: boiseAt(13, 11, 0), plainMotion: 'hidden' });
    fetchIncidents.ok(callIdx, { items: [emptyObj, futureCls, unkCode0], next_cursor: null });
    fetchIncidents.ok(callIdx + 1, { items: [], next_cursor: null });
    await flush();

    expect(adapter.events.map((e) => e.id)).toEqual([unkCode0.id, futureCls.id, emptyObj.id]);
    expect(adapter.events.every((e) => e.classes.includes('unknown'))).toBe(true);
    adapter.dispose();
  });

  it('keeps a closing incident at its last drawn end until the final row lands (no shrink and regrow)', async () => {
    let nowUs = boiseAt(13, 10, 5, 10);
    const { fetchIncident, fetchIncidents, mirror, live, history } = harness();
    const adapter = new TrackEvents({ live, history, classes: infoFixture.classes });

    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10, 0), endUs: boiseAt(13, 11, 0), nowUs });
    fetchIncidents.ok(0, { items: [], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    // Incident opens at 10:05:00 with activity_end_us at 10:05:05, while nowUs is 10:05:10
    const open = openIncident({
      id: nextId(),
      camera_id: CAM1,
      start_us: boiseAt(13, 10, 5, 0),
      activity_start_us: boiseAt(13, 10, 5, 1),
      activity_end_us: boiseAt(13, 10, 5, 5),
      classes: [1],
    });
    live.setMirror(mirror.upsert(incidentEntry(open)));
    expect(adapter.events).toHaveLength(1);
    expect(adapter.events[0].active).toBe(true);
    expect(effectiveEventEndUs(adapter.events[0], nowUs)).toBe(boiseAt(13, 10, 5, 10));

    // Clock advances to 10:05:15 while still open (post-roll growing on screen)
    nowUs = boiseAt(13, 10, 5, 15);
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10, 0), endUs: boiseAt(13, 11, 0), nowUs });
    expect(effectiveEventEndUs(adapter.events[0], nowUs)).toBe(boiseAt(13, 10, 5, 15));

    // Incident leaves the mirror (closing: GET /incidents/{id} in flight) -> freezes at 10:05:15, does NOT shrink to 10:05:05!
    const finalRow = { ...open, end_us: boiseAt(13, 10, 5, 16) };
    live.setMirror(mirror.end(finalRow, 2));
    expect(adapter.events).toHaveLength(1);
    expect(adapter.events[0].active).toBeUndefined();
    expect(adapter.events[0].endUs).toBe(boiseAt(13, 10, 5, 15));
    expect(effectiveEventEndUs(adapter.events[0], nowUs)).toBe(boiseAt(13, 10, 5, 15));

    // Clock advances further while final row is still in flight -> stays steady at 10:05:15
    nowUs = boiseAt(13, 10, 5, 19);
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 10, 0), endUs: boiseAt(13, 11, 0), nowUs });
    expect(adapter.events[0].endUs).toBe(boiseAt(13, 10, 5, 15));

    // Final row lands with exact server end_us = 10:05:16
    fetchIncident.ok(0, finalRow);
    await flush();
    expect(adapter.events).toHaveLength(1);
    expect(adapter.events[0].active).toBeUndefined();
    expect(adapter.events[0].endUs).toBe(boiseAt(13, 10, 5, 16));
    adapter.dispose();
  });

  it('checks cached day bounds in setRange without calling setQuery until the view crosses a local midnight', async () => {
    const { fetchIncidents, history, adapter } = harness();
    let setQueries = 0;
    const origSetQuery = history.setQuery.bind(history);
    history.setQuery = (q) => {
      setQueries++;
      origSetQuery(q);
    };

    // Initial range inside 2026-12-13 [00:00, 24:00)
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 0, 0), endUs: boiseAt(14, 0, 0) });
    expect(setQueries).toBe(1);
    fetchIncidents.ok(0, { items: [], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    // Panning/zooming anywhere strictly inside [Dec 13 00:00, Dec 14 00:00] never re-queries
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 6, 0), endUs: boiseAt(13, 23, 59, 59) });
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 0, 0), endUs: boiseAt(14, 0, 0) });
    expect(setQueries).toBe(1);

    // Crossing midnight by 1 µs past Dec 14 00:00 triggers a new query for [Dec 14, Dec 13, Dec 12]
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 12, 0), endUs: boiseAt(14, 0, 0) + 1 });
    expect(setQueries).toBe(2);

    // Stepping back to end exactly at Dec 14 00:00 drops Dec 14 cleanly
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 12, 0), endUs: boiseAt(14, 0, 0) });
    expect(setQueries).toBe(3);

    // Crossing backward by 1 µs before Dec 13 00:00 adds Dec 12 to the view (and queries Dec 11 before it)
    adapter.setRange({ cameraId: CAM1, startUs: boiseAt(13, 0, 0) - 1, endUs: boiseAt(13, 12, 0) });
    expect(setQueries).toBe(4);
    adapter.dispose();
  });

  it.each([
    { classes: [1, 303], fullLabel: 'Person', topOnlyLabel: 'Person', dot: 'person' },
    { classes: [2, 303], fullLabel: 'Vehicle', topOnlyLabel: 'Vehicle', dot: 'vehicle' },
    { classes: [302, 303], fullLabel: 'Cat', topOnlyLabel: 'Animal', dot: 'animal' },
    { classes: [3, 303], fullLabel: 'Dog', topOnlyLabel: 'Animal', dot: 'animal' },
  ] as const)(
    'gives multi-class incident $classes the primary class label on mark, preview card and list ($fullLabel full, $topOnlyLabel top-level only)',
    ({ classes, fullLabel, topOnlyLabel, dot }) => {
      const startUs = boiseAt(13, 10, 0);
      const endUs = boiseAt(13, 10, 1);
      const nowUs = boiseAt(13, 12, 0);
      const item = incident({ id: nextId(), classes: [...classes], zone_ids: [], start_us: startUs, end_us: endUs });
      const view = { spanUs: 60 * MIN_US, widthPx: 1000 };

      const fullTable = infoFixture.classes;
      const topOnlyTable = infoFixture.classes.filter((c) => c.parent === null);

      for (const [table, expectedLabel] of [
        [fullTable, fullLabel],
        [topOnlyTable, topOnlyLabel],
      ] as const) {
        const parents = classParents(table);
        const names = classNamesMap(table);
        const mark = incidentToTimelineEvent(item, parents, { classNames: names });
        const card = buildPreviewCard({
          timeUs: startUs,
          nowUs,
          timeZone: BOISE,
          view,
          coverage: { kind: 'recorded' },
          interaction: 'hover',
          event: mark,
        });
        expect(mark.headline).toBe(expectedLabel);
        expect(card.stateDot).toBe(dot);
        expect(card.label).toBe(expectedLabel);
        expect(eventHeadline(item, names, parents)).toBe(expectedLabel);
      }
    },
  );

  it('maps camera incidents to their own class and camera_kind title and asks for camera in kinds', async () => {
    const { fetchIncidents, adapter } = harness();
    const startUs = boiseAt(13, 10);
    const endUs = boiseAt(13, 11);
    const cases = [
      ['person', 'Person (camera)'],
      ['line_crossing', 'Line crossing (camera)'],
      ['motion', 'Motion (camera)'],
      ['intrusion', 'Intrusion (camera)'],
      ['vehicle', 'Vehicle (camera)'],
    ] as const;
    const camItems = cases.map(([camera_kind], i) => incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'camera',
      camera_kind,
      topic: `topic/${camera_kind}`,
      classes: [],
      zone_ids: [],
      start_us: boiseAt(13, 10, i * 5),
      end_us: boiseAt(13, 10, i * 5 + 1),
    }));

    adapter.setRange({ cameraId: CAM1, startUs, endUs, plainMotion: 'hidden', includeCamera: true });
    expect(fetchIncidents.calls[0].query.kinds).toBe('camera,left_object,object,object_removed');
    fetchIncidents.ok(0, { items: camItems, next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    expect(adapter.events.map((e) => [e.classes, e.headline])).toEqual(
      cases.map(([, label]) => [['camera'], label]),
    );

    const card = buildPreviewCard({
      timeUs: camItems[0].start_us,
      nowUs: endUs,
      timeZone: BOISE,
      view: { spanUs: 60 * MIN_US, widthPx: 1000 },
      coverage: { kind: 'recorded' },
      interaction: 'hover',
      event: adapter.events[0],
    });
    expect(card.stateDot).toBe('camera');
    // The camera's icon says the rest: the card has no room for it.
    expect(card.label).toBe('Person');

    adapter.setRange({ cameraId: CAM1, startUs, endUs, plainMotion: 'faint', includeCamera: true });
    expect(fetchIncidents.calls[2].query.kinds).toBe('camera,left_object,motion,object,object_removed');
  });

  it('exposes left_object and object_removed incidents with a region, keeping the same reference when unchanged', async () => {
    const { fetchIncidents, adapter } = harness();
    const viewStart = boiseAt(13, 10, 0);
    const viewEnd = boiseAt(13, 11, 0);
    adapter.setRange({ cameraId: CAM1, startUs: viewStart, endUs: viewEnd });

    const left = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'left_object',
      classes: [],
      start_us: boiseAt(13, 10, 10),
      end_us: boiseAt(13, 10, 40),
      region: { x: 0.2, y: 0.3, width: 0.1, height: 0.15 },
      with_person: true,
    });
    const removed = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object_removed',
      classes: [],
      start_us: boiseAt(13, 10, 45),
      end_us: boiseAt(13, 11, 15),
      region: { x: 0.2, y: 0.3, width: 0.1, height: 0.15 },
      with_person: false,
    });
    const withoutRegion = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'left_object',
      classes: [],
      start_us: boiseAt(13, 10, 5),
      end_us: boiseAt(13, 10, 20),
      region: null,
    });
    const person = incident({
      id: nextId(),
      camera_id: CAM1,
      kind: 'object',
      classes: [1],
      start_us: boiseAt(13, 10, 12),
      end_us: boiseAt(13, 10, 18),
    });

    fetchIncidents.ok(0, { items: [removed, person, left, withoutRegion], next_cursor: null });
    fetchIncidents.ok(1, { items: [], next_cursor: null });
    await flush();

    expect(adapter.leftObjects.map((item) => item.id)).toEqual([left.id, removed.id]);
    const ref = adapter.leftObjects;
    adapter.setRange({ cameraId: CAM1, startUs: viewStart + MIN_US, endUs: viewEnd });
    expect(adapter.leftObjects).toBe(ref);
    adapter.dispose();
  });
});
