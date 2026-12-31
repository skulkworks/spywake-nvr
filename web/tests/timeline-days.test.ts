import { describe, expect, it } from 'vitest';
import {
  LOADING_LABEL_MIN_WIDTH_PX,
  daysInInterval,
  formatLoadingDayLabel,
  daysNeededForView,
  daysToLoadNext,
  loadingStretches,
  localDaySpan,
} from '../src/ui/timeline/days';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const us = (iso: string): number => Date.parse(iso) * 1_000;

describe('timeline day loading', () => {
  const tz = 'America/Boise';

  it('produces 23-hour, 24-hour, and 25-hour local day spans in America/Boise', () => {
    const spring = localDaySpan('2026-03-08', tz);
    expect(spring.durationUs).toBe(23 * HOUR_US);
    expect(spring.startUs).toBe(us('2026-03-08T07:00:00Z'));
    expect(spring.endUs).toBe(us('2026-03-09T06:00:00Z'));

    const normal = localDaySpan('2026-12-13', tz);
    expect(normal.durationUs).toBe(24 * HOUR_US);
    expect(normal.startUs).toBe(us('2026-12-13T07:00:00Z'));
    expect(normal.endUs).toBe(us('2026-12-14T07:00:00Z'));

    const fall = localDaySpan('2026-11-01', tz);
    expect(fall.durationUs).toBe(25 * HOUR_US);
    expect(fall.startUs).toBe(us('2026-11-01T06:00:00Z'));
    expect(fall.endUs).toBe(us('2026-11-02T07:00:00Z'));

    // Interval spanning across the 23-hour day returns exact contiguous boundaries
    const acrossSpring = daysInInterval(us('2026-03-07T20:00:00Z'), us('2026-03-09T10:00:00Z'), tz);
    expect(acrossSpring.map((d) => [d.key, d.durationUs / HOUR_US])).toEqual([
      ['2026-03-07', 24],
      ['2026-03-08', 23],
      ['2026-03-09', 24],
    ]);
  });

  it('identifies visible days needed and queues days within one view-width of either edge', () => {
    const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
    // Fixed 1 h view at 01:00 -> visible is [00:15, 01:15] on Dec 13.
    // One view-width earlier is [23:15 Dec 12, 00:15 Dec 13] -> triggers prefetch of 2026-12-12!
    const playheadClose = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 1, 0, 0, tz);
    const viewClose = createTimelineView({ playheadUs: playheadClose, spanUs: HOUR_US, widthPx: 800 });

    expect(daysNeededForView(viewClose, tz, nowUs).map((d) => d.key)).toEqual(['2026-12-13']);
    expect(daysToLoadNext(viewClose, tz, nowUs, new Set(['2026-12-13'])).map((d) => d.key)).toEqual([
      '2026-12-12',
    ]);

    // Fixed 1 h view at 02:00 -> visible is [01:15, 02:15].
    // One view-width earlier is [00:15, 01:15] (still Dec 13) -> does NOT prefetch Dec 12 yet!
    const playheadFar = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 2, 0, 0, tz);
    const viewFar = createTimelineView({ playheadUs: playheadFar, spanUs: HOUR_US, widthPx: 800 });
    expect(daysToLoadNext(viewFar, tz, nowUs, new Set(['2026-12-13']))).toEqual([]);
  });

  it('excludes already loaded, pending, future, and before-earliest days and prioritizes visible days', () => {
    const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
    const earliestUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 11 }, 6, 0, 0, tz);
    // 24 h view centered near midnight Dec 11/12: visible covers Dec 11 and Dec 12; prefetch reaches Dec 10 and Dec 13
    const playhead = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 6, 0, 0, tz);
    const view = createTimelineView({ playheadUs: playhead, spanUs: 24 * HOUR_US, widthPx: 960 });

    const queue = daysToLoadNext(
      view,
      tz,
      nowUs,
      new Set(['2026-12-13']), // loaded
      new Set(['2026-12-11']), // pending
      earliestUs, // Dec 10 is completely before earliestUs
    );
    // Only 2026-12-12 remains (Dec 10 before earliest, Dec 11 pending, Dec 13 loaded)
    expect(queue.map((d) => d.key)).toEqual(['2026-12-12']);

    // Without pending, visible days (Dec 12 closest to playhead, then Dec 11) come before prefetch (Dec 13)
    const fullQueue = daysToLoadNext(view, tz, nowUs, new Set(), undefined, earliestUs);
    expect(fullQueue.map((d) => d.key)).toEqual(['2026-12-12', '2026-12-11', '2026-12-13']);
  });

  it('computes loading stretches clipped to view, earliestUs, and nowUs with label visibility', () => {
    expect(LOADING_LABEL_MIN_WIDTH_PX).toBe(90);
    const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
    const earliestUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 11 }, 18, 0, 0, tz);

    // Moving 24 h view from Dec 11 12:00 to Dec 12 12:00 (width 960 px -> 40 px/h)
    const view = createTimelineView({
      model: 'moving',
      playheadUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 6, 0, 0, tz),
      spanUs: 24 * HOUR_US,
      widthPx: 960,
      viewEndUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 12, 0, 0, tz),
    });

    // Dec 12 is loaded, Dec 11 is NOT loaded. Dec 11 clipped to [18:00, 24:00) = 6 h = 240 px -> showLabel true
    const stretches = loadingStretches(view, tz, nowUs, new Set(['2026-12-12']), earliestUs);
    expect(stretches).toHaveLength(1);
    expect(stretches[0]).toMatchObject({
      dayKey: '2026-12-11',
      startUs: earliestUs,
      endUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 0, 0, 0, tz),
      x1: 240,
      x2: 480,
      label: 'Loading Fri 11 Dec…',
      showLabel: true,
    });

    // Narrow stretch (2 h at 40 px/h = 80 px < 90 px) hides the label
    const narrowView = createTimelineView({
      model: 'moving',
      playheadUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 12, 0, 0, tz),
      spanUs: 24 * HOUR_US,
      widthPx: 960,
      viewEndUs: localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 22, 0, 0, tz),
    });
    const narrow = loadingStretches(narrowView, tz, nowUs, new Set(['2026-12-12']), earliestUs);
    expect(narrow).toHaveLength(1);
    expect(narrow[0].x2 - narrow[0].x1).toBe(80);
    expect(narrow[0].showLabel).toBe(false);

    // Unloaded today shows "Loading today…" and clips at nowUs (not into the future)
    const liveView = createTimelineView({
      playheadUs: nowUs,
      spanUs: 1 * HOUR_US,
      widthPx: 800,
    });
    const todayLoading = loadingStretches(liveView, tz, nowUs, new Set());
    expect(todayLoading).toHaveLength(1);
    expect(todayLoading[0].label).toBe('Loading today…');
    expect(todayLoading[0].endUs).toBe(nowUs);
    expect(todayLoading[0].startUs).toBe(nowUs - 45 * MIN_US);
  });

  it.each([
    { name: 'today', at: '2026-12-13T09:00:00Z', label: 'Loading today…' },
    { name: 'yesterday', at: '2026-12-12T09:00:00Z', label: 'Loading yesterday…' },
    { name: 'earlier this month', at: '2026-12-11T09:00:00Z', label: 'Loading Fri 11 Dec…' },
    { name: 'last month', at: '2026-11-27T09:00:00Z', label: 'Loading Fri 27 Nov…' },
  ])('labels a day still loading $name in lower case mid-sentence', ({ at, label }) => {
    expect(formatLoadingDayLabel(us(at), us('2026-12-13T15:00:00Z'), 'UTC')).toBe(label);
  });
});
