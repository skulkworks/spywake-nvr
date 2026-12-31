import { describe, expect, it } from 'vitest';
import incidentsPageFixture from '../../crates/sw-api/fixtures/incidents-page.json';
import type { IncidentItem } from '../src/lib/sw/api';
import { valid } from '../src/lib/sw/schema';
import {
  ALL_EVENT_KINDS,
  analysisAvailable,
  classParents,
  DEFAULT_KINDS,
  filterKey,
  filterParams,
  incidentDay,
  isLeftObjectKind,
  LEFT_OBJECTS_CAPABILITY,
  matchesFilter,
  newestFirst,
  normalizeFilter,
  OBJECT_AND_LEFT_KINDS,
  countsAsVehicle,
  topClass,
} from '../src/ui/events/filter';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';

const base = incidentsPageFixture.items[0] as IncidentItem;
const CAM1 = '00000000-0000-4000-8000-000000000002';
const CAM2 = '00000000-0000-4000-8000-000000000003';
const ZONE1 = '00000000-0000-4000-8000-000000000010';
const ZONE2 = '00000000-0000-4000-8000-000000000011';
const CLASSES = [
  { code: 0, name: 'unknown', parent: null },
  { code: 1, name: 'person', parent: null },
  { code: 2, name: 'vehicle', parent: null },
  { code: 3, name: 'animal', parent: null },
  { code: 305, name: 'deer', parent: 3 },
  { code: 306, name: 'mountain lion', parent: 3 },
];
const parents = classParents(CLASSES);

function incident(change: Partial<IncidentItem>): IncidentItem {
  const item = { ...base, ...change };
  expect(valid('IncidentItem', item)).toBe(true);
  return item;
}

describe('availability', () => {
  it.each([
    { capabilities: ['footage.mirror', 'analysis.v1'], expected: true },
    { capabilities: ['footage.mirror'], expected: false },
    { capabilities: [], expected: false },
  ])('reads analysis.v1 from /info ($capabilities)', ({ capabilities, expected }) => {
    expect(analysisAvailable({ capabilities })).toBe(expected);
  });

  it('says unavailable with no information', () => {
    expect(analysisAvailable(null)).toBe(false);
    expect(analysisAvailable(undefined)).toBe(false);
  });
});

describe('filters', () => {
  it('normalizes so filters that mean the same share one key', () => {
    const a = { cameras: [CAM2, CAM1, CAM2], classes: [3, 1], kinds: ['object'], zones: [] };
    const b = { cameras: [CAM1, CAM2], classes: [1, 3, 3], kinds: ['object'] };
    expect(normalizeFilter(a)).toEqual({ cameras: [CAM1, CAM2], classes: [1, 3], kinds: ['object'], zones: [], removed: [] });
    expect(filterKey(a)).toBe(filterKey(b));
    expect(filterKey({})).not.toBe(filterKey({ kinds: ['object'] }));
    expect(filterKey({ classes: [1] })).not.toBe(filterKey({ classes: [10] }));
    // Cameras left out on this side make another key; none keeps the key every cache already has.
    expect(filterKey({ kinds: ['object'], removed: [CAM1] })).not.toBe(filterKey({ kinds: ['object'] }));
    expect(filterKey({ kinds: ['object'], removed: [] })).toBe(filterKey({ kinds: ['object'] }));
  });

  it('leaves out the incidents of cameras that left the catalog, and never sends them', () => {
    const filter = normalizeFilter({ removed: [CAM2] });
    const item = { camera_id: CAM2, kind: 'object', classes: [1], zone_ids: [] } as unknown as Parameters<typeof matchesFilter>[0];
    expect(matchesFilter(item, filter, new Map())).toBe(false);
    expect(matchesFilter({ ...item, camera_id: CAM1 }, filter, new Map())).toBe(true);
    expect(filterParams({ removed: [CAM2] })).toEqual({});
  });

  it.each([
    { filter: {}, params: {} },
    { filter: { cameras: [CAM2, CAM1] }, params: { cameras: `${CAM1},${CAM2}` } },
    { filter: { classes: [305, 1], kinds: ['object'] }, params: { classes: '1,305', kinds: 'object' } },
    { filter: { zones: [ZONE2, ZONE1], cameras: [], classes: [] }, params: { zones: `${ZONE1},${ZONE2}` } },
    {
      filter: { cameras: [CAM1], classes: [3], kinds: ['motion', 'object'], zones: [ZONE1] },
      params: { cameras: CAM1, classes: '3', zones: ZONE1, kinds: 'motion,object' },
    },
  ])('turns $filter into query parameters', ({ filter, params }) => {
    expect(filterParams(filter)).toEqual(params);
  });
});

