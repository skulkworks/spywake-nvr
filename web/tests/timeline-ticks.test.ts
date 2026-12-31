import { describe, expect, it } from 'vitest';
import { localDaySpan } from '../src/ui/timeline/days';
import {
  MIN_TICK_GAP_PX,
  TICK_STEPS_US,
  chooseTickStepUs,
  timelineTicks,
} from '../src/ui/timeline/ticks';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const us = (iso: string): number => Date.parse(iso) * 1_000;

describe('timeline ticks', () => {
  it('pins the tick step list and 64 px minimum spacing', () => {
    expect(MIN_TICK_GAP_PX).toBe(64);
    expect(TICK_STEPS_US).toEqual([
      1 * MIN_US,
      2 * MIN_US,
      5 * MIN_US,
      10 * MIN_US,
      15 * MIN_US,
      30 * MIN_US,
      1 * HOUR_US,
      2 * HOUR_US,
      3 * HOUR_US,
      6 * HOUR_US,
    ]);
  });

  const stepCases: Array<{
    name: string;
    spanUs: number;
    widthPx: number;
    expectedStepUs: number;
  }> = [
    { name: '5 min @ 960 px -> 1 min', spanUs: 5 * MIN_US, widthPx: 960, expectedStepUs: 1 * MIN_US },
    { name: '5 min @ 320 px -> 1 min (exact 64 px)', spanUs: 5 * MIN_US, widthPx: 320, expectedStepUs: 1 * MIN_US },
    { name: '5 min @ 310 px -> 2 min', spanUs: 5 * MIN_US, widthPx: 310, expectedStepUs: 2 * MIN_US },
    { name: '1 h @ 960 px -> 5 min', spanUs: 1 * HOUR_US, widthPx: 960, expectedStepUs: 5 * MIN_US },
    { name: '1 h @ 600 px -> 10 min', spanUs: 1 * HOUR_US, widthPx: 600, expectedStepUs: 10 * MIN_US },
    { name: '1 h @ 360 px -> 15 min', spanUs: 1 * HOUR_US, widthPx: 360, expectedStepUs: 15 * MIN_US },
    { name: '6 h @ 768 px -> 30 min', spanUs: 6 * HOUR_US, widthPx: 768, expectedStepUs: 30 * MIN_US },
    { name: '12 h @ 768 px -> 1 h', spanUs: 12 * HOUR_US, widthPx: 768, expectedStepUs: 1 * HOUR_US },
    { name: '24 h @ 960 px -> 2 h', spanUs: 24 * HOUR_US, widthPx: 960, expectedStepUs: 2 * HOUR_US },
    { name: '24 h @ 600 px -> 3 h', spanUs: 24 * HOUR_US, widthPx: 600, expectedStepUs: 3 * HOUR_US },
    { name: '24 h @ 360 px -> 6 h', spanUs: 24 * HOUR_US, widthPx: 360, expectedStepUs: 6 * HOUR_US },
  ];

  it.each(stepCases)('selects tick step ($name)', ({ spanUs, widthPx, expectedStepUs }) => {
    expect(chooseTickStepUs(spanUs, widthPx)).toBe(expectedStepUs);
  });

  it('produces ticks at 5 min, 1 h, and 24 h all at least 64 px apart', () => {
    const tz = 'America/Boise';
    const anchor = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);

    const view5m = createTimelineView({ playheadUs: anchor, spanUs: 5 * MIN_US, widthPx: 800 });
    const ticks5m = timelineTicks(view5m, tz);
    expect(ticks5m.map((t) => t.label)).toEqual(['11:57', '11:58', '11:59', '12:00', '12:01']);
    for (let i = 1; i < ticks5m.length; i++) {
      expect(ticks5m[i].x - ticks5m[i - 1].x).toBeGreaterThanOrEqual(64);
    }

    const view1h = createTimelineView({ playheadUs: anchor, spanUs: 1 * HOUR_US, widthPx: 600 });
    const ticks1h = timelineTicks(view1h, tz);
    expect(ticks1h.map((t) => t.label)).toEqual(['11:20', '11:30', '11:40', '11:50', '12:00', '12:10']);
    for (let i = 1; i < ticks1h.length; i++) {
      expect(ticks1h[i].x - ticks1h[i - 1].x).toBeGreaterThanOrEqual(64);
    }

    const view24h = createTimelineView({ playheadUs: anchor, spanUs: 24 * HOUR_US, widthPx: 600 });
    const ticks24h = timelineTicks(view24h, tz);
    expect(ticks24h.map((t) => t.label)).toEqual([
      '18:00',
      '21:00',
      'Sun 13',
      '03:00',
      '06:00',
      '09:00',
      '12:00',
      '15:00',
      '18:00',
    ]);
    expect(ticks24h.find((t) => t.isMidnight)?.label).toBe('Sun 13');
    for (let i = 1; i < ticks24h.length; i++) {
      expect(ticks24h[i].x - ticks24h[i - 1].x).toBeGreaterThanOrEqual(64);
    }
  });

  it('handles spring-forward DST in America/Boise (2026-03-08, 23-hour day)', () => {
    const tz = 'America/Boise';
    // Hourly view crossing 00:00..06:00 local (02:00 does not exist: 01:00 MST -> 03:00 MDT)
    const viewHourly = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-03-08T09:00:00Z'),
      spanUs: 6 * HOUR_US,
      widthPx: 600, // 1 h step = 100 px
      viewEndUs: us('2026-03-08T12:00:00Z'), // 06:00Z (23:00 Sat) to 12:00Z (06:00 Sun)
    });
    const hourlyTicks = timelineTicks(viewHourly, tz);
    expect(hourlyTicks.map((t) => t.label)).toEqual([
      '23:00',
      'Sun 8',
      '01:00',
      '03:00',
      '04:00',
      '05:00',
      '06:00',
    ]);
    expect(hourlyTicks.some((t) => t.label === '02:00')).toBe(false);
    expect(hourlyTicks.find((t) => t.isMidnight)?.timeUs).toBe(us('2026-03-08T07:00:00Z'));

    // 24-hour view spanning both Sun 8 and Mon 9 midnights (23 h apart)
    const view24h = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-03-09T00:00:00Z'),
      spanUs: 24 * HOUR_US,
      widthPx: 960, // 2 h step = 80 px
      viewEndUs: us('2026-03-09T06:30:00Z'), // starts 2026-03-08T06:30:00Z (before Sun 8 midnight)
    });
    const ticks24h = timelineTicks(view24h, tz);
    const mids = ticks24h.filter((t) => t.isMidnight);
    expect(mids.map((m) => m.label)).toEqual(['Sun 8', 'Mon 9']);
    expect(mids[0].timeUs).toBe(us('2026-03-08T07:00:00Z'));
    expect(mids[1].timeUs).toBe(us('2026-03-09T06:00:00Z'));
    expect(mids[1].timeUs - mids[0].timeUs).toBe(23 * HOUR_US);
    expect(ticks24h.some((t) => t.label === '02:00')).toBe(false);
    for (let i = 1; i < ticks24h.length; i++) {
      expect(ticks24h[i].x - ticks24h[i - 1].x).toBeGreaterThanOrEqual(64 - 1e-6);
    }
  });

  it('handles fall-back DST in America/Boise (2026-11-01, 25-hour day)', () => {
    const tz = 'America/Boise';
    // Hourly view across repeated 01:00 hour (01:00 MDT at 07:00Z, 01:00 MST at 08:00Z)
    const viewHourly = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-11-01T08:00:00Z'),
      spanUs: 6 * HOUR_US,
      widthPx: 600, // 1 h step = 100 px
      viewEndUs: us('2026-11-01T11:00:00Z'), // 05:00Z (23:00 Sat) to 11:00Z (04:00 Sun)
    });
    const hourlyTicks = timelineTicks(viewHourly, tz);
    expect(hourlyTicks.map((t) => t.label)).toEqual([
      '23:00',
      'Sun 1',
      '01:00',
      '01:00',
      '02:00',
      '03:00',
      '04:00',
    ]);
    expect(hourlyTicks[2].timeUs).toBe(us('2026-11-01T07:00:00Z'));
    expect(hourlyTicks[3].timeUs).toBe(us('2026-11-01T08:00:00Z'));

    // 24-hour view ending just after Mon 2 midnight: Sun 1 midnight is at 06:00Z (outside if start is 07:30Z),
    // so test a view starting at 06:00Z (Sun 1) to 06:00Z next day (23:00 Sun) and another covering Mon 2 midnight.
    const view24h = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-11-02T00:00:00Z'),
      spanUs: 24 * HOUR_US,
      widthPx: 960, // 2 h step = 80 px
      viewEndUs: us('2026-11-02T08:00:00Z'), // starts 2026-11-01T08:00:00Z (second 01:00)
    });
    const ticks24h = timelineTicks(view24h, tz);
    const mon = ticks24h.find((t) => t.isMidnight);
    expect(mon?.label).toBe('Mon 2');
    expect(mon?.timeUs).toBe(us('2026-11-02T07:00:00Z'));
    for (let i = 1; i < ticks24h.length; i++) {
      expect(ticks24h[i].x - ticks24h[i - 1].x).toBeGreaterThanOrEqual(64 - 1e-6);
    }
  });

  const multiZoneDayCases: Array<{
    name: string;
    timeZone: string;
    dayKey: string;
    expectedHours: number;
    viewEndIso: string;
    spanHours: number;
    expectedLabels: string[];
  }> = [
    {
      name: 'America/Santiago spring missing midnight (6 Sep 2026, 23 h, starts at 01:00)',
      timeZone: 'America/Santiago',
      dayKey: '2026-09-06',
      expectedHours: 23,
      viewEndIso: '2026-09-06T07:00:00Z', // 02:00Z (22:00 Sat) to 07:00Z (04:00 Sun)
      spanHours: 5,
      expectedLabels: ['22:00', '23:00', 'Sun 6', '02:00', '03:00', '04:00'],
    },
    {
      name: 'America/Santiago autumn repeated 23:00 (4 Apr 2026, 25 h)',
      timeZone: 'America/Santiago',
      dayKey: '2026-04-04',
      expectedHours: 25,
      viewEndIso: '2026-04-05T05:00:00Z', // 01:00Z (22:00 Sat) to 05:00Z (01:00 Sun)
      spanHours: 4,
      expectedLabels: ['22:00', '23:00', '23:00', 'Sun 5', '01:00'],
    },
    {
      name: 'Australia/Adelaide autumn repeated 02:00 (5 Apr 2026, 25 h, half-hour offset)',
      timeZone: 'Australia/Adelaide',
      dayKey: '2026-04-05',
      expectedHours: 25,
      viewEndIso: '2026-04-04T18:30:00Z', // 13:30Z (00:00 Sun) to 18:30Z (04:00 Sun)
      spanHours: 5,
      expectedLabels: ['Sun 5', '01:00', '02:00', '02:00', '03:00', '04:00'],
    },
    {
      name: 'Australia/Adelaide spring skipped 02:00 (4 Oct 2026, 23 h, half-hour offset)',
      timeZone: 'Australia/Adelaide',
      dayKey: '2026-10-04',
      expectedHours: 23,
      viewEndIso: '2026-10-03T18:30:00Z', // 14:30Z (00:00 Sun) to 18:30Z (05:00 Sun)
      spanHours: 4,
      expectedLabels: ['Sun 4', '01:00', '03:00', '04:00', '05:00'],
    },
    {
      name: 'Asia/Kolkata (+05:30) ticks land on round local hours',
      timeZone: 'Asia/Kolkata',
      dayKey: '2026-12-13',
      expectedHours: 24,
      viewEndIso: '2026-12-12T22:30:00Z', // 18:30Z (00:00 Sun) to 22:30Z (04:00 Sun)
      spanHours: 4,
      expectedLabels: ['Sun 13', '01:00', '02:00', '03:00', '04:00'],
    },
  ];

  it.each(multiZoneDayCases)(
    'computes day length and hourly tick labels for $name',
    ({ timeZone, dayKey, expectedHours, viewEndIso, spanHours, expectedLabels }) => {
      const span = localDaySpan(dayKey, timeZone);
      expect(span.durationUs).toBe(expectedHours * HOUR_US);

      const viewEndUs = us(viewEndIso);
      const view = createTimelineView({
        model: 'moving',
        playheadUs: viewEndUs - 1 * HOUR_US,
        spanUs: spanHours * HOUR_US,
        widthPx: spanHours * 100, // 100 px/h -> 1 h step
        viewEndUs,
      });
      const ticks = timelineTicks(view, timeZone);
      expect(ticks.map((t) => t.label)).toEqual(expectedLabels);
    },
  );
});
