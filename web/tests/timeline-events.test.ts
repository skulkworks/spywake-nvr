import { describe, expect, it } from 'vitest';
import {
  CLUSTER_MIN_COUNT,
  PRIMARY_CLASS_ORDER,
  buildTrackItems,
  computeHitZones,
  eventAtScrubTime,
  hitTestTrackItems,
  hitTestTrackLayout,
  viewForClusterTap,
  type ClusterPill,
  type EventMark,
  type TimelineEvent,
} from '../src/ui/timeline/events';
import type { PointerKind } from '../src/ui/timeline/sizes';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView, timeToX } from '../src/ui/timeline/view';
import { SPAN_MIN_US } from '../src/ui/timeline/zoom';

const T0 = Date.parse('2026-12-13T18:00:00Z') * 1_000;

function ev(
  id: string,
  offsetSec: number,
  durationSec: number,
  classes: TimelineEvent['classes'] = ['person'],
  active = false,
): TimelineEvent {
  return {
    id,
    startUs: T0 + offsetSec * SEC_US,
    endUs: T0 + (offsetSec + durationSec) * SEC_US,
    classes,
    active,
  };
}

describe('timeline event marks and hit zones', () => {
  const pointerCases: Array<{
    pointer: PointerKind;
    markH: number;
    markMinW: number;
    clusterMinW: number;
    hitMinW: number;
  }> = [
    { pointer: 'mouse', markH: 24, markMinW: 8, clusterMinW: 24, hitMinW: 28 },
    { pointer: 'touch', markH: 36, markMinW: 10, clusterMinW: 28, hitMinW: 44 },
  ];

  it.each(pointerCases)(
    'applies minimum drawn widths, heights, and hit widths for $pointer',
    ({ pointer, markH, markMinW, hitMinW }) => {
      // 1 h view on 720 px -> 1 px = 5 s
      const view = createTimelineView({
        model: 'moving',
        playheadUs: T0 + 30 * MIN_US,
        spanUs: HOUR_US,
        widthPx: 720,
        viewEndUs: T0 + HOUR_US,
      });

      // Short 10 s event (2 px raw) -> widened to markMinW drawn and hitMinW hit zone
      // Long 200 s event (40 px raw) -> stays 40 px drawn; mouse hit stays 40 px, touch hit widens to 44 px
      const events = [
        ev('short', 600, 10, ['person', 'vehicle']), // x1 = 120
        ev('long', 2400, 200, ['animal']), // x1 = 480, x2 = 520 (40 px)
      ];

      const { items } = buildTrackItems(events, view, pointer, T0 + HOUR_US);
      expect(items).toHaveLength(2);

      const shortMark = items[0] as EventMark & { hitX1: number; hitX2: number };
      expect(shortMark.type).toBe('event');
      expect(shortMark.x1).toBe(120);
      expect(shortMark.x2).toBe(120 + markMinW);
      expect(shortMark.heightPx).toBe(markH);
      expect(shortMark.primaryClass).toBe('person');
      expect(shortMark.secondaryClass).toBe('vehicle');
      expect(shortMark.hitX2 - shortMark.hitX1).toBeCloseTo(hitMinW, 6);

      const longMark = items[1] as EventMark & { hitX1: number; hitX2: number };
      expect(longMark.x1).toBe(480);
      expect(longMark.x2).toBe(520);
      expect(longMark.hitX2 - longMark.hitX1).toBeCloseTo(Math.max(40, hitMinW), 6);
    },
  );

  it('matches the worked example: a 40 s event at 1 h on 1024 px is 11.38 x 24 px (mouse)', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 1024,
      viewEndUs: T0 + HOUR_US,
    });
    const { items } = buildTrackItems([ev('doc-ex', 1200, 40, ['person'])], view, 'mouse', T0 + HOUR_US);
    expect(items).toHaveLength(1);
    expect(items[0].x2 - items[0].x1).toBeCloseTo(11.38, 2);
    expect(items[0].heightPx).toBe(24);
  });

  it('grows an active event mark to nowUs and keeps plain motion separate without clustering', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720, // 5 s/px
      viewEndUs: T0 + HOUR_US,
    });
    const nowUs = T0 + 40 * MIN_US; // x = 480
    const events = [
      ev('active', 35 * 60, 10, ['person'], true), // starts at x = 420, grows to x = 480 (60 px)
      ev('m1', 100, 5, ['motion']),
      ev('m2', 105, 5, ['motion']),
      ev('m3', 110, 5, ['motion']),
    ];

    const { items, motionTicks } = buildTrackItems(events, view, 'mouse', nowUs);
    expect(items).toHaveLength(1);
    expect(items[0].type).toBe('event');
    expect(items[0].x1).toBe(420);
    expect(items[0].x2).toBe(480);
    expect((items[0] as EventMark).active).toBe(true);
    expect(motionTicks).toHaveLength(3);
    expect(motionTicks[0].heightPx).toBe(3);

    // Inactive event ending after nowUs is clipped to nowUs rather than drawn into the future
    const futureTail = [ev('tail', 35 * 60, 15 * 60, ['vehicle'], false)]; // starts 35m, ends 50m > now (40m)
    const { items: clipped } = buildTrackItems(futureTail, view, 'mouse', nowUs);
    expect(clipped).toHaveLength(1);
    expect(clipped[0].endUs).toBe(nowUs);
    expect(clipped[0].x1).toBe(420);
    expect(clipped[0].x2).toBe(480); // stops at nowUs, not 600
  });

  it.each(pointerCases)(
    'splits overlapping widened hit zones at the exact midpoint so the nearest mark wins ($pointer)',
    ({ pointer, markMinW, hitMinW }) => {
      // Place two marks whose drawn boxes are 16 px apart (between x2 of left and x1 of right):
      // Mouse pad = (28 - 8)/2 = 10 px each -> total 20 px > 16 px -> overlap!
      // Touch pad = (44 - 10)/2 = 17 px each -> total 34 px > 16 px -> overlap!
      const leftX1 = 100;
      const leftX2 = leftX1 + markMinW;
      const rightX1 = leftX2 + 16;
      const rightX2 = rightX1 + markMinW;
      const expectedMidpoint = (leftX2 + rightX1) / 2;

      const rawMarks: EventMark[] = [
        {
          type: 'event',
          event: ev('left', 100, 5),
          startUs: T0 + 100 * SEC_US,
          endUs: T0 + 105 * SEC_US,
          active: false,
          primaryClass: 'person',
          secondaryClass: null,
          x1: leftX1,
          x2: leftX2,
          heightPx: 30,
        },
        {
          type: 'event',
          event: ev('right', 200, 5),
          startUs: T0 + 200 * SEC_US,
          endUs: T0 + 205 * SEC_US,
          active: false,
          primaryClass: 'vehicle',
          secondaryClass: null,
          x1: rightX1,
          x2: rightX2,
          heightPx: 30,
        },
      ];

      const withZones = computeHitZones(rawMarks, pointer);
      expect(withZones[0].hitX2).toBeCloseTo(expectedMidpoint, 6);
      expect(withZones[1].hitX1).toBeCloseTo(expectedMidpoint, 6);
      // Outer edges remain widened symmetrically to hitMinW
      const expectedPad = (hitMinW - markMinW) / 2;
      expect(withZones[0].hitX1).toBeCloseTo(leftX1 - expectedPad, 6);
      expect(withZones[1].hitX2).toBeCloseTo(rightX2 + expectedPad, 6);

      // Hit testing picks the left mark just before midpoint, right mark just after midpoint
      expect((hitTestTrackItems(withZones, expectedMidpoint - 0.5) as EventMark | null)?.event.id).toBe('left');
      expect((hitTestTrackItems(withZones, expectedMidpoint + 0.5) as EventMark | null)?.event.id).toBe('right');
      expect(hitTestTrackItems(withZones, leftX1 - expectedPad - 1)).toBeNull();
      expect(hitTestTrackItems(withZones, rightX2 + expectedPad + 1)).toBeNull();
    },
  );

  it.each(pointerCases)(
    'handles overlapping and nested marks without corrupting zones ($pointer)',
    ({ pointer, markMinW }) => {
      // 1 h view, 1024 px, 10 min vehicle at +600 s, 40 s person at +700 s
      const view1h = createTimelineView({
        model: 'moving',
        playheadUs: T0 + 30 * MIN_US,
        spanUs: HOUR_US,
        widthPx: 1024,
        viewEndUs: T0 + HOUR_US,
      });
      const nested = [
        ev('veh', 600, 600, ['vehicle']),
        ev('per', 700, 40, ['person']),
      ];
      const { items } = buildTrackItems(nested, view1h, pointer, T0 + HOUR_US);
      expect(items).toHaveLength(2);
      for (const it of items) {
        expect(it.hitX1).toBeLessThanOrEqual(it.x1);
        expect(it.hitX2).toBeGreaterThanOrEqual(it.x2);
        expect(it.hitX1).toBeLessThan(it.hitX2);
      }
      expect((hitTestTrackItems(items, 180) as EventMark | null)?.event.id).toBe('veh');
      expect((hitTestTrackItems(items, 205) as EventMark | null)?.event.id).toBe('per');
      expect((hitTestTrackItems(items, 300) as EventMark | null)?.event.id).toBe('veh');

      // Long event with two short ones inside it at 5 min (no clustering): 300 s on 600 px -> 2 px/s
      const view5m = createTimelineView({
        model: 'moving',
        playheadUs: T0 + 2 * MIN_US,
        spanUs: 5 * MIN_US,
        widthPx: 600,
        viewEndUs: T0 + 5 * MIN_US,
      });
      const multiNested = [
        ev('long', 30, 200, ['vehicle']), // x: [60, 460]
        ev('s1', 60, 2, ['person']), // x: [120, 120 + markMinW]
        ev('s2', 140, 2, ['animal']), // x: [280, 280 + markMinW]
      ];
      const { items: nestedItems } = buildTrackItems(multiNested, view5m, pointer, T0 + 5 * MIN_US);
      expect(nestedItems).toHaveLength(3);
      for (const it of nestedItems) {
        expect(it.hitX1).toBeLessThanOrEqual(it.x1);
        expect(it.hitX2).toBeGreaterThanOrEqual(it.x2);
      }
      expect((hitTestTrackItems(nestedItems, 90) as EventMark | null)?.event.id).toBe('long');
      expect((hitTestTrackItems(nestedItems, 122) as EventMark | null)?.event.id).toBe('s1');
      expect((hitTestTrackItems(nestedItems, 200) as EventMark | null)?.event.id).toBe('long');
      expect((hitTestTrackItems(nestedItems, 282) as EventMark | null)?.event.id).toBe('s2');
      expect((hitTestTrackItems(nestedItems, 380) as EventMark | null)?.event.id).toBe('long');

      // Two events with the same start and different lengths: narrower wins on overlap, longer on tail
      const sameStart = [
        ev('wider', 60, 40, ['vehicle']), // x: [120, 200]
        ev('narrower', 60, 10, ['person']), // x: [120, 140]
      ];
      const { items: sameStartItems } = buildTrackItems(sameStart, view5m, pointer, T0 + 5 * MIN_US);
      expect((hitTestTrackItems(sameStartItems, 130) as EventMark | null)?.event.id).toBe('narrower');
      expect((hitTestTrackItems(sameStartItems, 170) as EventMark | null)?.event.id).toBe('wider');

      // Equal-width overlapping marks break ties in favour of the later start
      const tieOverlap = [
        ev('earlier', 60, 1, ['vehicle']), // x: [120, 120 + markMinW]
        ev('later', 61, 1, ['person']), // x: [122, 122 + markMinW]
      ];
      const { items: tieItems } = buildTrackItems(tieOverlap, view5m, pointer, T0 + 5 * MIN_US);
      expect((hitTestTrackItems(tieItems, 124) as EventMark | null)?.event.id).toBe('later');

      // Two disjoint boxes 20 px apart still split at the midpoint
      const leftX1 = 100;
      const leftX2 = leftX1 + markMinW;
      const rightX1 = leftX2 + 20;
      const rightX2 = rightX1 + markMinW;
      const mid = (leftX2 + rightX1) / 2;
      const disjoint = computeHitZones(
        [
          {
            type: 'event',
            event: ev('a', 100, 1),
            startUs: T0 + 100 * SEC_US,
            endUs: T0 + 101 * SEC_US,
            active: false,
            primaryClass: 'person',
            secondaryClass: null,
            x1: leftX1,
            x2: leftX2,
            heightPx: 30,
          },
          {
            type: 'event',
            event: ev('b', 200, 1),
            startUs: T0 + 200 * SEC_US,
            endUs: T0 + 201 * SEC_US,
            active: false,
            primaryClass: 'vehicle',
            secondaryClass: null,
            x1: rightX1,
            x2: rightX2,
            heightPx: 30,
          },
        ],
        pointer,
      );
      expect(disjoint[0].hitX2).toBeCloseTo(mid, 6);
      expect(disjoint[1].hitX1).toBeCloseTo(mid, 6);
      expect((hitTestTrackItems(disjoint, mid - 1) as EventMark | null)?.event.id).toBe('a');
      expect((hitTestTrackItems(disjoint, mid + 1) as EventMark | null)?.event.id).toBe('b');

      // Whole-track sweep on a busy overlapping fixture: every x inside any drawn box returns an item containing x
      const busyEvents = [
        ev('b0', 10, 120, ['vehicle']),
        ev('b1', 20, 5, ['person']),
        ev('b2', 22, 5, ['animal']),
        ev('b3', 60, 30, ['person']),
        ev('b4', 65, 3, ['vehicle']),
        ev('b5', 160, 2, ['person']),
        ev('b6', 170, 2, ['animal']),
        ev('b7', 210, 50, ['vehicle']),
        ev('b8', 220, 10, ['person']),
      ];
      const { items: busyItems } = buildTrackItems(busyEvents, view5m, pointer, T0 + 5 * MIN_US);
      for (const it of busyItems) {
        expect(it.hitX1).toBeLessThanOrEqual(it.x1);
        expect(it.hitX2).toBeGreaterThanOrEqual(it.x2);
      }
      for (let x = 0; x <= 600; x += 1) {
        const containing = busyItems.filter((it) => x >= it.x1 && x <= it.x2);
        if (containing.length > 0) {
          const hit = hitTestTrackItems(busyItems, x);
          expect(hit).not.toBeNull();
          expect(x).toBeGreaterThanOrEqual(hit!.x1);
          expect(x).toBeLessThanOrEqual(hit!.x2);
        }
      }
    },
  );
});