describe('classes', () => {
  it.each([
    [1, 1], [3, 3], [305, 3], [306, 3],
    // Codes /info does not list follow the contract's rule.
    [307, 3], [201, 2], [42, 42],
  ])('code %i belongs to %i', (code, top) => {
    expect(topClass(code, parents)).toBe(top);
  });
});

describe('matching an incident as the server does', () => {
  const deer = incident({ classes: [305], zone_ids: [ZONE1] });
  const person = incident({ classes: [1], zone_ids: [] });
  const motion = incident({ kind: 'motion', classes: [] });
  const doorbell = incident({ kind: 'doorbell', classes: [] });

  it.each([
    { label: 'no filter takes object and motion', item: deer, filter: {}, expected: true },
    { label: 'no filter takes plain motion', item: motion, filter: {}, expected: true },
    { label: 'no filter leaves out a later kind', item: doorbell, filter: {}, expected: false },
    { label: 'no filter leaves out left_object (server default)', item: incident({ kind: 'left_object', classes: [] }), filter: {}, expected: false },
    { label: 'no filter leaves out object_removed (server default)', item: incident({ kind: 'object_removed', classes: [] }), filter: {}, expected: false },
    { label: 'OBJECT_AND_LEFT_KINDS matches left_object and object_removed', item: incident({ kind: 'left_object', classes: [] }), filter: { kinds: OBJECT_AND_LEFT_KINDS }, expected: true },
    { label: 'OBJECT_AND_LEFT_KINDS matches object_removed', item: incident({ kind: 'object_removed', classes: [] }), filter: { kinds: OBJECT_AND_LEFT_KINDS }, expected: true },
    { label: 'ALL_EVENT_KINDS matches motion and left_object', item: incident({ kind: 'object_removed', classes: [] }), filter: { kinds: ALL_EVENT_KINDS }, expected: true },
    { label: 'a class filter leaves out classless left_object', item: incident({ kind: 'left_object', classes: [] }), filter: { kinds: ALL_EVENT_KINDS, classes: [1] }, expected: false },
    { label: 'a named later kind', item: doorbell, filter: { kinds: ['doorbell'] }, expected: true },
    { label: 'object only leaves out motion', item: motion, filter: { kinds: ['object'] }, expected: false },
    { label: 'a parent matches its species', item: deer, filter: { classes: [3] }, expected: true },
    { label: 'a species matches itself', item: deer, filter: { classes: [305] }, expected: true },
    { label: 'a species does not match another species', item: deer, filter: { classes: [306] }, expected: false },
    { label: 'a species does not match its parent', item: incident({ classes: [3] }), filter: { classes: [305] }, expected: false },
    { label: 'any chosen class', item: person, filter: { classes: [3, 1] }, expected: true },
    { label: 'a class filter leaves out classless motion', item: motion, filter: { classes: [1] }, expected: false },
    { label: 'another class', item: person, filter: { classes: [2] }, expected: false },
    { label: 'a chosen camera', item: deer, filter: { cameras: [CAM1] }, expected: true },
    { label: 'another camera', item: deer, filter: { cameras: [CAM2] }, expected: false },
    { label: 'any chosen zone', item: deer, filter: { zones: [ZONE2, ZONE1] }, expected: true },
    { label: 'no zone when a zone is chosen', item: person, filter: { zones: [ZONE1] }, expected: false },
    { label: 'every field at once', item: deer, filter: { cameras: [CAM1], classes: [3], kinds: ['object'], zones: [ZONE1] }, expected: true },
  ])('$label', ({ item, filter, expected }) => {
    expect(matchesFilter(item, normalizeFilter(filter), parents)).toBe(expected);
  });
  it('identifies left-object kinds and keeps default kinds matched to the server', () => {
    expect(LEFT_OBJECTS_CAPABILITY).toBe('incidents.left_objects');
    expect(DEFAULT_KINDS).toEqual(['motion', 'object']);
    expect(OBJECT_AND_LEFT_KINDS).toEqual(['left_object', 'object', 'object_removed']);
    expect(ALL_EVENT_KINDS).toEqual(['left_object', 'motion', 'object', 'object_removed']);
    expect(isLeftObjectKind('left_object')).toBe(true);
    expect(isLeftObjectKind('object_removed')).toBe(true);
    expect(isLeftObjectKind('object')).toBe(false);
    expect(isLeftObjectKind('motion')).toBe(false);
  });
});

