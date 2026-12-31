/**
 * Invented cases for the timeline track lab page (`/#timeline-lab`). No real camera, footage or name is in here: every
 * run is made up. The browser tests import the same cases to work out where to look on the canvas.
 * Remove this folder and its line in App.svelte when the camera view can show the track.
 */
import type { IncidentItem, TrackClass } from '../../../lib/sw/api';
import { classParents } from '../../events/filter';
import type { IncidentHistory } from '../../events/history';
import type { LiveIncidents } from '../../events/live';
import type { CoverageSource, CoverageSummaryRun, StreamCoverageInput } from '../coverage';
import type { PlainMotionSetting, TimelineEvent } from '../events';
import type { PointerKind } from '../sizes';
import { localDateTimeToUtcUs, type LocalDayKey } from '../timezone';
import { TrackEvents } from '../track-events';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../units';
import { createTimelineView, type TimelineView, type TrackModel } from '../view';

export interface LabCase {
  readonly id: string;
  readonly title: string;
  readonly timeZone: string;
  /** The fixed time of now, so every picture is repeatable. */
  readonly nowUs: number;
  /** Where the playhead stands when the case is not live. */
  readonly playheadUs: number;
  readonly live: boolean;
  readonly spanUs: number;
  readonly coverage: CoverageSource;
  readonly loadedDays: ReadonlySet<LocalDayKey>;
  /** Invented events to draw as marks, cluster pills and motion ticks. */
  readonly events?: readonly TimelineEvent[];
  /** Selected event ID (drawn with an orange bracket in the head and highlighted mark). */
  readonly selectedEventId?: string | null;
  /** Plain motion display mode for the case (default `'faint'`). */
  readonly plainMotion?: PlainMotionSetting;
}

/**
 * How the lab's now moves: fixed at the case's now; running in real time, waking only as often as the picture would
 * move half a device pixel; or fast, running in real time but handing the track a new now every
 * `LAB_FAST_CLOCK_MS`, whatever the span, so the track's own redraw rule has to hold the draws back.
 */
export type LabClock = 'fixed' | 'running' | 'fast';

/** How often the fast clock changes now: about 20 times a second. */
export const LAB_FAST_CLOCK_MS = 50;

export interface LabSettings {
  readonly caseId: string;
  /** Overrides the case's span when set. */
  readonly spanUs: number | null;
  readonly model: TrackModel;
  readonly pointer: PointerKind;
  readonly clock: LabClock;
  /**
   * Moving model only: where the playhead stands on the track, from 0 (its left end) to 1 (its right end); null for
   * the model's own place. The two ends are the ends of the playhead's travel while it plays.
   */
  readonly playheadAt: number | null;
}

export const LAB_HASH = '#timeline-lab';
export const LAB_SPANS_US: readonly number[] = [5 * MIN_US, 15 * MIN_US, HOUR_US, 2 * HOUR_US, 6 * HOUR_US, DAY_US];

const LONDON = 'Europe/London';
const BOISE = 'America/Boise';

function at(timeZone: string, year: number, month: number, day: number, hour: number, minute = 0): number {
  return localDateTimeToUtcUs({ year, month, day }, hour, minute, 0, timeZone);
}

function runs(...pairs: Array<[number, number]>): CoverageSummaryRun[] {
  return pairs.map(([a, b]) => ({ start_us: a, end_us: b, recorded_us: b - a }));
}

function both(earliestUs: number, list: CoverageSummaryRun[], sub: CoverageSummaryRun[] = list): StreamCoverageInput[] {
  return [
    { stream: 'main', earliest_us: earliestUs, runs: list },
    { stream: 'sub', earliest_us: earliestUs, runs: sub },
  ];
}

const london = (day: number, hour: number, minute = 0) => at(LONDON, 2026, 12, day, hour, minute);
const EARLIEST = london(1, 0);
const days = (...keys: string[]) => new Set(keys);

/** 13 December, 15:00: footage since midnight with a 2h 14m gap, a 15 min gap and a 2 min gap. */
const normal: LabCase = {
  id: 'normal',
  title: 'A normal day with a few gaps',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: {
    items: both(
      EARLIEST,
      runs(
        [london(12, 0), london(13, 6)],
        [london(13, 8, 14), london(13, 11, 50)],
        [london(13, 12, 5), london(13, 12, 9)],
        [london(13, 12, 11), london(13, 14, 58)],
      ),
    ),
    footage: { main: { earliest_us: EARLIEST, recording_since_us: london(13, 12, 11), rewrites: 0 } },
  },
  loadedDays: days('2026-12-12', '2026-12-13'),
};

