import { describe, expect, it } from 'vitest';
import type { TimelineEvent } from '../src/ui/timeline/events';
import {
  HOLD_JUMP_STEPS,
  JUMP_10S_US,
  JUMP_1H_US,
  JUMP_1M_US,
  JUMP_30S_US,
  clampTimeToBounds,
  jumpByDay,
  jumpByOffset,
  jumpToNextEvent,
  jumpToNextRecordingBreak,
  jumpToPrevEvent,
  jumpToPrevRecordingBreak,
  prepareJumpEvents,
  type TimeBounds,
} from '../src/ui/timeline/jumps';
import { formatTime, localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

const us = (iso: string): number => Date.parse(iso) * 1_000;

describe('timeline jumps', () => {
  const tz = 'America/Boise';
  const earliest = us('2026-12-10T12:00:00Z');
  const now = us('2026-12-13T18:00:00Z');
  const bounds: TimeBounds = { earliestUs: earliest, nowUs: now };

  const offsetCases: Array<{ name: string; deltaUs: number; expectedOffsetUs: number }> = [
    { name: 'back 10 s', deltaUs: -JUMP_10S_US, expectedOffsetUs: -10_000_000 },
    { name: 'forward 10 s', deltaUs: JUMP_10S_US, expectedOffsetUs: 10_000_000 },
    { name: 'back 30 s', deltaUs: -JUMP_30S_US, expectedOffsetUs: -30_000_000 },
    { name: 'forward 30 s', deltaUs: JUMP_30S_US, expectedOffsetUs: 30_000_000 },
    { name: 'back 1 min', deltaUs: -JUMP_1M_US, expectedOffsetUs: -60_000_000 },
    { name: 'forward 1 min', deltaUs: JUMP_1M_US, expectedOffsetUs: 60_000_000 },
    { name: 'back 1 h', deltaUs: -JUMP_1H_US, expectedOffsetUs: -3_600_000_000 },
    { name: 'forward 1 h', deltaUs: JUMP_1H_US, expectedOffsetUs: 3_600_000_000 },
  ];

  it.each(offsetCases)('jumps $name', ({ deltaUs, expectedOffsetUs }) => {
    const mid = us('2026-12-12T15:00:00Z');
    const res = jumpByOffset(mid, deltaUs, bounds);
    expect(res).toEqual({
      timeUs: mid + expectedOffsetUs,
      goLive: false,
      clampedToEarliest: false,
    });
  });

  it('clamps offset jumps to earliestUs and goes live at or past nowUs', () => {
    const backPastOldest = jumpByOffset(earliest + 10 * SEC_US, -JUMP_30S_US, bounds);
    expect(backPastOldest).toEqual({
      timeUs: earliest,
      goLive: false,
      clampedToEarliest: true,
    });

    const fwdPastNow = jumpByOffset(now - 10 * SEC_US, JUMP_30S_US, bounds);
    expect(fwdPastNow).toEqual({
      timeUs: now,
      goLive: true,
      clampedToEarliest: false,
    });
  });

  it('jumps previous and next day at the same local time across spring and autumn DST in America/Boise', () => {
    // Spring forward: 2026-03-08 is 23 hours long (MST -07:00 -> MDT -06:00)
    const mar8At1430 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 8 }, 14, 30, 15, tz);
    const mar7At1430 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 7 }, 14, 30, 15, tz);
    const springBounds: TimeBounds = {
      earliestUs: us('2026-03-01T00:00:00Z'),
      nowUs: us('2026-03-10T00:00:00Z'),
    };

    const prevSpring = jumpByDay(mar8At1430, -1, tz, springBounds);
    expect(prevSpring.timeUs).toBe(mar7At1430);
    expect(mar8At1430 - prevSpring.timeUs).toBe(23 * HOUR_US);
    expect(formatTime(prevSpring.timeUs, tz, true)).toBe('14:30:15');

    const nextSpring = jumpByDay(mar7At1430, 1, tz, springBounds);
    expect(nextSpring.timeUs).toBe(mar8At1430);
    expect(nextSpring.timeUs - mar7At1430).toBe(23 * HOUR_US);

    // Fall back: 2026-11-01 is 25 hours long (MDT -06:00 -> MST -07:00)
    const nov1At1430 = localDateTimeToUtcUs({ year: 2026, month: 11, day: 1 }, 14, 30, 15, tz);
    const oct31At1430 = localDateTimeToUtcUs({ year: 2026, month: 10, day: 31 }, 14, 30, 15, tz);
    const fallBounds: TimeBounds = {
      earliestUs: us('2026-10-25T00:00:00Z'),
      nowUs: us('2026-11-05T00:00:00Z'),
    };

    const prevFall = jumpByDay(nov1At1430, -1, tz, fallBounds);
    expect(prevFall.timeUs).toBe(oct31At1430);
    expect(nov1At1430 - prevFall.timeUs).toBe(25 * HOUR_US);
    expect(formatTime(prevFall.timeUs, tz, true)).toBe('14:30:15');

    const nextFall = jumpByDay(oct31At1430, 1, tz, fallBounds);
    expect(nextFall.timeUs).toBe(nov1At1430);
    expect(nextFall.timeUs - oct31At1430).toBe(25 * HOUR_US);

    // Day jump clamped to earliestUs and to nowUs (live)
    const clampedOld = jumpByDay(earliest + 2 * HOUR_US, -1, tz, bounds);
    expect(clampedOld).toEqual({ timeUs: earliest, goLive: false, clampedToEarliest: true });

    const clampedLive = jumpByDay(now - 2 * HOUR_US, 1, tz, bounds);
    expect(clampedLive).toEqual({ timeUs: now, goLive: true, clampedToEarliest: false });

    // Sticky hour after landing in a spring-forward missing hour:
    // 7 Mar 02:30 +1 day -> 8 Mar 03:30; +1 -> 9 Mar 03:30; -1 -> 7 Mar 03:30.
    const mar7At0230 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 7 }, 2, 30, 0, tz);
    const mar8At0330 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 8 }, 3, 30, 0, tz);
    const mar9At0330 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 9 }, 3, 30, 0, tz);
    const mar7At0330 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 7 }, 3, 30, 0, tz);

    const step1 = jumpByDay(mar7At0230, 1, tz, springBounds);
    expect(step1.timeUs).toBe(mar8At0330);
    expect(formatTime(step1.timeUs, tz, false)).toBe('03:30');

    const step2 = jumpByDay(step1.timeUs, 1, tz, springBounds);
    expect(step2.timeUs).toBe(mar9At0330);
    expect(formatTime(step2.timeUs, tz, false)).toBe('03:30');

    const stepBack = jumpByDay(step1.timeUs, -1, tz, springBounds);
    expect(stepBack.timeUs).toBe(mar7At0330);
    expect(formatTime(stepBack.timeUs, tz, false)).toBe('03:30');
  });

  const dstEdgeDayJumpCases: Array<{
    name: string;
    timeZone: string;
    fromIso: string;
    deltaDays: number;
    expectedIso: string;
    expectedLocal: string;
  }> = [
    {
      name: 'Boise: 7 Mar 02:30 MST +1 day -> 8 Mar 03:30 MDT (missing hour)',
      timeZone: 'America/Boise',
      fromIso: '2026-03-07T09:30:00Z',
      deltaDays: 1,
      expectedIso: '2026-03-08T09:30:00Z',
      expectedLocal: '03:30',
    },
    {
      name: 'Boise: 9 Mar 02:30 MDT -1 day -> 8 Mar 03:30 MDT (missing hour)',
      timeZone: 'America/Boise',
      fromIso: '2026-03-09T08:30:00Z',
      deltaDays: -1,
      expectedIso: '2026-03-08T09:30:00Z',
      expectedLocal: '03:30',
    },
    {
      name: 'Boise: 1 Nov second 01:30 MST -1 day -> 31 Oct 01:30 MDT',
      timeZone: 'America/Boise',
      fromIso: '2026-11-01T08:30:00Z',
      deltaDays: -1,
      expectedIso: '2026-10-31T07:30:00Z',
      expectedLocal: '01:30',
    },
    {
      name: 'Boise: 1 Nov second 01:30 MST +1 day -> 2 Nov 01:30 MST',
      timeZone: 'America/Boise',
      fromIso: '2026-11-01T08:30:00Z',
      deltaDays: 1,
      expectedIso: '2026-11-02T08:30:00Z',
      expectedLocal: '01:30',
    },
    {
      name: 'Boise: 2 Nov 01:30 MST -1 day -> 1 Nov first 01:30 MDT',
      timeZone: 'America/Boise',
      fromIso: '2026-11-02T08:30:00Z',
      deltaDays: -1,
      expectedIso: '2026-11-01T07:30:00Z',
      expectedLocal: '01:30',
    },
    {
      name: 'Boise: 31 Oct 01:30 MDT +1 day -> 1 Nov first 01:30 MDT',
      timeZone: 'America/Boise',
      fromIso: '2026-10-31T07:30:00Z',
      deltaDays: 1,
      expectedIso: '2026-11-01T07:30:00Z',
      expectedLocal: '01:30',
    },
    {
      name: 'Santiago: 5 Sep 00:10 CLT +1 day -> 6 Sep 01:10 CLST (missing midnight)',
      timeZone: 'America/Santiago',
      fromIso: '2026-09-05T04:10:00Z',
      deltaDays: 1,
      expectedIso: '2026-09-06T04:10:00Z',
      expectedLocal: '01:10',
    },
  ];

  it.each(dstEdgeDayJumpCases)(
    'handles DST missing/repeated hour day jump ($name)',
    ({ timeZone, fromIso, deltaDays, expectedIso, expectedLocal }) => {
      const fromUs = us(fromIso);
      const wideBounds: TimeBounds = {
        earliestUs: fromUs - 10 * 24 * HOUR_US,
        nowUs: fromUs + 10 * 24 * HOUR_US,
      };
      const res = jumpByDay(fromUs, deltaDays, timeZone, wideBounds);
      expect(res.timeUs).toBe(us(expectedIso));
      expect(formatTime(res.timeUs, timeZone, false)).toBe(expectedLocal);
    },
  );

  it('walks previous and next events across days, ignores plain motion, and goes live past the newest', () => {
    const e1: TimelineEvent = {
      id: 'day1-ev',
      startUs: us('2026-12-11T22:00:00Z'),
      endUs: us('2026-12-11T22:01:00Z'),
      classes: ['animal'],
    };
    const motion: TimelineEvent = {
      id: 'day2-motion',
      startUs: us('2026-12-12T05:00:00Z'),
      endUs: us('2026-12-12T05:00:10Z'),
      classes: ['motion'],
    };
    const e2: TimelineEvent = {
      id: 'day2-ev',
      startUs: us('2026-12-12T09:00:00Z'),
      endUs: us('2026-12-12T09:02:00Z'),
      classes: ['person'],
    };
    const events = prepareJumpEvents([e2, motion, e1]); // prepared once from unsorted input

    // More than 3 s into e2 -> prev restarts e2
    const restart = jumpToPrevEvent(e2.startUs + 15 * SEC_US, events, bounds);
    expect(restart?.targetEvent?.id).toBe('day2-ev');
    expect(restart?.timeUs).toBe(e2.startUs);

    // Within 3 s of e2 start -> prev crosses back to day1-ev (skipping plain motion)
    const crossBack = jumpToPrevEvent(e2.startUs + 2 * SEC_US, events, bounds);
    expect(crossBack?.targetEvent?.id).toBe('day1-ev');
    expect(crossBack?.timeUs).toBe(e1.startUs);

    // Previous-event 3 s grace threshold pinned at 2.9 s vs 3.1 s
    const graceCases: Array<{ name: string; offsetUs: number; expectedId: string }> = [
      { name: '2.9 s into e2 crosses back to e1', offsetUs: 2_900_000, expectedId: 'day1-ev' },
      { name: '3.0 s into e2 crosses back to e1', offsetUs: 3_000_000, expectedId: 'day1-ev' },
      { name: '3.1 s into e2 restarts e2', offsetUs: 3_100_000, expectedId: 'day2-ev' },
    ];
    for (const c of graceCases) {
      const res = jumpToPrevEvent(e2.startUs + c.offsetUs, events, bounds);
      expect(res?.targetEvent?.id).toBe(c.expectedId);
    }

    // Before first event -> null
    expect(jumpToPrevEvent(e1.startUs, events, bounds)).toBeNull();

    // Next from e1 crosses forward to e2 (skipping plain motion)
    const crossFwd = jumpToNextEvent(e1.startUs, events, bounds);
    expect(crossFwd.targetEvent?.id).toBe('day2-ev');
    expect(crossFwd.goLive).toBe(false);

    // Next from e2 (past newest) -> live
    const pastNewest = jumpToNextEvent(e2.startUs, events, bounds);
    expect(pastNewest).toEqual({
      timeUs: now,
      goLive: true,
      clampedToEarliest: false,
    });
  });

  it('walks previous and next recording breaks and goes live past the newest', () => {
    const b1 = us('2026-12-11T10:00:00Z');
    const b2 = us('2026-12-12T14:00:00Z');
    const breaks = [b1, b2];

    expect(jumpToPrevRecordingBreak(b2 + 10 * MIN_US, breaks, bounds)).toEqual({
      timeUs: b2,
      goLive: false,
      clampedToEarliest: false,
    });
    expect(jumpToPrevRecordingBreak(b2, breaks, bounds)).toEqual({
      timeUs: b1,
      goLive: false,
      clampedToEarliest: false,
    });
    expect(jumpToPrevRecordingBreak(b1, breaks, bounds)).toBeNull();

    expect(jumpToNextRecordingBreak(b1, breaks, bounds)).toEqual({
      timeUs: b2,
      goLive: false,
      clampedToEarliest: false,
    });
    expect(jumpToNextRecordingBreak(b2, breaks, bounds)).toEqual({
      timeUs: now,
      goLive: true,
      clampedToEarliest: false,
    });
  });

  it('pins all four hold-menu entries and a day either way keeps the time of day across a clock change', () => {
    expect(HOLD_JUMP_STEPS).toEqual([
      { kind: 'offset', durationUs: 5 * MIN_US, label: '5 minutes' },
      { kind: 'offset', durationUs: 30 * MIN_US, label: '30 minutes' },
      { kind: 'offset', durationUs: 2 * HOUR_US, label: '2 hours' },
      { kind: 'day', days: 1, label: '1 day' },
    ]);

    const mar7At1430 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 7 }, 14, 30, 0, tz);
    const mar8At1430 = localDateTimeToUtcUs({ year: 2026, month: 3, day: 8 }, 14, 30, 0, tz);
    const springBounds: TimeBounds = {
      earliestUs: us('2026-03-01T00:00:00Z'),
      nowUs: us('2026-03-10T00:00:00Z'),
    };

    // Forward across spring DST: 23 hours later, still 14:30 local
    const fwd = jumpByDay(mar7At1430, 1, tz, springBounds);
    expect(fwd.timeUs).toBe(mar8At1430);
    expect(fwd.timeUs - mar7At1430).toBe(23 * HOUR_US);
    expect(formatTime(fwd.timeUs, tz, false)).toBe('14:30');

    // Back across spring DST: 23 hours earlier, back to 14:30 on 7 March
    const back = jumpByDay(mar8At1430, -1, tz, springBounds);
    expect(back.timeUs).toBe(mar7At1430);
    expect(mar8At1430 - back.timeUs).toBe(23 * HOUR_US);
  });
});

describe('clampTimeToBounds', () => {
  const now = Date.parse('2026-12-13T15:00:00Z') * 1_000;
  const earliest = Date.parse('2026-12-01T00:00:00Z') * 1_000;
  it.each([
    { name: 'a time inside is kept', t: now - HOUR_US, earliestUs: earliest, want: now - HOUR_US },
    { name: 'a future time is held at now', t: now + MIN_US, earliestUs: earliest, want: now },
    { name: 'now itself is kept', t: now, earliestUs: earliest, want: now },
    { name: 'before the oldest footage is held at it', t: earliest - 1, earliestUs: earliest, want: earliest },
    { name: 'no footage leaves no lower bound', t: earliest - HOUR_US, earliestUs: null, want: earliest - HOUR_US },
    { name: 'now before the oldest footage wins', t: now - HOUR_US, earliestUs: now + MIN_US, want: now },
    { name: 'fractions are rounded', t: now - HOUR_US - 0.75, earliestUs: earliest, want: now - HOUR_US - 1 },
  ])('$name', ({ t, earliestUs, want }) => {
    expect(clampTimeToBounds(t, { earliestUs, nowUs: now })).toBe(want);
  });
});