describe('timeline clustering', () => {
  it('does not cluster exactly two touching marks, and clusters three touching marks', () => {
    expect(CLUSTER_MIN_COUNT).toBe(3);
    // 1 h view on 720 px -> 5 s/px. At mouse markMinW = 8 px (= 40 s), marks 30 s apart touch.
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });

    const twoTouching = [ev('a', 600, 10, ['person']), ev('b', 630, 10, ['vehicle'])];
    const twoResult = buildTrackItems(twoTouching, view, 'mouse', T0 + HOUR_US);
    expect(twoResult.items).toHaveLength(2);
    expect(twoResult.items.every((it) => it.type === 'event')).toBe(true);

    // The card counts an event under each class it has, and a rider under vehicles too; the segments count it once.
    const riders = [{ ...ev('a', 600, 10, ['person']), rider: true }, ev('b', 630, 10, ['person', 'vehicle']), ev('c', 660, 10, ['vehicle'])];
    const counted = buildTrackItems(riders, view, 'mouse', T0 + HOUR_US).items[0] as ClusterPill;
    expect(counted.counts).toEqual({ person: 2, vehicle: 3, animal: 0 });
    expect(counted.segments.map((segment) => [segment.cls, segment.count])).toEqual([['person', 2], ['vehicle', 1]]);

    const threeTouching = [
      ev('a', 600, 10, ['person']),
      ev('b', 630, 10, ['person']),
      ev('c', 660, 10, ['vehicle']),
    ];
    for (const [pointer, minW, heightPx] of [
      ['mouse', 24, 24],
      ['touch', 28, 36],
    ] as const) {
      const threeResult = buildTrackItems(threeTouching, view, pointer, T0 + HOUR_US);
      expect(threeResult.items).toHaveLength(1);
      const pill = threeResult.items[0] as ClusterPill;
      expect(pill.type).toBe('cluster');
      expect(pill.count).toBe(3);
      expect(pill.counts).toEqual({ person: 2, vehicle: 1, animal: 0 });
      expect(pill.heightPx).toBe(heightPx);
      expect(pill.x2 - pill.x1).toBeGreaterThanOrEqual(minW);
      expect(pill.segments).toHaveLength(2);
      expect(pill.segments[0]).toMatchObject({ cls: 'person', count: 2 });
      expect(pill.segments[0].fraction).toBeCloseTo(2 / 3, 6);
      expect(pill.segments[1]).toMatchObject({ cls: 'vehicle', count: 1 });
      expect(pill.segments[1].fraction).toBeCloseTo(1 / 3, 6);
      expect(pill.segments[1].x2).toBeCloseTo(pill.x2, 6);
    }
  });

  it('pins the 3 px cluster touch gap against a 4 px gap with non-overlapping boxes', () => {
    // 1 h view on 720 px -> 5 s/px. Mouse markMinW = 8 px (= 40 s).
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });

    const gapCases: Array<{
      name: string;
      gapPx: number;
      expectedCount: number;
      expectedType: 'cluster' | 'event';
    }> = [
      // Boxes at [100, 108], [111, 119], [122, 130]: non-overlapping, gap = 3 px -> clusters!
      { name: '3 px gap clusters 3 non-overlapping marks', gapPx: 3, expectedCount: 1, expectedType: 'cluster' },
      // Boxes at [100, 108], [112, 120], [124, 132]: non-overlapping, gap = 4 px -> stays 3 marks!
      { name: '4 px gap keeps 3 non-overlapping marks separate', gapPx: 4, expectedCount: 3, expectedType: 'event' },
    ];

    for (const c of gapCases) {
      const stepSec = (8 + c.gapPx) * 5; // 8 px drawn box + gapPx, at 5 s/px
      const events = [
        ev('g1', 500, 5, ['person']),
        ev('g2', 500 + stepSec, 5, ['vehicle']),
        ev('g3', 500 + 2 * stepSec, 5, ['animal']),
      ];
      const { items } = buildTrackItems(events, view, 'mouse', T0 + HOUR_US);
      expect(items).toHaveLength(c.expectedCount);
      expect(items[0].type).toBe(c.expectedType);
    }
  });

  it('never clusters at the shortest span (5 min)', () => {
    const view5m = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 2 * MIN_US,
      spanUs: 5 * MIN_US,
      widthPx: 600, // 0.5 s/px
      viewEndUs: T0 + 5 * MIN_US,
    });
    const overlapping = [
      ev('a', 60, 10, ['person']),
      ev('b', 61, 10, ['vehicle']),
      ev('c', 62, 10, ['animal']),
      ev('d', 63, 10, ['person']),
    ];

    const result = buildTrackItems(overlapping, view5m, 'mouse', T0 + 5 * MIN_US);
    expect(result.items).toHaveLength(4);
    expect(result.items.every((it) => it.type === 'event')).toBe(true);
  });

  it('zooms on cluster tap so the marks separate in both fixed and moving models', () => {
    const nowUs = T0 + 24 * HOUR_US;
    // 24 h view on 720 px -> 120 s/px (8 px = 16 min). Three events 5 min apart cluster into one pill.
    const events = [
      ev('a', 10 * 3600, 20, ['person']),
      ev('b', 10 * 3600 + 300, 20, ['vehicle']),
      ev('c', 10 * 3600 + 600, 20, ['animal']),
    ];

    for (const model of ['fixed', 'moving'] as const) {
      const zoomedOut = createTimelineView({
        model,
        playheadUs: T0 + 12 * HOUR_US,
        spanUs: 24 * HOUR_US,
        widthPx: 720,
        viewEndUs: model === 'moving' ? nowUs : undefined,
      });

      const before = buildTrackItems(events, zoomedOut, 'mouse', nowUs);
      expect(before.items).toHaveLength(1);
      expect(before.items[0].type).toBe('cluster');

      const pill = before.items[0] as ClusterPill;
      const nextView = viewForClusterTap(pill, zoomedOut, 'mouse', nowUs);
      expect(nextView.spanUs).toBeLessThan(zoomedOut.spanUs);
      // All events of the cluster are inside the zoomed view and no longer clustered
      expect(timeToX(nextView, pill.startUs)).toBeGreaterThanOrEqual(0);
      expect(timeToX(nextView, pill.endUs)).toBeLessThanOrEqual(nextView.widthPx);

      const after = buildTrackItems(events, nextView, 'mouse', nowUs);
      expect(after.items).toHaveLength(3);
      expect(after.items.every((it) => it.type === 'event')).toBe(true);
    }

    // Pin the 1.4x cluster-tap padding factor and the 5 min minimum floor
    const tapSpanCases: Array<{
      name: string;
      offsetsSec: [number, number, number];
      durationSec: number;
      expectedSpanUs: number;
    }> = [
      {
        name: '10 min cluster zooms to 14 min (1.4x padding)',
        offsetsSec: [10 * 3600, 10 * 3600 + 300, 10 * 3600 + 580],
        durationSec: 20, // total span = 600 s (10 min) -> 10 * 1.4 = 14 min
        expectedSpanUs: 14 * MIN_US,
      },
      {
        name: '2 min cluster floors at 5 min (2 * 1.4 = 2.8 min < 5 min)',
        offsetsSec: [10 * 3600, 10 * 3600 + 50, 10 * 3600 + 100],
        durationSec: 20, // total span = 120 s (2 min) -> floors at 5 min
        expectedSpanUs: 5 * MIN_US,
      },
    ];
    // The padding shows in the moving model, where the cluster is centred; the fixed model widens it to fit (below).
    const baseView = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 12 * HOUR_US,
      spanUs: 24 * HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + 24 * HOUR_US,
    });
    for (const c of tapSpanCases) {
      const evs = c.offsetsSec.map((off, i) => ev(`p${i}`, off, c.durationSec, ['person']));
      const pill = buildTrackItems(evs, baseView, 'mouse', nowUs).items[0] as ClusterPill;
      expect(pill.type).toBe('cluster');
      const zoomed = viewForClusterTap(pill, baseView, 'mouse', nowUs);
      expect(zoomed.spanUs).toBe(c.expectedSpanUs);
    }
  });

  it('orders primary and secondary mark classes by PRIMARY_CLASS_ORDER regardless of input order', () => {
    expect(PRIMARY_CLASS_ORDER).toEqual(['person', 'vehicle', 'animal']);
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });
    const events = [
      ev('a', 300, 30, ['animal', 'person']),
      ev('b', 900, 30, ['animal', 'vehicle']),
      ev('c', 1500, 30, ['vehicle', 'animal', 'person']),
      ev('d', 2100, 30, ['motion', 'animal', 'vehicle']),
    ];
    const { items } = buildTrackItems(events, view, 'mouse', T0 + HOUR_US);
    expect(items.map((it) => (it.type === 'event' ? [it.primaryClass, it.secondaryClass] : null))).toEqual([
      ['person', 'animal'],
      ['vehicle', 'animal'],
      ['person', 'vehicle'],
      ['vehicle', 'animal'],
    ]);
  });

  it.each(['mouse', 'touch'] as const)(
    'keeps motion tick hit zones tight when faint and widens them to event hit zones when listed (%s)',
    (pointer) => {
      const hitMinW = pointer === 'touch' ? 44 : 28;
      const markMinW = pointer === 'touch' ? 10 : 8;
      // 1 h on 720 px -> 5 s/px
      const view = createTimelineView({
        model: 'moving',
        playheadUs: T0 + 30 * MIN_US,
        spanUs: HOUR_US,
        widthPx: 720,
        viewEndUs: T0 + HOUR_US,
      });
      const events = [
        ev('m-under', 600, 10, ['motion']), // x = 120..122, under the person mark
        ev('p-over', 600, 30, ['person']), // x = 120..128/130
        ev('m-left', 1800, 10, ['motion']), // x = 360..362
        ev('m-right', 1860, 10, ['motion']), // x = 372..374 (10 px gap -> midpoint at 367)
        ev('m-wide', 2400, 100, ['motion']), // x = 480..500 (20 px wide, wider than markMinW)
      ];

      // 1. Default ('faint'): no widened event hit zone — only drawn extent (at least markMinW)
      const faint = buildTrackItems(events, view, pointer, T0 + HOUR_US, 'faint');
      const overFaint = hitTestTrackLayout(faint, 121);
      expect(overFaint?.type).toBe('event');
      if (overFaint?.type === 'event') expect(overFaint.event.id).toBe('p-over');

      const faintLeft = faint.motionTicks.find((t) => t.event.id === 'm-left')!;
      const faintRight = faint.motionTicks.find((t) => t.event.id === 'm-right')!;
      const faintWide = faint.motionTicks.find((t) => t.event.id === 'm-wide')!;
      expect(faintLeft.hitX2 - faintLeft.hitX1).toBeCloseTo(markMinW, 6);
      expect(faintRight.hitX2 - faintRight.hitX1).toBeCloseTo(markMinW, 6);
      // Wide tick has zero outward padding under 'faint'
      expect(faintWide.hitX1).toBeCloseTo(faintWide.x1, 6);
      expect(faintWide.hitX2).toBeCloseTo(faintWide.x2, 6);
      // Tapping 6 px outside m-left (x = 367, between ticks) misses under 'faint' so a windy-day tap seeks
      expect(hitTestTrackLayout(faint, 367)).toBeNull();
      // Tapping right on the tick still hits it
      const directHit = hitTestTrackLayout(faint, 361);
      expect(directHit?.type).toBe('motion');
      if (directHit?.type === 'motion') expect(directHit.event.id).toBe('m-left');

      // 2. 'listed': ticks get the full --sw-event-hit zones with midpoint splits
      const listed = buildTrackItems(events, view, pointer, T0 + HOUR_US, 'listed');
      const leftTick = listed.motionTicks.find((t) => t.event.id === 'm-left')!;
      const rightTick = listed.motionTicks.find((t) => t.event.id === 'm-right')!;
      expect(leftTick.hitX2).toBeCloseTo(367, 6);
      expect(rightTick.hitX1).toBeCloseTo(367, 6);
      expect(leftTick.x1 - leftTick.hitX1).toBeCloseTo((hitMinW - 2) / 2, 6);

      const hitLeft = hitTestTrackLayout(listed, 366);
      expect(hitLeft?.type).toBe('motion');
      if (hitLeft?.type === 'motion') expect(hitLeft.event.id).toBe('m-left');
      const hitRight = hitTestTrackLayout(listed, 368);
      expect(hitRight?.type).toBe('motion');
      if (hitRight?.type === 'motion') expect(hitRight.event.id).toBe('m-right');

      // Far away misses everything
      expect(hitTestTrackLayout(listed, 600)).toBeNull();
    },
  );
});