const live: LabCase = {
  id: 'live',
  title: 'Recording right now',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 15),
  live: true,
  spanUs: HOUR_US,
  coverage: {
    items: both(EARLIEST, runs([london(12, 0), london(13, 13, 40)], [london(13, 14, 2), london(13, 14, 55)])),
    footage: {
      main: { earliest_us: EARLIEST, recording_since_us: london(13, 14, 2), rewrites: 0 },
      sub: { earliest_us: EARLIEST, recording_since_us: london(13, 14, 2), rewrites: 0 },
    },
  },
  loadedDays: days('2026-12-12', '2026-12-13'),
};

const stopped: LabCase = {
  id: 'stopped',
  title: 'A recording that stopped',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 15),
  live: true,
  spanUs: HOUR_US,
  coverage: {
    items: both(EARLIEST, runs([london(12, 0), london(13, 14, 41)])),
    footage: { main: { earliest_us: EARLIEST, last_end_us: london(13, 14, 41), recording_since_us: null, rewrites: 0 } },
  },
  loadedDays: days('2026-12-12', '2026-12-13'),
};

const subOnly: LabCase = {
  id: 'sub-only',
  title: 'Sub stream only for a stretch',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 13, 30),
  live: false,
  spanUs: HOUR_US,
  coverage: {
    items: both(
      EARLIEST,
      runs([london(12, 0), london(13, 13, 10)], [london(13, 13, 52), london(13, 15)]),
      runs([london(12, 0), london(13, 15)]),
    ),
  },
  loadedDays: days('2026-12-12', '2026-12-13'),
};

const midnight: LabCase = {
  id: 'midnight',
  title: 'Across midnight, yesterday still loading',
  timeZone: LONDON,
  nowUs: london(14, 0, 40),
  playheadUs: london(14, 0, 40),
  live: true,
  spanUs: 2 * HOUR_US,
  coverage: {
    items: both(EARLIEST, runs([london(12, 0), london(14, 0, 40)])),
    footage: { main: { earliest_us: EARLIEST, recording_since_us: london(13, 20), rewrites: 0 } },
  },
  loadedDays: days('2026-12-14'),
};

const beforeOldest: LabCase = {
  id: 'before-oldest',
  title: 'Before the oldest footage',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 9, 20),
  live: false,
  spanUs: HOUR_US,
  coverage: { items: both(london(13, 9), runs([london(13, 9), london(13, 15)])) },
  loadedDays: days('2026-12-13'),
};

const nothing: LabCase = {
  id: 'nothing',
  title: 'Nothing recorded',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 15),
  live: true,
  spanUs: HOUR_US,
  coverage: { items: [{ stream: 'main', runs: [] }, { stream: 'sub', runs: [] }], footage: null },
  loadedDays: days('2026-12-13'),
};

function boiseCase(id: string, title: string, viewStartUs: number, keys: string[]): LabCase {
  const first = viewStartUs - 3 * DAY_US;
  const nowUs = viewStartUs + 2 * DAY_US;
  return {
    id,
    title,
    timeZone: BOISE,
    nowUs,
    playheadUs: viewStartUs + 0.75 * DAY_US,
    live: false,
    spanUs: DAY_US,
    coverage: {
      items: both(
        first,
        runs(
          [first, viewStartUs + 3 * HOUR_US],
          [viewStartUs + 4 * HOUR_US + 20 * MIN_US, viewStartUs + 13 * HOUR_US],
          [viewStartUs + 13 * HOUR_US + 45 * MIN_US, nowUs],
        ),
      ),
    },
    loadedDays: days(...keys),
  };
}

/** Sunday 8 March 2026 in Boise has 23 hours: the view runs from 23:30 the day before to 00:30 the day after. */
const dst23 = boiseCase(
  'dst-23h',
  'Daylight saving starts in America/Boise (a 23 h day)',
  at(BOISE, 2026, 3, 7, 23, 30),
  ['2026-03-07', '2026-03-08', '2026-03-09', '2026-03-10'],
);

