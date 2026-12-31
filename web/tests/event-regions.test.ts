import { describe, expect, it } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import { DEFAULT_BOX_SETTINGS, shownBoxes } from '../src/lib/sw/box-settings';
import {
  COVERING_FRAME_SLACK_US,
  collectEventRegions,
  eventRegionActiveAt,
  eventRegionIdentity,
  mergeRegionBoxes,
  regionBoxesAt,
  regionEventId,
  sameEventRegions,
  type EventRegion,
} from '../src/lib/sw/event-regions';
import type { DrawnBox } from '../src/lib/sw/overlays';

const SEC = 1_000_000;
const region = { x: 0.2, y: 0.3, width: 0.15, height: 0.2 };

const item = (over: Partial<IncidentItem> = {}): IncidentItem => ({
  id: 'inc-1',
  camera_id: 'cam-1',
  kind: 'left_object',
  start_us: 10 * SEC,
  end_us: 40 * SEC,
  activity_start_us: 12 * SEC,
  activity_end_us: 37 * SEC,
  track_ids: [],
  classes: [],
  zone_ids: ['z1'],
  snapshot: null,
  motion_peak: null,
  detector_ran: null,
  region,
  with_person: true,
  ...over,
});

const entry = (over: Partial<EventRegion> = {}): EventRegion => ({
  id: 'inc-1',
  kind: 'left_object',
  region,
  startUs: 10 * SEC,
  endUs: 40 * SEC,
  activityStartUs: 12 * SEC,
  ...over,
});

const personBox: DrawnBox = {
  identity: 't1',
  trackId: 't1',
  x: 0.5,
  y: 0.2,
  width: 0.1,
  height: 0.3,
  classCode: 1,
  parent: 1,
  className: 'person',
  confidence: 0.9,
  status: 'measured',
  dashed: false,
  still: false,
  opacity: 1,
  number: 1,
  firstUs: 0,
  measuredUs: 15 * SEC,
};

