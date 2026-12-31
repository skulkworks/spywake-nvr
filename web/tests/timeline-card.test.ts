import { describe, expect, it } from 'vitest';
import {
  MAX_CARD_CLASS_ICONS,
  buildPreviewCard,
  type PreviewCardData,
  type PreviewCardInput,
} from '../src/ui/timeline/card';
import type { ClusterPill, TimelineEvent } from '../src/ui/timeline/events';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

describe('timeline preview card content', () => {
  const tz = 'America/Boise';
  const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
  const view = { spanUs: 1 * HOUR_US, widthPx: 1000 }; // live snap = 72 s
  const tToday = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 11, 43, 15, tz);
  const tYesterday = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 14, 10, 5, tz);
  const tFri11 = localDateTimeToUtcUs({ year: 2026, month: 12, day: 11 }, 9, 0, 0, tz);
  const oldestUs = localDateTimeToUtcUs({ year: 2026, month: 11, day: 14 }, 6, 12, 0, tz);

  const sampleEvent: TimelineEvent = {
    id: 'ev-1',
    startUs: tToday,
    endUs: tToday + 98 * SEC_US, // 1m 38s
    classes: ['person', 'vehicle', 'animal', 'motion'], // 4 classes -> capped at 3 icons
    headline: 'Person on the porch steps',
  };

  const clusterStart = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 11, 2, 0, tz);
  const clusterEnd = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 11, 9, 0, tz);
  const sampleCluster: ClusterPill = {
    type: 'cluster',
    events: [sampleEvent, sampleEvent, sampleEvent, sampleEvent],
    count: 4,
    counts: { person: 3, vehicle: 1, animal: 0 },
    segments: [],
    startUs: clusterStart,
    endUs: clusterEnd,
    x1: 100,
    x2: 140,
    heightPx: 30,
  };

  const cases: Array<{
    name: string;
    input: PreviewCardInput;
    expected: PreviewCardData;
  }> = [
    {
      name: 'recorded (same second key picture)',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: tToday + 400_000, // same second 11:43:15
      },
      expected: {
        state: 'recorded',
        stateDot: 'recorded',
        label: 'Recorded',
        timeText: '11:43:15',
        classIcons: [],
        detail: '',
        picture: { kind: 'frame', frameTimeUs: tToday + 400_000 },
      },
    },
    {
      name: 'recorded with key picture from another second ("picture from …")',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: tToday - 3 * SEC_US, // 11:43:12
      },
      expected: {
        state: 'recorded',
        stateDot: 'recorded',
        label: 'Recorded',
        timeText: '11:43:15',
        classIcons: [],
        detail: 'picture from 11:43:12',
        picture: { kind: 'frame', frameTimeUs: tToday - 3 * SEC_US },
      },
    },
    {
      name: 'sub stream only',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'sub-only' },
        keyPictureTimeUs: tToday - 2 * SEC_US,
      },
      expected: {
        state: 'sub-only',
        stateDot: 'sub',
        label: 'Recorded',
        timeText: '11:43:15',
        classIcons: [],
        detail: 'Low quality · picture from 11:43:13',
        picture: { kind: 'frame', frameTimeUs: tToday - 2 * SEC_US },
      },
    },
    {
      name: 'event (hover, capped at 3 class icons)',
      input: {
        timeUs: tToday + 20 * SEC_US,
        nowUs,
        timeZone: tz,
        view,
        interaction: 'hover',
        event: sampleEvent,
        coverage: { kind: 'recorded' },
      },
      expected: {
        state: 'event',
        stateDot: 'person',
        label: 'Person on the porch steps',
        timeText: '11:43:15',
        classIcons: ['person', 'vehicle', 'animal'],
        detail: '1m 38s · click to open',
        picture: { kind: 'frame', frameTimeUs: tToday },
      },
    },
    {
      name: 'event without headline falls back to class name',
      input: {
        timeUs: tToday + 10 * SEC_US,
        nowUs,
        timeZone: tz,
        view,
        interaction: 'drag',
        event: {
          id: 'ev-no-head',
          startUs: tToday,
          endUs: tToday + 30 * SEC_US,
          classes: ['animal'],
        },
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: tToday + 8 * SEC_US,
      },
      expected: {
        state: 'event',
        stateDot: 'animal',
        label: 'Animal',
        timeText: '11:43:25',
        classIcons: ['animal'],
        detail: 'picture from 11:43:23',
        picture: { kind: 'frame', frameTimeUs: tToday + 8 * SEC_US },
      },
    },
    {
      name: 'event with motion listed before person renders as person',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        interaction: 'hover',
        event: {
          id: 'ev-motion-person',
          startUs: tToday,
          endUs: tToday + 45 * SEC_US,
          classes: ['motion', 'person'],
        },
        coverage: { kind: 'recorded' },
      },
      expected: {
        state: 'event',
        stateDot: 'person',
        label: 'Person',
        timeText: '11:43:15',
        classIcons: ['person'],
        detail: '45s · click to open',
        picture: { kind: 'frame', frameTimeUs: tToday },
      },
    },
    {
      name: 'cluster pill',
      input: {
        timeUs: clusterStart,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        interaction: 'hover',
        cluster: sampleCluster,
      },
      expected: {
        state: 'cluster',
        stateDot: 'person',
        label: 'Events',
        timeText: '11:02:00',
        classIcons: ['person', 'vehicle'],
        detail: '4 events · click to zoom',
        picture: { kind: 'frame', frameTimeUs: clusterStart },
      },
    },
    {
      name: 'gap',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        coverage: {
          kind: 'gap',
          startUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 9, 30, 0, tz),
          endUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 11, 44, 0, tz),
          openStart: false,
          openEnd: false,
        },
      },
      expected: {
        state: 'gap',
        stateDot: 'none',
        label: 'No recording',
        timeText: '11:43:15',
        classIcons: [],
        detail: '09:30–11:44 · 2h 14m',
        picture: { kind: 'message', text: 'No recording' },
      },
    },
    {
      name: 'gap open at unloaded day boundary omits duration',
      input: {
        timeUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 0, 5, 0, tz),
        nowUs,
        timeZone: tz,
        view,
        coverage: {
          kind: 'gap',
          startUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 0, 0, 0, tz),
          endUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 0, 10, 0, tz),
          openStart: true,
          openEnd: false,
        },
      },
      expected: {
        state: 'gap',
        stateDot: 'none',
        label: 'No recording',
        timeText: '00:05:00',
        classIcons: [],
        detail: '',
        picture: { kind: 'message', text: 'No recording' },
      },
    },
    {
      name: 'day loading via coverageAtTime loading kind (Fri 11)',
      input: {
        timeUs: tFri11,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'loading' },
        earliestUs: oldestUs,
      },
      expected: {
        state: 'loading',
        stateDot: 'none',
        label: 'Loading Fri 11 Dec…',
        timeText: '09:00:00',
        classIcons: [],
        detail: '',
        picture: { kind: 'loading' },
      },
    },
    {
      name: 'no footage (camera has nothing recorded)',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'no-footage' },
      },
      expected: {
        state: 'no-footage',
        stateDot: 'none',
        label: 'Nothing recorded',
        timeText: '11:43:15',
        classIcons: [],
        detail: '',
        picture: { kind: 'message', text: 'Nothing recorded' },
      },
    },
    {
      name: 'before the oldest footage',
      input: {
        timeUs: oldestUs - 1 * HOUR_US,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'before-oldest', earliestUs: oldestUs },
        earliestUs: oldestUs,
        dayLoaded: false, // before-oldest takes priority over loading
      },
      expected: {
        state: 'before-oldest',
        stateDot: 'none',
        label: 'No recording',
        timeText: '05:12:00',
        classIcons: [],
        detail: 'Sat 14 Nov',
        picture: { kind: 'message', text: 'Before the oldest recording' },
      },
    },
    {
      name: 'day loading (Fri 11)',
      input: {
        timeUs: tFri11,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'loading' },
        dayLoaded: false,
        earliestUs: oldestUs,
      },
      expected: {
        state: 'loading',
        stateDot: 'none',
        label: 'Loading Fri 11 Dec…',
        timeText: '09:00:00',
        classIcons: [],
        detail: '',
        picture: { kind: 'loading' },
      },
    },
    {
      name: 'live edge (within live snap distance)',
      input: {
        timeUs: nowUs - 30 * SEC_US, // within 72 s live snap
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
      },
      expected: {
        state: 'live',
        stateDot: 'live',
        label: 'Live',
        timeText: 'now',
        classIcons: [],
        detail: 'Let go to go live',
        picture: { kind: 'frame', frameTimeUs: nowUs },
      },
    },
    {
      name: 'future (hovering past now)',
      input: {
        timeUs: nowUs + 10 * MIN_US,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'future' },
        interaction: 'hover',
      },
      expected: {
        state: 'future',
        stateDot: 'none',
        label: 'Later than now',
        timeText: '12:10:00',
        classIcons: [],
        detail: '',
        picture: { kind: 'message', text: 'Not yet' },
      },
    },
    {
      name: 'future (dragging past now)',
      input: {
        timeUs: nowUs + 5 * MIN_US,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'future' },
        interaction: 'drag',
      },
      expected: {
        state: 'future',
        stateDot: 'none',
        label: 'Later than now',
        timeText: '12:05:00',
        classIcons: [],
        detail: 'Let go to go live',
        picture: { kind: 'message', text: 'Not yet' },
      },
    },
    {
      name: 'another day (Yesterday prefix on recorded with picture from another second)',
      input: {
        timeUs: tYesterday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: tYesterday - 4 * SEC_US,
      },
      expected: {
        state: 'recorded',
        stateDot: 'recorded',
        label: 'Recorded',
        timeText: '14:10:05',
        classIcons: [],
        detail: 'Yesterday · picture from 14:10:01',
        picture: { kind: 'frame', frameTimeUs: tYesterday - 4 * SEC_US },
      },
    },
    {
      name: 'another day (Yesterday alone when detail would otherwise be empty)',
      input: {
        timeUs: tYesterday,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: tYesterday,
      },
      expected: {
        state: 'recorded',
        stateDot: 'recorded',
        label: 'Recorded',
        timeText: '14:10:05',
        classIcons: [],
        detail: 'Yesterday',
        picture: { kind: 'frame', frameTimeUs: tYesterday },
      },
    },
    {
      name: 'unknown object class event (uses unknown dot and icon, keeps headline when named)',
      input: {
        timeUs: tToday,
        nowUs,
        timeZone: tz,
        view,
        interaction: 'hover',
        coverage: { kind: 'recorded' },
        event: {
          id: 'ev-unk',
          startUs: tToday,
          endUs: tToday + 15 * SEC_US,
          classes: ['unknown'],
          headline: 'Package',
        },
      },
      expected: {
        state: 'event',
        stateDot: 'unknown',
        label: 'Package',
        timeText: '11:43:15',
        classIcons: ['unknown'],
        detail: '15s · click to open',
        picture: { kind: 'frame', frameTimeUs: tToday },
      },
    },
  ];

  it('leaves an event’s day out of its card, as the Mac does: beside the icons there is no room for it', () => {
    const yesterday = tToday - DAY_US;
    const base = { timeUs: yesterday, nowUs, timeZone: tz, view, coverage: { kind: 'recorded' } } as const;
    const event = { id: 'ev-y', startUs: yesterday, endUs: yesterday + 5 * MIN_US, classes: ['person'] } as const;
    expect(buildPreviewCard({ ...base, interaction: 'hover', event }).detail).toBe('5m · click to open');
    expect(buildPreviewCard({ ...base, interaction: 'drag', event }).detail).toBe('5m');
    expect(buildPreviewCard({ ...base, interaction: 'hover', cluster: { ...sampleCluster, startUs: yesterday, endUs: yesterday + 7 * MIN_US } }).detail).toBe('4 events · click to zoom');
  });

  it('names a pill of one class by the class, as the Mac does', () => {
    const base = { timeUs: clusterStart, nowUs, timeZone: tz, view, coverage: { kind: 'recorded' }, interaction: 'hover' } as const;
    const named = (counts: Partial<ClusterPill['counts']>) => buildPreviewCard({ ...base, cluster: { ...sampleCluster, counts: { person: 0, vehicle: 0, animal: 0, ...counts } } }).label;
    const pills: Partial<ClusterPill['counts']>[] = [{ person: 4 }, { vehicle: 4 }, { animal: 4 }, { left_object: 4 }, { camera: 4 }, { unknown: 4 }, { vehicle: 3, animal: 1 }];
    expect(pills.map(named)).toEqual(['People', 'Vehicles', 'Animals', 'Objects', 'Camera events', 'Unknown', 'Events']);
  });

  it.each(cases)('renders fixed card slots for $name', ({ input, expected }) => {
    expect(MAX_CARD_CLASS_ICONS).toBe(3);
    expect(buildPreviewCard(input)).toEqual(expected);
  });
});