/** Sunday 1 November 2026 in Boise has 25 hours: the view ends at 00:30 on the 2nd. */
const dst25 = boiseCase(
  'dst-25h',
  'Daylight saving ends in America/Boise (a 25 h day)',
  at(BOISE, 2026, 11, 1, 0, 30) + HOUR_US,
  ['2026-10-31', '2026-11-01', '2026-11-02', '2026-11-03'],
);

/** A seeded generator, so the busy day is the same every time. */
function seeded(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

function busyCoverage(fromUs: number, toUs: number): CoverageSource {
  const random = seeded(13);
  const main: Array<[number, number]> = [];
  const sub: Array<[number, number]> = [];
  let t = fromUs;
  while (t < toUs) {
    const length = Math.round((15 + random() * 120) * SEC_US);
    const end = Math.min(toUs, t + length);
    sub.push([t, end]);
    // About one run in twelve kept only its sub stream.
    if (random() > 1 / 12) main.push([t, end]);
    t = end + Math.round((10 + random() * random() * 480) * SEC_US);
  }
  return { items: both(EARLIEST, runs(...main), runs(...sub)) };
}

/**
 * Just after midnight with yesterday not loaded: a 20 min gap from midnight is open (its true start is unknown, so its
 * label has no length) beside a closed 20 min gap that has one.
 */
const openGap: LabCase = {
  id: 'open-gap',
  title: 'A gap open at an unloaded day beside a closed one',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 1, 20),
  live: false,
  spanUs: 2 * HOUR_US,
  coverage: {
    items: both(EARLIEST, runs([london(12, 20), london(12, 23, 40)], [london(13, 0, 20), london(13, 0, 50)], [london(13, 1, 10), london(13, 15)])),
  },
  loadedDays: days('2026-12-13'),
};

/** The normal day paused 10 h back at a 5 min span: now moves far off the picture and should draw nothing. */
const pausedBack: LabCase = {
  ...normal,
  id: 'paused-back',
  title: 'Paused 10 h back at 5 min',
  playheadUs: london(13, 5),
  spanUs: 5 * MIN_US,
};

const busy: LabCase = {
  id: 'busy',
  title: 'A busy day at 24 h',
  timeZone: LONDON,
  nowUs: london(13, 23, 30),
  playheadUs: london(13, 23, 30),
  live: true,
  spanUs: DAY_US,
  coverage: busyCoverage(london(12, 0), london(13, 23, 30)),
  loadedDays: days('2026-12-12', '2026-12-13'),
};

function labEv(
  id: string,
  day: number,
  hour: number,
  minute: number,
  durationSec: number,
  classes: TimelineEvent['classes'],
  opts?: { active?: boolean; headline?: string; second?: number },
): TimelineEvent {
  const startUs = london(day, hour, minute) + (opts?.second ?? 0) * SEC_US;
  return {
    id,
    startUs,
    endUs: startUs + durationSec * SEC_US,
    classes,
    ...(opts?.active ? { active: true } : {}),
    ...(opts?.headline ? { headline: opts.headline } : {}),
  };
}

const fullDayCoverage: CoverageSource = {
  items: both(EARLIEST, runs([london(12, 0), london(13, 23, 30)])),
  footage: { main: { earliest_us: EARLIEST, recording_since_us: london(12, 0), rewrites: 0 } },
};

/** Quiet day: three well-spaced single-class events and two faint motion ticks over 1 h. */
const eventsQuiet: LabCase = {
  id: 'events-quiet',
  title: 'Events: a quiet day',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: [
    labEv('quiet-person', 13, 11, 24, 55, ['person'], { headline: 'Person at the gate' }),
    labEv('quiet-motion-1', 13, 11, 33, 25, ['motion']),
    labEv('quiet-vehicle', 13, 11, 52, 80, ['vehicle'], { headline: 'Delivery van' }),
    labEv('quiet-animal', 13, 12, 4, 45, ['animal'], { headline: 'Deer' }),
    labEv('quiet-motion-2', 13, 12, 9, 20, ['motion']),
  ],
};