describe('a tap on a cluster pill (viewForClusterTap)', () => {
  // The owner's case: five events 08:01–08:06 seen at a 5 h 38 min zoom, the playhead paused at 08:21:05 or live at 10:00.
  const at = (h: number, m: number, s = 0) => T0 + ((h - 18) * 3600 + m * 60 + s) * SEC_US + 24 * HOUR_US;
  const group: TimelineEvent[] = [0, 1, 2, 3, 4].map((i) => ({
    id: `g${i}`,
    startUs: at(8, 1 + i),
    endUs: at(8, 1 + i, 40),
    classes: [i % 2 === 0 ? 'person' : 'vehicle'],
  }));
  const nowUs = at(10, 0);
  const SPAN = (5 * 60 + 38) * MIN_US;
  const WIDTH = 1_000;
  const viewAt = (model: 'fixed' | 'moving', playheadUs: number) => createTimelineView({
    model,
    playheadUs,
    spanUs: SPAN,
    widthPx: WIDTH,
    viewEndUs: model === 'moving' ? Math.min(nowUs + SPAN * 0.04, playheadUs + SPAN / 4) : undefined,
  });
  const pillIn = (view: ReturnType<typeof createTimelineView>) => {
    const items = buildTrackItems(group, view, 'mouse', nowUs).items;
    expect(items).toHaveLength(1);
    expect(items[0].type).toBe('cluster');
    return items[0] as ClusterPill;
  };
  const cases = [
    { name: 'paused hours after the cluster', playheadUs: at(8, 21, 5) },
    { name: 'live, two hours after it', playheadUs: nowUs },
  ];

  for (const model of ['fixed', 'moving'] as const) {
    it.each(cases)(`puts the playhead on its first event and the whole group in view, separated (${model}, $name)`, ({ playheadUs }) => {
      const before = viewAt(model, playheadUs);
      const pill = pillIn(before);
      const next = viewForClusterTap(pill, before, 'mouse', nowUs);

      expect(next.model).toBe(model);
      expect(next.playheadUs).toBe(group[0].startUs);
      expect(next.spanUs).toBeLessThan(before.spanUs);
      expect(next.startUs).toBeLessThan(pill.startUs);
      expect(next.endUs).toBeGreaterThan(pill.endUs);
      const after = buildTrackItems(group, next, 'mouse', nowUs).items;
      expect(after.map((item) => item.type)).toEqual(['event', 'event', 'event', 'event', 'event']);
      if (model === 'fixed') {
        // The playhead stands at its fixed place, three quarters along, with the group to its right.
        expect(timeToX(next, next.playheadUs)).toBeCloseTo(WIDTH * 0.75, 6);
      } else {
        // The group centred.
        expect((next.startUs + next.endUs) / 2).toBeCloseTo((pill.startUs + pill.endUs) / 2, -1);
      }
    });
  }

  it('fits the group to the right of the fixed playhead: its span over the quarter less the margin', () => {
    for (const [minutes, spanMin] of [[10, 50], [2, 10], [0.5, 5]] as const) {
      const evs = [0, 1, 2].map((i) => ev(`f${i}`, 10 * 3600 + (i * minutes * 60) / 2 - (i === 2 ? 20 : 0), 20, ['person']));
      const wide = createTimelineView({ model: 'fixed', playheadUs: T0 + 20 * HOUR_US, spanUs: 24 * HOUR_US, widthPx: 720 });
      const pill = buildTrackItems(evs, wide, 'mouse', T0 + 24 * HOUR_US).items[0] as ClusterPill;
      expect(pill.type).toBe('cluster');
      const next = viewForClusterTap(pill, wide, 'mouse', T0 + 24 * HOUR_US);
      expect(next.playheadUs).toBe(evs[0].startUs);
      expect(next.spanUs).toBeCloseTo(spanMin * MIN_US, -1);
      expect(next.endUs).toBeGreaterThanOrEqual(pill.endUs);
    }
  });

  it('zooms in further while the group is still one pill at the fit, never below the shortest span', () => {
    // Twelve events of 25 s, 1 s apart (a 5 min 12 s group) on a 360 px phone track: at the fixed fit (26 min) they
    // still touch, so the zoom goes on in until the marks at the playhead separate.
    const dense = Array.from({ length: 12 }, (_, i) => ev(`d${i}`, 10 * 3600 + i * 26, 25, ['person']));
    for (const model of ['fixed', 'moving'] as const) {
      const wide = createTimelineView({
        model,
        playheadUs: T0 + 20 * HOUR_US,
        spanUs: 24 * HOUR_US,
        widthPx: 360,
        viewEndUs: model === 'moving' ? T0 + 21 * HOUR_US : undefined,
      });
      const pill = buildTrackItems(dense, wide, 'touch', T0 + 24 * HOUR_US).items[0] as ClusterPill;
      expect(pill.type).toBe('cluster');
      expect(pill.count).toBe(12);
      const next = viewForClusterTap(pill, wide, 'touch', T0 + 24 * HOUR_US);
      expect(next.playheadUs).toBe(dense[0].startUs);
      expect(next.spanUs).toBeGreaterThanOrEqual(SPAN_MIN_US);
      // Past the fit (26 min fixed, 5 min 47 s moving): still one pill there.
      expect(next.spanUs).toBeLessThan(model === 'fixed' ? 26 * MIN_US : 347 * SEC_US);
      const items = buildTrackItems(dense, next, 'touch', T0 + 24 * HOUR_US).items;
      expect(items.length).toBeGreaterThan(1);
      // The first event is a mark of its own wherever the zoom stopped.
      const first = items.find((item) => item.type === 'event' && item.event.id === 'd0');
      expect(first).toBeDefined();
    }
  });
});

