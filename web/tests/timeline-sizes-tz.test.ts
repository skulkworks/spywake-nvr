import { describe, expect, it, vi } from 'vitest';
import { buildPreviewCard } from '../src/ui/timeline/card';
import { TIMELINE_BUTTON_TOKENS, timelineSizes, type PointerKind } from '../src/ui/timeline/sizes';
import { timelineTicks } from '../src/ui/timeline/ticks';
import {
  addCalendarDays,
  formatDayLabel,
  formatDuration,
  formatTime,
  formatWeekdayDate,
  localDateKey,
  localDateTimeToUtcUs,
  localMidnightUs,
  resolveLocalDateTime,
  zonedParts,
} from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const us = (iso: string): number => Date.parse(iso) * 1_000;

describe('timeline size tokens', () => {
  const cases: Array<{
    pointer: PointerKind;
    smallestButton: number;
    trackHead: number;
    trackWell: number;
    trackLabels: number;
    trackHit: number;
    markH: number;
    markMinW: number;
    clusterMinW: number;
    eventHit: number;
    snapDistance: number;
    dragStartSlop: number;
    playheadKnob: number;
  }> = [
    {
      pointer: 'mouse',
      smallestButton: 32,
      trackHead: 16,
      trackWell: 36,
      trackLabels: 20,
      trackHit: 72,
      markH: 24,
      markMinW: 8,
      clusterMinW: 24,
      eventHit: 28,
      snapDistance: 10,
      dragStartSlop: 4,
      playheadKnob: 12,
    },
    {
      pointer: 'touch',
      smallestButton: 44,
      trackHead: 16,
      trackWell: 52,
      trackLabels: 24,
      trackHit: 92,
      markH: 36,
      markMinW: 10,
      clusterMinW: 28,
      eventHit: 44,
      snapDistance: 16,
      dragStartSlop: 8,
      playheadKnob: 16,
    },
  ];

  it.each(cases)('pins every size for $pointer', (c) => {
    expect(TIMELINE_BUTTON_TOKENS['--sw-hit-pointer']).toBe(32);
    expect(TIMELINE_BUTTON_TOKENS['--sw-hit-touch']).toBe(44);
    const s = timelineSizes(c.pointer);
    expect(s.smallestButton).toBe(c.smallestButton);
    expect(s['--sw-track-head']).toBe(c.trackHead);
    expect(s['--sw-track-well']).toBe(c.trackWell);
    expect(s['--sw-track-labels']).toBe(c.trackLabels);
    expect(s['--sw-track-hit']).toBe(c.trackHit);
    expect(s['--sw-track-head'] + s['--sw-track-well'] + s['--sw-track-labels']).toBe(c.trackHit);
    expect(s['--sw-mark-h']).toBe(c.markH);
    expect(s['--sw-mark-min-w']).toBe(c.markMinW);
    expect(s['--sw-cluster-min-w']).toBe(c.clusterMinW);
    expect(s['--sw-event-hit']).toBe(c.eventHit);
    expect(s.snapDistance).toBe(c.snapDistance);
    expect(s.dragStartSlop).toBe(c.dragStartSlop);
    expect(s.playheadKnob).toBe(c.playheadKnob);
  });
});