function clusterDayEvents(includeActive: boolean): TimelineEvent[] {
  const list: TimelineEvent[] = [];
  // Morning cluster (4 events: 3 people, 1 vehicle) around 08:10
  list.push(
    labEv('cl-m1', 13, 8, 5, 60, ['person']),
    labEv('cl-m2', 13, 8, 9, 60, ['person']),
    labEv('cl-m3', 13, 8, 13, 60, ['vehicle']),
    labEv('cl-m4', 13, 8, 17, 60, ['person']),
  );
  // Standalone animal event at 10:30
  list.push(labEv('cl-solo-1', 13, 10, 30, 90, ['animal'], { headline: 'Fox' }));
  // Midday busy cluster (8 events: 4 people, 3 vehicles, 1 animal) around 12:30..13:15
  const middayClasses: TimelineEvent['classes'][] = [
    ['person'], ['vehicle'], ['person'], ['vehicle'], ['animal'], ['person'], ['vehicle'], ['person'],
  ];
  middayClasses.forEach((cls, i) => {
    list.push(labEv(`cl-d${i + 1}`, 13, 12, 30 + i * 5, 80, cls));
  });
  // Afternoon cluster (5 events: 2 people, 3 animals) around 15:20
  list.push(
    labEv('cl-a1', 13, 15, 15, 70, ['animal']),
    labEv('cl-a2', 13, 15, 20, 70, ['person']),
    labEv('cl-a3', 13, 15, 25, 70, ['animal']),
    labEv('cl-a4', 13, 15, 30, 70, ['person']),
    labEv('cl-a5', 13, 15, 35, 70, ['animal']),
  );
  // Evening cluster (6 events: 2 people, 4 vehicles) around 20:10
  for (let i = 0; i < 6; i++) {
    list.push(labEv(`cl-e${i + 1}`, 13, 20, 5 + i * 5, 75, i % 3 === 0 ? ['person'] : ['vehicle']));
  }
  // Plain motion ticks distributed along the day (never cluster)
  for (const [h, m] of [[7, 20], [9, 15], [11, 20], [14, 10], [16, 40], [19, 10], [21, 50]] as const) {
    list.push(labEv(`cl-mot-${h}-${m}`, 13, h, m, 180, ['motion']));
  }
  if (includeActive) {
    list.push(labEv('cl-live', 13, 23, 22, 60, ['person'], { active: true, headline: 'Person in the yard' }));
  }
  return list;
}

/** Busy day zoomed out to 24 h with multi-class cluster pills, standalone marks and motion ticks. */
const eventsClusters: LabCase = {
  id: 'events-clusters',
  title: 'Events: a busy day zoomed out (clusters)',
  timeZone: LONDON,
  nowUs: london(13, 23, 30),
  playheadUs: london(13, 23, 30),
  live: true,
  spanUs: DAY_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: clusterDayEvents(false),
};

/** Busy 24 h day with dense coverage, clusters and an active pulsing event at now (for pulse & hover repaint timing). */
const eventsBusyActive: LabCase = {
  id: 'events-busy-active',
  title: 'Events: busy 24 h day with active event',
  timeZone: LONDON,
  nowUs: london(13, 23, 30),
  playheadUs: london(13, 23, 30),
  live: true,
  spanUs: DAY_US,
  coverage: busyCoverage(london(12, 0), london(13, 23, 30)),
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: clusterDayEvents(true),
};

/** Active event right at now with pulsing right edge, plus earlier closed events. */
const eventsActive: LabCase = {
  id: 'events-active',
  title: 'Events: an active event at now',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 15),
  live: true,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: [
    labEv('act-earlier', 13, 14, 22, 65, ['vehicle'], { headline: 'Car in driveway' }),
    labEv('act-open', 13, 14, 57, 30, ['person'], { active: true, headline: 'Person at the door' }),
  ],
};

/** Events with two classes (demonstrating second-class stripes in PRIMARY_CLASS_ORDER). */
const eventsTwoClasses: LabCase = {
  id: 'events-two-classes',
  title: 'Events: two classes with stripes',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: [
    labEv('two-pv', 13, 11, 22, 95, ['person', 'vehicle'], { headline: 'Person and car' }),
    labEv('two-pa', 13, 11, 34, 85, ['animal', 'person'], { headline: 'Person walking dog' }),
    labEv('two-va', 13, 11, 55, 90, ['animal', 'vehicle'], { headline: 'Vehicle and deer' }),
    labEv('two-pva', 13, 12, 6, 70, ['vehicle', 'animal', 'person'], { headline: 'All three classes' }),
  ],
};