describe('eventAtScrubTime', () => {
  it('prefers snapped event, then spanning object event, then drawn mark box, then plain motion', () => {
    // 1 h on 720 px -> 5 s/px
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });
    const nowUs = T0 + HOUR_US;
    const wide = ev('wide', 600, 300, ['vehicle']); // 10:00..15:00
    const narrow = ev('narrow', 700, 60, ['person']); // 11:40..12:40 (inside wide)
    const tiny = ev('tiny', 1800, 5, ['animal']); // x = 360..368 (drawn 8 px = 40 s)
    const mot = ev('mot', 2400, 20, ['motion']); // 40:00..40:20
    const events = [wide, narrow, tiny, mot];
    const layout = buildTrackItems(events, view, 'mouse', nowUs);

    // Snapped wins outright
    expect(eventAtScrubTime(events, layout, T0 + 720 * SEC_US, timeToX(view, T0 + 720 * SEC_US), nowUs, wide)?.id).toBe('wide');
    // Narrowest spanning non-motion event wins
    expect(eventAtScrubTime(events, layout, T0 + 720 * SEC_US, timeToX(view, T0 + 720 * SEC_US), nowUs)?.id).toBe('narrow');
    // Playhead over widened drawn box of tiny (1820 s is after endUs=1805, at x=364 inside 360..368)
    expect(eventAtScrubTime(events, layout, T0 + 1820 * SEC_US, 364, nowUs)?.id).toBe('tiny');
    // Plain motion when no object event covers it
    expect(eventAtScrubTime(events, layout, T0 + 2410 * SEC_US, timeToX(view, T0 + 2410 * SEC_US), nowUs)?.id).toBe('mot');
    // Empty footage returns null
    expect(eventAtScrubTime(events, layout, T0 + 3000 * SEC_US, timeToX(view, T0 + 3000 * SEC_US), nowUs)).toBeNull();
  });

  it('treats unknown object class as a full mark (never plain motion) and segments it last in clusters', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });
    const unk = ev('u1', 300, 30, ['unknown']);
    const c1 = ev('c1', 900, 10, ['person']);
    const c2 = ev('c2', 920, 10, ['unknown']);
    const c3 = ev('c3', 940, 10, ['animal']);
    const layout = buildTrackItems([unk, c1, c2, c3], view, 'mouse', T0 + HOUR_US);

    expect(layout.motionTicks).toHaveLength(0);
    expect(layout.items).toHaveLength(2);
    expect(layout.items[0].type).toBe('event');
    if (layout.items[0].type === 'event') {
      expect(layout.items[0].primaryClass).toBe('unknown');
      expect(layout.items[0].secondaryClass).toBeNull();
    }
    expect(layout.items[1].type).toBe('cluster');
    if (layout.items[1].type === 'cluster') {
      expect(layout.items[1].counts).toEqual({ person: 1, vehicle: 0, animal: 1, unknown: 1 });
      expect(layout.items[1].segments.map((s) => s.cls)).toEqual(['person', 'animal', 'unknown']);
    }
  });

  it('draws left_object as a full mark with its own cluster count and segment', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: T0 + HOUR_US,
    });
    const left = ev('l1', 300, 30, ['left_object']);
    const c1 = ev('c1', 900, 10, ['person']);
    const c2 = ev('c2', 920, 10, ['left_object']);
    const c3 = ev('c3', 940, 10, ['unknown']);
    const layout = buildTrackItems([left, c1, c2, c3], view, 'mouse', T0 + HOUR_US);
    expect(layout.motionTicks).toEqual([]);
    expect(layout.items[0].type).toBe('event');
    if (layout.items[0].type === 'event') expect(layout.items[0].primaryClass).toBe('left_object');
    expect(layout.items[1].type).toBe('cluster');
    if (layout.items[1].type === 'cluster') {
      expect(layout.items[1].counts).toEqual({ person: 1, vehicle: 0, animal: 0, left_object: 1, unknown: 1 });
      expect(layout.items[1].segments.map((s) => s.cls)).toEqual(['person', 'left_object', 'unknown']);
    }
  });
});