describe('timezone helpers', () => {
  it('computes 23-hour spring-forward and 25-hour fall-back days in America/Boise', () => {
    const tz = 'America/Boise';
    // Spring forward: 2026-03-08 (MST -07:00 -> MDT -06:00 at 02:00 local)
    const springStart = localMidnightUs({ year: 2026, month: 3, day: 8 }, tz);
    const springEnd = localMidnightUs({ year: 2026, month: 3, day: 9 }, tz);
    expect(springStart).toBe(us('2026-03-08T07:00:00Z'));
    expect(springEnd).toBe(us('2026-03-09T06:00:00Z'));
    expect(springEnd - springStart).toBe(23 * HOUR_US);

    // Fall back: 2026-11-01 (MDT -06:00 -> MST -07:00 at 02:00 local)
    const fallStart = localMidnightUs({ year: 2026, month: 11, day: 1 }, tz);
    const fallEnd = localMidnightUs({ year: 2026, month: 11, day: 2 }, tz);
    expect(fallStart).toBe(us('2026-11-01T06:00:00Z'));
    expect(fallEnd).toBe(us('2026-11-02T07:00:00Z'));
    expect(fallEnd - fallStart).toBe(25 * HOUR_US);
  });

  it('flags spring-forward gap times and picks the first occurrence on fall-back overlap', () => {
    const tz = 'America/Boise';
    const gap = resolveLocalDateTime({ year: 2026, month: 3, day: 8 }, 2, 30, 0, tz);
    expect(gap.exists).toBe(false);
    expect(gap.utcUs).toBe(us('2026-03-08T09:30:00Z')); // 03:30 MDT

    const overlap = resolveLocalDateTime({ year: 2026, month: 11, day: 1 }, 1, 30, 0, tz);
    expect(overlap.exists).toBe(true);
    expect(overlap.utcUs).toBe(us('2026-11-01T07:30:00Z')); // first 01:30 (MDT)
  });

  it('formats times, weekday dates, day labels, and durations', () => {
    const tz = 'America/Boise';
    const now = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 11, 43, 15, tz);
    expect(formatTime(now, tz, false)).toBe('11:43');
    expect(formatTime(now, tz, true)).toBe('11:43:15');
    expect(formatWeekdayDate(now, tz)).toBe('Sun 13');
    expect(zonedParts(now, tz)).toMatchObject({
      year: 2026,
      month: 12,
      day: 13,
      hour: 11,
      minute: 43,
      second: 15,
      weekday: 'Sun',
      monthShort: 'Dec',
    });

    const yesterday = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 9, 0, 0, tz);
    const twoDaysAgo = localDateTimeToUtcUs({ year: 2026, month: 12, day: 11 }, 9, 0, 0, tz);
    const prevMonth = localDateTimeToUtcUs({ year: 2026, month: 11, day: 14 }, 6, 12, 0, tz);
    expect(formatDayLabel(now, now, tz)).toBe('Today');
    expect(formatDayLabel(yesterday, now, tz)).toBe('Yesterday');
    expect(formatDayLabel(twoDaysAgo, now, tz)).toBe('Fri 11 Dec');
    expect(formatDayLabel(prevMonth, now, tz)).toBe('Sat 14 Nov');

    expect(localDateKey(addCalendarDays({ year: 2026, month: 2, day: 28 }, 1))).toBe('2026-03-01');
    expect(formatDuration(8 * SEC_US)).toBe('8s');
    expect(formatDuration(98 * SEC_US)).toBe('1m 38s');
    expect(formatDuration(12 * MIN_US)).toBe('12m');
    expect(formatDuration(2 * HOUR_US + 14 * MIN_US)).toBe('2h 14m');
    expect(formatDuration(3 * HOUR_US)).toBe('3h');
  });

  it('caches one Intl.DateTimeFormat per time zone across 200 calls to ticks and card', () => {
    const tz = 'America/Chicago';
    const OriginalDateTimeFormat = Intl.DateTimeFormat;
    const spy = vi
      .spyOn(Intl, 'DateTimeFormat')
      .mockImplementation(function (...args: ConstructorParameters<typeof Intl.DateTimeFormat>) {
        return new OriginalDateTimeFormat(...args);
      });
    try {
      const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
      const view = createTimelineView({ playheadUs: nowUs, spanUs: 24 * HOUR_US, widthPx: 960 });

      const firstTicks = timelineTicks(view, tz);
      const firstCard = buildPreviewCard({
        timeUs: nowUs - 15 * MIN_US,
        nowUs,
        timeZone: tz,
        view,
        coverage: { kind: 'recorded' },
        keyPictureTimeUs: nowUs - 15 * MIN_US - 3 * SEC_US,
      });

      let lastTicks = firstTicks;
      let lastCard = firstCard;
      for (let i = 1; i < 200; i++) {
        lastTicks = timelineTicks(view, tz);
        lastCard = buildPreviewCard({
          timeUs: nowUs - 15 * MIN_US,
          nowUs,
          timeZone: tz,
          view,
          coverage: { kind: 'recorded' },
          keyPictureTimeUs: nowUs - 15 * MIN_US - 3 * SEC_US,
        });
      }

      expect(spy.mock.calls.length).toBe(1);
      expect(lastTicks).toEqual(firstTicks);
      expect(lastCard).toEqual(firstCard);
    } finally {
      spy.mockRestore();
    }
  });
});