const motionBaseEvents: readonly TimelineEvent[] = [
  labEv('mot-obj-1', 13, 11, 24, 60, ['person'], { headline: 'Person on porch' }),
  labEv('mot-tick-1', 13, 11, 32, 35, ['motion']),
  labEv('mot-tick-2', 13, 11, 38, 45, ['motion']),
  labEv('mot-obj-2', 13, 11, 53, 55, ['animal'], { headline: 'Cat' }),
  labEv('mot-tick-3', 13, 12, 3, 50, ['motion']),
  labEv('mot-tick-4', 13, 12, 9, 30, ['motion']),
];

/** Plain motion on (faint ticks along the bottom of the well under the marks). */
const eventsMotionOn: LabCase = {
  id: 'events-motion-on',
  title: 'Events: plain motion on',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  plainMotion: 'faint',
  events: motionBaseEvents,
};

/** Plain motion off (hidden: only object marks are drawn, no motion ticks). */
const eventsMotionOff: LabCase = {
  id: 'events-motion-off',
  title: 'Events: plain motion off',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  plainMotion: 'hidden',
  events: motionBaseEvents,
};

/** An event starting at 23:45 on 12 Dec and running past midnight to 00:08 on 13 Dec. */
const eventsMidnight: LabCase = {
  id: 'events-midnight',
  title: 'Events: across midnight',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 0, 45),
  live: false,
  spanUs: 2 * HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: [
    labEv('mid-before', 12, 23, 28, 120, ['vehicle'], { headline: 'Late arrival' }),
    labEv('mid-cross', 12, 23, 45, 23 * 60, ['animal'], { headline: 'Deer crossing midnight' }),
    labEv('mid-after', 13, 0, 32, 110, ['person'], { headline: 'Porch check' }),
  ],
};

/** A selected event with its orange bracket in the 16 px head, staying marked while the playhead plays inside it. */
const eventsSelected: LabCase = {
  id: 'events-selected',
  title: 'Events: a selected event with bracket',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 11, 56),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  selectedEventId: 'sel-main',
  events: [
    labEv('sel-before', 13, 11, 25, 65, ['animal'], { headline: 'Bird' }),
    labEv('sel-main', 13, 11, 54, 4 * 60, ['person', 'vehicle'], { headline: 'Person unloading van' }),
    labEv('sel-after', 13, 12, 5, 50, ['person'], { headline: 'Person leaving' }),
  ],
};

/** Overlapping nested events and close neighbouring marks for touch hit-zone layout and midpoint splits. */
const eventsOverlap: LabCase = {
  id: 'events-overlap',
  title: 'Events: overlapping events at a touch layout',
  timeZone: LONDON,
  nowUs: london(13, 15),
  playheadUs: london(13, 12),
  live: false,
  spanUs: HOUR_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: [
    // Wide vehicle event containing a narrower person event (narrowest drawn on top and wins direct hit)
    labEv('ov-wide', 13, 11, 18, 10 * 60, ['vehicle'], { headline: 'Parked car' }),
    labEv('ov-narrow', 13, 11, 22, 75, ['person'], { headline: 'Driver stepping out' }),
    // Two neighbouring marks whose 44 px touch hit zones meet and split at the midpoint
    labEv('ov-left', 13, 11, 54, 40, ['animal'], { headline: 'Left deer' }),
    labEv('ov-right', 13, 11, 58, 40, ['person'], { headline: 'Right person' }),
    labEv('ov-motion', 13, 12, 7, 35, ['motion']),
  ],
};

/** Very busy 24 h day: 1,600 invented server IncidentItems built through TrackEvents itself. */
const LAB_CLASSES: readonly TrackClass[] = [
  { code: 0, name: 'unknown', parent: null },
  { code: 1, name: 'person', parent: null },
  { code: 2, name: 'vehicle', parent: null },
  { code: 3, name: 'animal', parent: null },
  { code: 305, name: 'deer', parent: 3 },
];