describe('event region helpers', () => {
  it('round-trips event region identities without colliding with track IDs', () => {
    expect(eventRegionIdentity('abc')).toBe('region:abc');
    expect(regionEventId('region:abc')).toBe('abc');
    expect(regionEventId('abc')).toBeNull();
  });

  it('activates inside [startUs, endUs], and includes the covering frame only when selected', () => {
    const unselected = entry();
    expect(eventRegionActiveAt(unselected, 10 * SEC - 1)).toBe(false);
    expect(eventRegionActiveAt(unselected, 10 * SEC)).toBe(true);
    expect(eventRegionActiveAt(unselected, 25 * SEC)).toBe(true);
    expect(eventRegionActiveAt(unselected, 40 * SEC)).toBe(true);
    expect(eventRegionActiveAt(unselected, 40 * SEC + 1)).toBe(false);

    const selected = entry({ selected: true });
    expect(eventRegionActiveAt(selected, 10 * SEC - COVERING_FRAME_SLACK_US - 1)).toBe(false);
    expect(eventRegionActiveAt(selected, 10 * SEC - COVERING_FRAME_SLACK_US)).toBe(true);
    expect(eventRegionActiveAt(selected, 10 * SEC - 50_000)).toBe(true);
    expect(eventRegionActiveAt(selected, 40 * SEC + 1)).toBe(false);

    const open = entry({ endUs: null });
    expect(eventRegionActiveAt(open, 9 * SEC)).toBe(false);
    expect(eventRegionActiveAt(open, 999 * SEC)).toBe(true);
  });

  it('maps left_object solid and object_removed dashed, skips bad geometry, and numbers each kind deterministically', () => {
    const boxes = regionBoxesAt([
      entry({ id: 'l1', kind: 'left_object' }),
      entry({ id: 'r1', kind: 'object_removed', region: { x: 0.6, y: 0.3, width: 0.1, height: 0.1 } }),
      entry({ id: 'l2', kind: 'left_object', region: { x: 0.1, y: 0.1, width: 0.05, height: 0.05 } }),
      entry({ id: 'bad-w', region: { x: 0.1, y: 0.1, width: 0, height: 0.1 } }),
      entry({ id: 'bad-nan', region: { x: Number.NaN, y: 0.1, width: 0.1, height: 0.1 } }),
    ], 15 * SEC);
    expect(boxes.map((b) => ({
      id: b.identity,
      className: b.className,
      classCode: b.classCode,
      eventRegion: b.eventRegion,
      dashed: b.dashed,
      still: b.still,
      number: b.number,
      firstUs: b.firstUs,
      measuredUs: b.measuredUs,
    }))).toEqual([
      { id: 'region:l1', className: 'left_object', classCode: -1, eventRegion: 'left_object', dashed: false, still: false, number: 1, firstUs: 12 * SEC, measuredUs: 15 * SEC },
      { id: 'region:r1', className: 'object_removed', classCode: -2, eventRegion: 'object_removed', dashed: true, still: false, number: 1, firstUs: 12 * SEC, measuredUs: 15 * SEC },
      { id: 'region:l2', className: 'left_object', classCode: -1, eventRegion: 'left_object', dashed: false, still: false, number: 2, firstUs: 12 * SEC, measuredUs: 15 * SEC },
    ]);
  });

  it('merges region boxes when Boxes is on and hides them when Boxes is off', () => {
    const regions = [entry()];
    expect(mergeRegionBoxes([personBox], regions, 15 * SEC, true).map((b) => b.identity)).toEqual(['t1', 'region:inc-1']);
    expect(mergeRegionBoxes([personBox], regions, 15 * SEC, false)).toEqual([personBox]);
    expect(mergeRegionBoxes([personBox], regions, 5 * SEC, true)).toEqual([personBox]);

    const [regionBox] = regionBoxesAt(regions, 15 * SEC);
    expect(shownBoxes([personBox, regionBox], { ...DEFAULT_BOX_SETTINGS, on: false })).toEqual([]);
    expect(shownBoxes([personBox, regionBox], {
      ...DEFAULT_BOX_SETTINGS,
      on: true,
      classes: { person: false, vehicle: false, animal: false, other: false },
    }).map((b) => b.identity)).toEqual(['region:inc-1']);
  });

  it('collects, deduplicates, sorts and compares event regions from all sources', () => {
    const leftA = item({ id: 'a', start_us: 20 * SEC, end_us: 50 * SEC, activity_start_us: 22 * SEC });
    const removedB = item({ id: 'b', kind: 'object_removed', start_us: 10 * SEC, end_us: 40 * SEC, activity_start_us: 11 * SEC });
    const objectC = item({ id: 'c', kind: 'object', classes: [1], region: null });
    const noRegion = item({ id: 'd', kind: 'left_object', region: null });

    const collected = collectEventRegions({
      track: [leftA, noRegion],
      rows: [{ members: [leftA, objectC] }],
      embed: removedB,
      linked: item({ id: 'stale-linked', start_us: 5 * SEC, end_us: 9 * SEC }),
      selectedId: 'b',
    });
    expect(collected).toEqual([
      { id: 'b', kind: 'object_removed', region, startUs: 10 * SEC, endUs: 40 * SEC, activityStartUs: 11 * SEC, selected: true },
      { id: 'a', kind: 'left_object', region, startUs: 20 * SEC, endUs: 50 * SEC, activityStartUs: 22 * SEC, selected: false },
    ]);

    const linkedNow = item({ id: 'e', start_us: 30 * SEC, end_us: 60 * SEC, activity_start_us: 31 * SEC });
    expect(collectEventRegions({ track: [], rows: [], linked: linkedNow, selectedId: 'e' })).toEqual([
      { id: 'e', kind: 'left_object', region, startUs: 30 * SEC, endUs: 60 * SEC, activityStartUs: 31 * SEC, selected: true },
    ]);

    expect(sameEventRegions(collected, [...collected])).toBe(true);
    expect(sameEventRegions(collected, [collected[0]])).toBe(false);
    expect(sameEventRegions(collected, [{ ...collected[0], selected: false }, collected[1]])).toBe(false);
    expect(sameEventRegions(collected, [{ ...collected[0], region: { ...region, x: 0.25 } }, collected[1]])).toBe(false);
  });
});