describe('the day an incident belongs to', () => {
  const tz = 'America/Boise';
  const at = (day: number, hour: number, minute: number) =>
    localDateTimeToUtcUs({ year: 2026, month: 11, day }, hour, minute, 0, tz);

  it('is the local day it starts, even when it ends after midnight', () => {
    expect(incidentDay(incident({ start_us: at(10, 23, 58), end_us: at(11, 0, 3) }), tz)).toBe('2026-11-10');
    expect(incidentDay(incident({ start_us: at(11, 0, 0), end_us: at(11, 0, 3) }), tz)).toBe('2026-11-11');
  });

  it('follows the clock change: 00:30 on the 25-hour day of 1 November 2026 and 23:30 on it', () => {
    expect(incidentDay({ start_us: at(1, 0, 30) }, tz)).toBe('2026-11-01');
    expect(incidentDay({ start_us: at(1, 23, 30) }, tz)).toBe('2026-11-01');
    expect(at(2, 0, 0) - at(1, 0, 0)).toBe(25 * 3_600_000_000);
  });

  it('orders newest first by start, then by ID', () => {
    const a = { start_us: 2, id: 'a' };
    const b = { start_us: 2, id: 'b' };
    const c = { start_us: 1, id: 'c' };
    expect([c, a, b].sort(newestFirst)).toEqual([b, a, c]);
  });
});

describe('vehicles and riders', () => {
  const KINDS = classParents([
    { code: 1, name: 'person', parent: null }, { code: 2, name: 'vehicle', parent: null },
    { code: 101, name: 'cyclist', parent: 1 }, { code: 102, name: 'motorcyclist', parent: 1 },
    { code: 201, name: 'car', parent: 2 }, { code: 202, name: 'bicycle', parent: 2 },
  ]);
  const passes = (classes: number[], chosen: number[], known = KINDS) =>
    matchesFilter(incident({ kind: 'object', classes }), normalizeFilter({ classes: chosen }), known);

  it('finds riders under Vehicles and under People, as the server does', () => {
    for (const known of [KINDS, classParents([])]) {
      for (const rider of [101, 102]) {
        expect(passes([rider], [2], known)).toBe(true);
        expect(passes([rider], [1], known)).toBe(true);
        expect(passes([rider], [3], known)).toBe(false);
      }
      expect(passes([201], [2], known)).toBe(true);
      expect(passes([1], [2], known)).toBe(false);
      expect(passes([101], [202], known)).toBe(false);
    }
    expect([1, 2, 3, 101, 102, 201, 206, 301].filter((code) => countsAsVehicle(code, KINDS))).toEqual([2, 101, 102, 201, 206]);
  });
});