function busy1500Events(): readonly TimelineEvent[] {
  const parents = classParents(LAB_CLASSES);
  const random = seeded(1500);
  const dayStart = london(13, 0, 0);
  const clearStart = london(13, 14, 15);
  const clearEnd = london(13, 14, 45);
  const dayEnd = london(13, 23, 25);
  const items: IncidentItem[] = [];
  const total = 1_600;
  const step = (dayEnd - dayStart) / total;
  const classChoices: readonly number[][] = [[1], [2], [3], [305], [1, 2], [1, 305]];
  for (let i = 0; i < total; i++) {
    let startUs = Math.round(dayStart + i * step + random() * step * 0.6);
    if (startUs >= clearStart && startUs <= clearEnd) startUs = clearStart - 5 * MIN_US - (i % 120) * SEC_US;
    const durUs = Math.round((10 + random() * 50) * SEC_US);
    const isMotion = i % 5 === 0;
    items.push({
      id: `busy1500-${i}`,
      camera_id: 'lab-cam',
      kind: isMotion ? 'motion' : 'object',
      start_us: startUs,
      end_us: startUs + durUs,
      activity_start_us: startUs + 2 * SEC_US,
      activity_end_us: startUs + Math.max(3 * SEC_US, durUs - 3 * SEC_US),
      track_ids: [],
      classes: isMotion ? [] : classChoices[i % classChoices.length],
      zone_ids: [],
      snapshot: null,
      motion_peak: isMotion ? 0.35 : null,
    });
  }
  const liveStub = {
    isAvailable: true,
    timeZone: LONDON,
    parents,
    closing: [] as readonly IncidentItem[],
    openFor: () => [] as readonly IncidentItem[],
    subscribe: () => () => {},
  } as unknown as LiveIncidents;
  const historyStub = {
    days: [
      {
        key: '2026-12-13' as LocalDayKey,
        startUs: london(13, 0, 0),
        endUs: london(14, 0, 0),
        state: 'complete' as const,
        items,
      },
    ],
    setQuery: () => {},
    subscribe: () => () => {},
  } as unknown as IncidentHistory;
  const adapter = new TrackEvents({ live: liveStub, history: historyStub, classes: LAB_CLASSES });
  adapter.setRange({ cameraId: 'lab-cam', startUs: london(12, 23, 30), endUs: london(13, 23, 30) });
  const events = adapter.events;
  adapter.dispose();
  return events;
}

const eventsBusy1500: LabCase = {
  id: 'events-busy-1500',
  title: 'Events: 1,600 incidents on one 24 h day',
  timeZone: LONDON,
  nowUs: london(13, 23, 30),
  playheadUs: london(13, 23, 30),
  live: true,
  spanUs: DAY_US,
  coverage: fullDayCoverage,
  loadedDays: days('2026-12-12', '2026-12-13'),
  events: busy1500Events(),
};

export const LAB_CASES: readonly LabCase[] = [
  normal,
  live,
  stopped,
  subOnly,
  midnight,
  beforeOldest,
  nothing,
  dst23,
  dst25,
  busy,
  pausedBack,
  openGap,
  eventsQuiet,
  eventsClusters,
  eventsBusyActive,
  eventsBusy1500,
  eventsActive,
  eventsTwoClasses,
  eventsMotionOn,
  eventsMotionOff,
  eventsMidnight,
  eventsSelected,
  eventsOverlap,
];

export function labCase(id: string): LabCase {
  return LAB_CASES.find((c) => c.id === id) ?? LAB_CASES[0];
}

export const DEFAULT_LAB_SETTINGS: LabSettings = {
  caseId: LAB_CASES[0].id,
  spanUs: null,
  model: 'fixed',
  pointer: 'mouse',
  clock: 'fixed',
  playheadAt: null,
};

/** Reads the lab's settings from an address fragment such as `#timeline-lab?case=busy&span=300&pointer=touch`. */
export function parseLabHash(hash: string): LabSettings {
  const q = hash.indexOf('?');
  const params = new URLSearchParams(q < 0 ? '' : hash.slice(q + 1));
  const id = params.get('case');
  const span = Number(params.get('span'));
  const model = params.get('model');
  const pointer = params.get('pointer');
  const clock = params.get('clock');
  const at = params.get('at') === null ? NaN : Number(params.get('at'));
  return {
    caseId: id && LAB_CASES.some((c) => c.id === id) ? id : DEFAULT_LAB_SETTINGS.caseId,
    spanUs: Number.isFinite(span) && span > 0 ? span * SEC_US : null,
    model: model === 'moving' ? 'moving' : 'fixed',
    pointer: pointer === 'touch' ? 'touch' : 'mouse',
    clock: clock === 'running' || clock === 'fast' ? clock : 'fixed',
    playheadAt: Number.isFinite(at) && at >= 0 && at <= 1 ? at : null,
  };
}

export function formatLabHash(s: LabSettings): string {
  const params = new URLSearchParams({ case: s.caseId });
  if (s.spanUs !== null) params.set('span', String(Math.round(s.spanUs / SEC_US)));
  if (s.model !== 'fixed') params.set('model', s.model);
  if (s.pointer !== 'mouse') params.set('pointer', s.pointer);
  if (s.clock !== 'fixed') params.set('clock', s.clock);
  if (s.playheadAt !== null) params.set('at', String(s.playheadAt));
  return `${LAB_HASH}?${params.toString()}`;
}

/**
 * The view the lab shows for a case at `nowUs`: live cases keep the playhead on now. `live` overrides the case's own
 * (the lab goes live and leaves it with gestures).
 */
export function labView(c: LabCase, s: LabSettings, widthPx: number, nowUs: number, live = c.live): TimelineView {
  const playheadUs = live ? nowUs : c.playheadUs;
  const spanUs = s.spanUs ?? c.spanUs;
  return createTimelineView({
    playheadUs,
    spanUs,
    widthPx,
    model: s.model,
    live,
    viewEndUs: s.model === 'moving' && s.playheadAt !== null ? playheadUs + (1 - s.playheadAt) * spanUs : undefined,
  });
}

/**
 * Lab switches kept apart from the track settings: gestures (on unless `gestures=0`), a page tall enough
 * to scroll (`tall=1`) and one wide enough to scroll sideways (`wide=1`), for the touch and wheel tests.
 */
export interface LabExtras {
  readonly gestures: boolean;
  readonly tall: boolean;
  readonly wide: boolean;
}

export function parseLabExtras(hash: string): LabExtras {
  const q = hash.indexOf('?');
  const params = new URLSearchParams(q < 0 ? '' : hash.slice(q + 1));
  return { gestures: params.get('gestures') !== '0', tall: params.get('tall') === '1', wide: params.get('wide') === '1' };
}

/** The address fragment for settings and extras together: formatLabHash's, with the extras that differ from the default. */
export function formatLabHashWith(s: LabSettings, e: LabExtras): string {
  let hash = formatLabHash(s);
  if (!e.gestures) hash += '&gestures=0';
  if (e.tall) hash += '&tall=1';
  if (e.wide) hash += '&wide=1';
  return hash;
}

/**
 * Lab switches for the preview card, kept apart from the others: the compact card of the phone landscape
 * overlay (`card=compact`), the gallery of every state the card can show (`gallery=1`), a key picture some seconds
 * before the card's time (`key=`) and cards with no picture snippet (`picture=0`).
 */
export interface CardLabExtras {
  readonly compact: boolean;
  readonly gallery: boolean;
  /**
   * Seconds before the time under the card at which the lab says its key picture is (the card's keyPictureTimeUs),
   * or 0 for none.
   */
  readonly keyBeforeS?: number;
  /** No picture snippet for the cards (`picture=0`): the frame slot shows the card's own placeholder. */
  readonly noPicture?: boolean;
}

export function parseCardLabExtras(hash: string): CardLabExtras {
  const q = hash.indexOf('?');
  const params = new URLSearchParams(q < 0 ? '' : hash.slice(q + 1));
  const key = Number(params.get('key') ?? '0');
  return {
    compact: params.get('card') === 'compact',
    gallery: params.get('gallery') === '1',
    ...(Number.isFinite(key) && key > 0 ? { keyBeforeS: key } : {}),
    ...(params.get('picture') === '0' ? { noPicture: true } : {}),
  };
}

/** What to add to an address fragment for the card switches that differ from the default. */
export function formatCardLabExtras(e: CardLabExtras): string {
  return `${e.compact ? '&card=compact' : ''}${e.gallery ? '&gallery=1' : ''}${e.keyBeforeS ? `&key=${e.keyBeforeS}` : ''}${e.noPicture ? '&picture=0' : ''}`;
}
