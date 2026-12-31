import { describe, expect, it } from 'vitest';
import {
  GAP_LABEL_MIN_WIDTH_PX,
  buildCoverageLayout,
  coverageAtTime,
  endedRunsFromFootageTransition,
  coverageAt,
  coverageInRange,
  footageStartTimes,
  prepareCoverage as prepareWhole,
  prepareCoverageHistory,
  type FootageInput,
  type PrepareCoverageInput,
  type PreparedCoverage,
  type StreamCoverageInput,
} from '../src/ui/timeline/coverage';
import { localDateTimeToUtcUs, localDayKeyOf } from '../src/ui/timeline/timezone';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

// Every input the tests below prepare is kept, so the last tests can check that a coverage history gives the same
// results for each of them at other times of now.
const preparedInputs: PrepareCoverageInput[] = [];
function prepareCoverage(input: PrepareCoverageInput): PreparedCoverage {
  preparedInputs.push(input);
  return prepareWhole(input);
}

const T0 = Date.parse('2026-12-13T12:00:00Z') * 1_000;
const UTC = 'UTC';
const LOADED_DEC13 = new Set(['2026-12-13']);

describe('timeline coverage runs for drawing', () => {
  it('clips recorded, sub-only, gaps, before-oldest, and future stretches to the view', () => {
    expect(GAP_LABEL_MIN_WIDTH_PX).toBe(120);
    const nowUs = T0 + 4 * HOUR_US;
    const earliestUs = T0 + 30 * MIN_US;

    const items: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: T0 + 1 * HOUR_US,
        runs: [
          // Main covers [1h, 2h) and [3h, 3h 30m)
          { start_us: T0 + 1 * HOUR_US, end_us: T0 + 2 * HOUR_US, recorded_us: 1 * HOUR_US },
          { start_us: T0 + 3 * HOUR_US, end_us: T0 + 3 * HOUR_US + 30 * MIN_US, recorded_us: 30 * MIN_US },
        ],
      },
      {
        stream: 'sub',
        earliest_us: earliestUs,
        runs: [
          // Sub covers [30m, 2h) (first 30m is sub-only, next 1h overlaps main)
          { start_us: earliestUs, end_us: T0 + 2 * HOUR_US, recorded_us: 90 * MIN_US },
          // Sub also covers [3h, 3h 30m)
          { start_us: T0 + 3 * HOUR_US, end_us: T0 + 3 * HOUR_US + 30 * MIN_US, recorded_us: 30 * MIN_US },
        ],
      },
    ];

    // Moving 5 h view from T0 to T0 + 5h on 1000 px track (200 px/h)
    const view = createTimelineView({
      model: 'moving',
      playheadUs: nowUs,
      spanUs: 5 * HOUR_US,
      widthPx: 1000,
      viewEndUs: T0 + 5 * HOUR_US,
    });

    const prepared = prepareCoverage({
      nowUs,
      items,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layout = buildCoverageLayout(prepared, view);
    expect(layout.earliestUs).toBe(earliestUs);
    expect(footageStartTimes(prepared)).toEqual([earliestUs, T0 + 3 * HOUR_US]);

    // Before oldest: [0h, 30m) -> x [0, 100]
    expect(layout.beforeOldest).toEqual({
      startUs: T0,
      endUs: earliestUs,
      x1: 0,
      x2: 100,
    });

    // Future: [4h, 5h) -> x [800, 1000]
    expect(layout.future).toEqual({
      startUs: nowUs,
      endUs: T0 + 5 * HOUR_US,
      x1: 800,
      x2: 1000,
    });

    // Sub-only: [30m, 1h) -> x [100, 200]
    expect(layout.subOnly).toEqual([
      {
        kind: 'sub-only',
        startUs: earliestUs,
        endUs: T0 + 1 * HOUR_US,
        x1: 100,
        x2: 200,
        coverageRatio: 1,
      },
    ]);

    // Recorded (main): [1h, 2h) and [3h, 3h 30m)
    expect(layout.recorded).toEqual([
      {
        kind: 'recorded',
        startUs: T0 + 1 * HOUR_US,
        endUs: T0 + 2 * HOUR_US,
        x1: 200,
        x2: 400,
        coverageRatio: 1,
      },
      {
        kind: 'recorded',
        startUs: T0 + 3 * HOUR_US,
        endUs: T0 + 3 * HOUR_US + 30 * MIN_US,
        x1: 600,
        x2: 700,
        coverageRatio: 1,
      },
    ]);

    // Gaps: [2h, 3h) = 200 px wide (showLabel true) and [3h 30m, 4h) = 100 px wide (showLabel false)
    expect(layout.gaps).toHaveLength(2);
    expect(layout.gaps[0]).toMatchObject({
      startUs: T0 + 2 * HOUR_US,
      endUs: T0 + 3 * HOUR_US,
      openStart: false,
      openEnd: false,
      durationUs: 1 * HOUR_US,
      x1: 400,
      x2: 600,
      label: 'No recording · 1h',
      showLabel: true,
    });
    expect(layout.gaps[1]).toMatchObject({
      startUs: T0 + 3 * HOUR_US + 30 * MIN_US,
      endUs: nowUs,
      openStart: false,
      openEnd: false,
      durationUs: 30 * MIN_US,
      x1: 700,
      x2: 800,
      label: 'No recording · 30m',
      showLabel: false,
    });
  });

  it('grows the newest run to now while recording_since_us is set and stops when null', () => {
    const now1 = T0 + 2 * HOUR_US;
    const now2 = T0 + 2 * HOUR_US + 15 * MIN_US;
    const items: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: T0,
        runs: [{ start_us: T0, end_us: T0 + 1 * HOUR_US, recorded_us: 1 * HOUR_US }],
      },
    ];
    const footageActive: FootageInput = {
      main: {
        earliest_us: T0,
        last_end_us: T0 + 1 * HOUR_US,
        recording_since_us: T0 + 1 * HOUR_US + 10 * MIN_US,
        rewrites: 0,
      },
      sub: null,
    };

    const view1 = createTimelineView({ playheadUs: now1, spanUs: 3 * HOUR_US, widthPx: 900 });
    const prepared1 = prepareCoverage({
      nowUs: now1,
      items,
      footage: footageActive,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layout1 = buildCoverageLayout(prepared1, view1);
    expect(layout1.recorded).toHaveLength(2);
    expect(layout1.recorded[1].startUs).toBe(T0 + 1 * HOUR_US + 10 * MIN_US);
    expect(layout1.recorded[1].endUs).toBe(now1);
    expect(layout1.gaps).toHaveLength(1);
    expect(layout1.gaps[0].label).toBe('No recording · 10m');

    // Advance now by 15 minutes with the same footage mirror: the live run grows without refetching coverage
    const view2 = createTimelineView({ playheadUs: now2, spanUs: 3 * HOUR_US, widthPx: 900 });
    const prepared2 = prepareCoverage({
      nowUs: now2,
      items,
      footage: footageActive,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layout2 = buildCoverageLayout(prepared2, view2);
    expect(layout2.recorded[1].endUs).toBe(now2);

    // When recording stops at +1h 30m (after recording since +1h 10m), the closed tail stays recorded
    // and only [+1h 30m, now1) becomes a gap without refetching coverage.
    const stoppedAt = T0 + 1 * HOUR_US + 30 * MIN_US;
    const footageStopped: FootageInput = {
      main: {
        earliest_us: T0,
        last_end_us: stoppedAt,
        recording_since_us: null,
        rewrites: 0,
      },
      sub: null,
    };
    const endedRuns = endedRunsFromFootageTransition(footageActive, footageStopped);
    expect(endedRuns).toEqual([
      {
        stream: 'main',
        run: {
          start_us: T0 + 1 * HOUR_US + 10 * MIN_US,
          end_us: stoppedAt,
          recorded_us: 20 * MIN_US,
        },
      },
    ]);
    const preparedStopped = prepareCoverage({
      nowUs: now1,
      items,
      footage: footageStopped,
      endedRuns,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layoutStopped = buildCoverageLayout(preparedStopped, view1);
    expect(layoutStopped.recorded).toHaveLength(2);
    expect(layoutStopped.recorded[1].startUs).toBe(T0 + 1 * HOUR_US + 10 * MIN_US);
    expect(layoutStopped.recorded[1].endUs).toBe(stoppedAt);
    expect(layoutStopped.gaps).toHaveLength(2);
    expect(layoutStopped.gaps[0].startUs).toBe(T0 + 1 * HOUR_US);
    expect(layoutStopped.gaps[0].endUs).toBe(T0 + 1 * HOUR_US + 10 * MIN_US);
    expect(layoutStopped.gaps[1].startUs).toBe(stoppedAt);
    expect(layoutStopped.gaps[1].endUs).toBe(now1);
  });

  it('preserves a stopped run tail without refetching coverage', () => {
    // Coverage fetched at +60 min while recording since T0,
    // stopped at +90 min, now is +120 min -> recorded [T0, +90m), gap [+90m, +120m).
    const items: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: T0,
        runs: [{ start_us: T0, end_us: T0 + 60 * MIN_US, recorded_us: 60 * MIN_US }],
      },
    ];
    const prevFootage: FootageInput = {
      main: { earliest_us: T0, last_end_us: null, recording_since_us: T0, rewrites: 0 },
      sub: null,
    };
    const stoppedFootage: FootageInput = {
      main: {
        earliest_us: T0,
        last_end_us: T0 + 90 * MIN_US,
        recording_since_us: null,
        rewrites: 0,
      },
      sub: null,
    };
    const nowUs = T0 + 120 * MIN_US;
    const view = createTimelineView({
      model: 'moving',
      playheadUs: nowUs,
      spanUs: 2 * HOUR_US,
      widthPx: 600,
      viewEndUs: nowUs,
    });

    const ended = endedRunsFromFootageTransition(prevFootage, stoppedFootage);
    expect(ended).toEqual([
      {
        stream: 'main',
        run: { start_us: T0, end_us: T0 + 90 * MIN_US, recorded_us: 90 * MIN_US },
      },
    ]);

    const prepared = prepareCoverage({
      nowUs,
      items,
      footage: stoppedFootage,
      endedRuns: ended,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layout = buildCoverageLayout(prepared, view);
    expect(layout.recorded).toHaveLength(1);
    expect(layout.recorded[0].startUs).toBe(T0);
    expect(layout.recorded[0].endUs).toBe(T0 + 90 * MIN_US);
    expect(layout.gaps).toHaveLength(1);
    expect(layout.gaps[0]).toMatchObject({
      startUs: T0 + 90 * MIN_US,
      endUs: nowUs,
      label: 'No recording · 30m',
    });

    // Stop and new start between two entries: emits ended [T0, +90m) and grows new [+100m, +120m)
    const restartedFootage: FootageInput = {
      main: {
        earliest_us: T0,
        last_end_us: T0 + 90 * MIN_US,
        recording_since_us: T0 + 100 * MIN_US,
        rewrites: 0,
      },
      sub: null,
    };
    const restartedEnded = endedRunsFromFootageTransition(prevFootage, restartedFootage);
    expect(restartedEnded).toEqual([
      {
        stream: 'main',
        run: { start_us: T0, end_us: T0 + 90 * MIN_US, recorded_us: 90 * MIN_US },
      },
    ]);
    const restartedPrepared = prepareCoverage({
      nowUs,
      items,
      footage: restartedFootage,
      endedRuns: restartedEnded,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const restartedLayout = buildCoverageLayout(restartedPrepared, view);
    expect(restartedLayout.recorded.map((r) => [r.startUs, r.endUs])).toEqual([
      [T0, T0 + 90 * MIN_US],
      [T0 + 100 * MIN_US, nowUs],
    ]);
    expect(restartedLayout.gaps).toHaveLength(1);
    expect(restartedLayout.gaps[0]).toMatchObject({
      startUs: T0 + 90 * MIN_US,
      endUs: T0 + 100 * MIN_US,
      label: 'No recording · 10m',
    });

    // Unchanged entry (still recording or still stopped) returns nothing
    expect(endedRunsFromFootageTransition(prevFootage, prevFootage)).toEqual([]);
    expect(endedRunsFromFootageTransition(stoppedFootage, stoppedFootage)).toEqual([]);
  });

  it('hides gap labels narrower than 120 px and keeps full gap duration when clipped inside a loaded day', () => {
    const nowUs = T0 + 4 * HOUR_US;
    const items: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: T0,
        runs: [
          { start_us: T0, end_us: T0 + 30 * MIN_US, recorded_us: 30 * MIN_US },
          // Gap of 2h 14m from 00:30 to 02:44
          { start_us: T0 + 2 * HOUR_US + 44 * MIN_US, end_us: nowUs, recorded_us: 76 * MIN_US },
        ],
      },
    ];

    const prepared = prepareCoverage({
      nowUs,
      items,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });

    // Narrow 1h view looking at [02:00, 03:00] on 600 px (10 px/min): visible gap is 44m = 440 px >= 120 px
    const viewWide = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 2 * HOUR_US + 30 * MIN_US,
      spanUs: 1 * HOUR_US,
      widthPx: 600,
      viewEndUs: T0 + 3 * HOUR_US,
    });
    const wide = buildCoverageLayout(prepared, viewWide);
    expect(wide.gaps).toHaveLength(1);
    expect(wide.gaps[0].label).toBe('No recording · 2h 14m');
    expect(wide.gaps[0].durationUs).toBe(2 * HOUR_US + 14 * MIN_US);
    expect(wide.gaps[0].showLabel).toBe(true);

    // Narrow visible piece: [02:33, 03:33] -> visible gap is 11m = 110 px < 120 px -> showLabel false
    const viewNarrow = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 3 * HOUR_US,
      spanUs: 1 * HOUR_US,
      widthPx: 600,
      viewEndUs: T0 + 3 * HOUR_US + 33 * MIN_US,
    });
    const narrow = buildCoverageLayout(prepared, viewNarrow);
    expect(narrow.gaps).toHaveLength(1);
    expect(narrow.gaps[0].x2 - narrow.gaps[0].x1).toBeCloseTo(110, 6);
    expect(narrow.gaps[0].label).toBe('No recording · 2h 14m');
    expect(narrow.gaps[0].showLabel).toBe(false);
  });

  it('leaves gaps open at unloaded day edges and merges them once the neighbour loads', () => {
    const tz = 'America/Boise';
    const dayYesterday = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 0, 0, 0, tz);
    const dayToday = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 0, 0, 0, tz);
    const oldestUs = dayToday - 30 * DAY_US;
    const nowUs = dayToday + 6 * HOUR_US;

    // Only today loaded, oldest footage 30 days back, gap 00:00..00:10 today
    const todayItems: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: oldestUs,
        runs: [{ start_us: dayToday + 10 * MIN_US, end_us: nowUs, recorded_us: nowUs - (dayToday + 10 * MIN_US) }],
      },
    ];

    // 1 h view around midnight Dec 13 (width 1200 px -> 20 px/min -> 10 min gap is 200 px wide)
    const viewMidnight = createTimelineView({
      model: 'moving',
      playheadUs: dayToday + 5 * MIN_US,
      spanUs: 1 * HOUR_US,
      widthPx: 1200,
      viewEndUs: dayToday + 30 * MIN_US,
    });

    const preparedOnlyToday = prepareCoverage({
      nowUs,
      items: todayItems,
      loadedDays: new Set(['2026-12-13']),
      timeZone: tz,
    });
    const onlyToday = buildCoverageLayout(preparedOnlyToday, viewMidnight);
    // No gap drawn on unloaded yesterday; today's 00:00..00:10 gap is open on the left and carries no duration
    expect(onlyToday.gaps).toHaveLength(1);
    expect(onlyToday.gaps[0]).toMatchObject({
      startUs: dayToday,
      endUs: dayToday + 10 * MIN_US,
      openStart: true,
      openEnd: false,
      durationUs: null,
      label: 'No recording',
      showLabel: true,
    });
    expect(onlyToday.gaps[0].label).not.toContain('720h');

    // coverageAtTime at 00:05 reports the open 10 min gap; at noon on unloaded yesterday reports loading
    expect(coverageAtTime(preparedOnlyToday, dayToday + 5 * MIN_US)).toEqual({
      kind: 'gap',
      startUs: dayToday,
      endUs: dayToday + 10 * MIN_US,
      openStart: true,
      openEnd: false,
    });
    expect(coverageAtTime(preparedOnlyToday, dayYesterday + 12 * HOUR_US)).toEqual({ kind: 'loading' });

    // A view entirely across unloaded yesterday draws no gaps at all
    const viewUnloadedYesterday = createTimelineView({
      model: 'moving',
      playheadUs: dayYesterday + 12 * HOUR_US,
      spanUs: 4 * HOUR_US,
      widthPx: 800,
      viewEndUs: dayYesterday + 14 * HOUR_US,
    });
    const unloadedLayout = buildCoverageLayout(preparedOnlyToday, viewUnloadedYesterday);
    expect(unloadedLayout.gaps).toEqual([]);
    expect(unloadedLayout.recorded).toEqual([]);

    // Once yesterday loads with footage ending at 23:40 (20 min gap at end of yesterday),
    // the two sides merge into one closed 30 min gap across midnight!
    const bothDaysItems: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: oldestUs,
        runs: [
          {
            start_us: dayYesterday,
            end_us: dayToday - 20 * MIN_US,
            recorded_us: 23 * HOUR_US + 40 * MIN_US,
          },
          {
            start_us: dayToday + 10 * MIN_US,
            end_us: nowUs,
            recorded_us: nowUs - (dayToday + 10 * MIN_US),
          },
        ],
      },
    ];
    const preparedBoth = prepareCoverage({
      nowUs,
      items: bothDaysItems,
      loadedDays: new Set(['2026-12-12', '2026-12-13']),
      timeZone: tz,
    });
    const bothLoaded = buildCoverageLayout(preparedBoth, viewMidnight);
    expect(bothLoaded.gaps).toHaveLength(1);
    expect(bothLoaded.gaps[0]).toMatchObject({
      startUs: dayToday - 20 * MIN_US,
      endUs: dayToday + 10 * MIN_US,
      fullStartUs: dayToday - 20 * MIN_US,
      fullEndUs: dayToday + 10 * MIN_US,
      openStart: false,
      openEnd: false,
      durationUs: 30 * MIN_US,
      label: 'No recording · 30m',
      showLabel: true,
    });
  });

  it('classifies points across loaded days', () => {
    const tz = 'America/Boise';
    const day1 = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 0, 0, 0, tz);
    const day2 = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 0, 0, 0, tz);
    const nowUs = day2 + 6 * HOUR_US;

    const items: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: day1,
        runs: [
          { start_us: day2, end_us: day2 + 2 * HOUR_US, recorded_us: 2 * HOUR_US },
          { start_us: day2 + 3 * HOUR_US, end_us: nowUs, recorded_us: 3 * HOUR_US },
        ],
      },
    ];

    const prepared = prepareCoverage({
      nowUs,
      items,
      loadedDays: new Set(['2026-12-13']),
      timeZone: tz,
    });
    expect(coverageAtTime(prepared, day1 - 1)).toEqual({
      kind: 'before-oldest',
      earliestUs: day1,
    });
    expect(coverageAtTime(prepared, day2 + 1 * HOUR_US)).toEqual({ kind: 'recorded' });
    expect(coverageAtTime(prepared, day2 + 2 * HOUR_US + 30 * MIN_US)).toEqual({
      kind: 'gap',
      startUs: day2 + 2 * HOUR_US,
      endUs: day2 + 3 * HOUR_US,
      openStart: false,
      openEnd: false,
    });
    expect(coverageAtTime(prepared, nowUs + 1)).toEqual({ kind: 'future' });
  });

  it('gives one consistent no-footage answer when there is no coverage, earliest_us, or active recording', () => {
    const nowUs = T0 + 2 * HOUR_US;
    const view = createTimelineView({
      playheadUs: nowUs,
      spanUs: 1 * HOUR_US,
      widthPx: 800,
    });

    const emptyItems: StreamCoverageInput[] = [
      { stream: 'main', earliest_us: null, runs: [] },
      { stream: 'sub', earliest_us: null, runs: [] },
    ];
    const emptyFootage: FootageInput = { main: null, sub: null };

    const prepared = prepareCoverage({
      nowUs,
      items: emptyItems,
      footage: emptyFootage,
      loadedDays: LOADED_DEC13,
      timeZone: UTC,
    });
    const layout = buildCoverageLayout(prepared, view);
    expect(layout.noFootage).toBe(true);
    expect(layout.earliestUs).toBeNull();
    expect(layout.recorded).toEqual([]);
    expect(layout.subOnly).toEqual([]);
    expect(layout.gaps).toEqual([]);
    expect(layout.beforeOldest).toBeNull();
    expect(layout.future).not.toBeNull();

    expect(coverageAtTime(prepared, nowUs - 10 * MIN_US)).toEqual({ kind: 'no-footage' });
    expect(coverageAtTime(prepared, nowUs + 10 * MIN_US)).toEqual({ kind: 'future' });
  });
});

describe('sub-only footage, loaded windows and gaps, worked out in one walk through each list', () => {
  const at = (hhmm: string, day = 13) => Date.parse(`2026-12-${String(day).padStart(2, '0')}T${hhmm}:00Z`) * 1_000;
  const span = (a: string, b: string, aDay = 13, bDay = aDay) => ({ startUs: at(a, aDay), endUs: at(b, bDay) });
  const run = (a: string, b: string, aDay = 13, bDay = aDay) => ({ start_us: at(a, aDay), end_us: at(b, bDay), recorded_us: at(b, bDay) - at(a, aDay) });
  const prepare = (main: ReturnType<typeof run>[], sub: ReturnType<typeof run>[], loaded = LOADED_DEC13, nowDay = 14) =>
    prepareCoverage({
      nowUs: at('23:00', nowDay),
      items: [
        { stream: 'main', earliest_us: at('00:00', 1), runs: main },
        { stream: 'sub', earliest_us: at('00:00', 1), runs: sub },
      ],
      loadedDays: loaded,
      timeZone: UTC,
    });
  const spans = (list: readonly { startUs: number; endUs: number }[]) => list.map((r) => ({ startUs: r.startUs, endUs: r.endUs }));

  it('cuts one sub run around several main runs inside it', () => {
    const p = prepare([run('10:10', '10:15'), run('10:30', '10:40'), run('10:50', '10:51')], [run('10:00', '11:00')]);
    expect(spans(p.subOnly)).toEqual([span('10:00', '10:10'), span('10:15', '10:30'), span('10:40', '10:50'), span('10:51', '11:00')]);
  });

  it('leaves nothing of several sub runs under one main run, and keeps what sticks out past it', () => {
    const p = prepare([run('10:00', '12:00')], [run('09:00', '10:05'), run('10:10', '10:20'), run('10:30', '10:40'), run('11:50', '12:30')]);
    expect(spans(p.subOnly)).toEqual([span('09:00', '10:00'), span('12:00', '12:30')]);
  });

  it('keeps sub runs whole where main runs only touch their edges, and cuts exactly at shared edges', () => {
    const p = prepare(
      [run('09:00', '10:00'), run('10:20', '10:30'), run('11:00', '11:30'), run('12:00', '12:10'), run('12:50', '13:00')],
      [run('10:00', '11:00'), run('12:00', '13:00')],
    );
    expect(spans(p.subOnly)).toEqual([span('10:00', '10:20'), span('10:30', '11:00'), span('12:10', '12:50')]);
  });

  it('splits footage and gaps across loaded days with an unloaded day between them', () => {
    const p = prepare(
      [run('22:00', '02:00', 12, 14), run('03:00', '04:00', 14)],
      [run('22:00', '02:00', 12, 14), run('03:00', '05:00', 14)],
      new Set(['2026-12-12', '2026-12-14']),
    );
    expect(spans(p.loadedWindows)).toEqual([span('00:00', '00:00', 12, 13), span('00:00', '23:00', 14)]);
    expect(spans(p.main)).toEqual([span('22:00', '00:00', 12, 13), span('00:00', '02:00', 14), span('03:00', '04:00', 14)]);
    expect(spans(p.subOnly)).toEqual([span('04:00', '05:00', 14)]);
    expect(p.gaps).toEqual([
      { ...span('00:00', '22:00', 12), openStart: true, openEnd: false },
      { ...span('02:00', '03:00', 14), openStart: false, openEnd: false },
      { ...span('05:00', '23:00', 14), openStart: false, openEnd: false },
    ]);
  });
});

/** The stretches of `p` that touch [fromUs, toUs], ends included: what coverageInRange keeps. */
function touchingRange(p: PreparedCoverage, fromUs: number, toUs: number): PreparedCoverage {
  if (p.noFootage) return p;
  const keep = <T extends { startUs: number; endUs: number }>(list: readonly T[]) =>
    list.filter((x) => x.endUs >= fromUs && x.startUs <= toUs);
  return {
    ...p,
    loadedWindows: keep(p.loadedWindows),
    main: keep(p.main),
    subOnly: keep(p.subOnly),
    any: keep(p.any),
    gaps: keep(p.gaps),
  };
}

/** Checks a history prepared at the input's now against prepareCoverage at later (and one earlier) times of now. */
function expectHistoryAgrees(input: PrepareCoverageInput, what: string): void {
  const history = prepareCoverageHistory(input);
  for (const d of [0, 1, 150_000, MIN_US, HOUR_US, 9 * HOUR_US, DAY_US + 17, -MIN_US]) {
    const nowUs = input.nowUs + d;
    const whole = prepareWhole({ ...input, nowUs });
    expect(coverageAt(history, nowUs), `${what}, now ${d} µs on`).toEqual(whole);
    for (const [a, b] of [
      [nowUs - 5 * MIN_US, nowUs + 5 * MIN_US],
      [nowUs - 3 * HOUR_US, nowUs - 2 * HOUR_US],
      [nowUs - 2 * DAY_US, nowUs - DAY_US],
      [nowUs, nowUs],
    ]) {
      expect(coverageInRange(history, nowUs, a, b), `${what}, now ${d} µs on, from ${a}`).toEqual(touchingRange(whole, a, b));
    }
  }
}

describe('coverage prepared once for every time of now', () => {
  it('gives what prepareCoverage gives for every input prepared above, at later times of now and an earlier one', () => {
    expect(preparedInputs.length).toBeGreaterThanOrEqual(15);
    preparedInputs.forEach((input, i) => expectHistoryAgrees(input, `input ${i}`));
  });

  it('gives what prepareCoverage gives on seeded random coverage', () => {
    let seed = 7;
    const random = () => {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      return seed / 4294967296;
    };
    for (let i = 0; i < 150; i++) {
      const timeZone = random() < 0.5 ? UTC : 'Europe/London';
      const nowUs = T0 + Math.round(random() * DAY_US);
      const from = nowUs - Math.round((0.2 + random() * 4) * DAY_US);
      // Runs of a few seconds to three hours with gaps of up to two hours, some touching, some past now.
      const runs = () => {
        const out: { start_us: number; end_us: number; recorded_us: number }[] = [];
        for (let t = from + Math.round(random() * HOUR_US); t < nowUs + 10 * MIN_US; ) {
          const end = t + Math.max(1, Math.round(random() < 0.2 ? random() * 10 * SEC_US : random() * 3 * HOUR_US));
          if (random() < 0.9) out.push({ start_us: t, end_us: end, recorded_us: Math.round((end - t) * (random() < 0.7 ? 1 : random())) });
          t = end + (random() < 0.25 ? 0 : Math.round(random() * 2 * HOUR_US));
        }
        return out;
      };
      const earliest = random() < 0.15 ? null : from - Math.round(random() * DAY_US);
      const since = () => (random() < 0.4 ? null : nowUs - Math.round(random() * 2 * HOUR_US) + (random() < 0.1 ? 5 * MIN_US : 0));
      const loadedDays = new Set<string>();
      for (let d = -1; d < 6; d++) if (random() < 0.75) loadedDays.add(localDayKeyOf(nowUs - d * DAY_US, timeZone));
      const input: PrepareCoverageInput = {
        items: [
          { stream: 'main', earliest_us: earliest, runs: runs() },
          { stream: 'sub', earliest_us: earliest, runs: runs() },
        ],
        footage:
          random() < 0.2
            ? undefined
            : {
                main: { earliest_us: earliest ?? from, recording_since_us: since(), rewrites: 0 },
                sub: random() < 0.3 ? null : { earliest_us: earliest ?? from, recording_since_us: since(), rewrites: 0 },
              },
        endedRuns:
          random() < 0.3
            ? [{ stream: 'main', run: { start_us: nowUs - HOUR_US, end_us: nowUs - Math.round(random() * HOUR_US), recorded_us: HOUR_US / 2 } }]
            : undefined,
        nowUs,
        loadedDays,
        timeZone,
      };
      expectHistoryAgrees(input, `random input ${i}`);
    }
  });

  it('keeps what now cannot change, and hands out the same stretches for every later now', () => {
    // A fortnight of footage in 20 min runs with 10 min gaps, recording since the last one started.
    const nowUs = T0;
    const runs = [];
    for (let t = nowUs - 14 * DAY_US; t < nowUs - 20 * MIN_US; t += 30 * MIN_US) {
      runs.push({ start_us: t, end_us: t + 20 * MIN_US, recorded_us: 20 * MIN_US });
    }
    const since = runs[runs.length - 1].start_us;
    const loadedDays = new Set(Array.from({ length: 15 }, (_, d) => localDayKeyOf(nowUs - d * DAY_US, UTC)));
    const history = prepareCoverageHistory({
      items: [{ stream: 'main', earliest_us: nowUs - 14 * DAY_US, runs }],
      footage: { main: { earliest_us: nowUs - 14 * DAY_US, recording_since_us: since, rewrites: 0 } },
      nowUs,
      loadedDays,
      timeZone: UTC,
    });
    // Only the newest run and the gap after it can change as now moves on.
    expect(history.cutUs).toBe(since);
    expect(history.settled.main.length).toBe(runs.length - 1);
    const a = coverageAt(history, nowUs + SEC_US);
    const b = coverageAt(history, nowUs + 2 * MIN_US);
    history.settled.main.forEach((run, i) => {
      expect(a.main[i]).toBe(run);
      expect(b.main[i]).toBe(run);
    });
    history.settled.gaps.forEach((gap, i) => expect(b.gaps[i]).toBe(gap));
    // The newest run grows with now, worked out afresh each time.
    expect(a.main.at(-1)).toEqual({ startUs: since, endUs: nowUs + SEC_US, coverageRatio: 1 });
    expect(b.main.at(-1)).toEqual({ startUs: since, endUs: nowUs + 2 * MIN_US, coverageRatio: 1 });
    // A range back in the history gets the very stretches kept there.
    const day = coverageInRange(history, nowUs + 2 * MIN_US, nowUs - 3 * DAY_US, nowUs - 3 * DAY_US + HOUR_US);
    expect(day.main.length).toBe(3);
    for (const run of day.main) expect(history.settled.main).toContain(run);
    expect(coverageInRange(history, nowUs + 5 * MIN_US, nowUs - 3 * DAY_US, nowUs - 3 * DAY_US + HOUR_US).main).toEqual(day.main);
    expect(coverageInRange(history, nowUs + 5 * MIN_US, nowUs - 3 * DAY_US, nowUs - 3 * DAY_US + HOUR_US).main[0]).toBe(day.main[0]);
  });

  it('keeps the main stream\'s oldest footage apart from the oldest on either stream, with or without the footage mirror', () => {
    // Sub footage from 08:00, main from 09:30: Save clip needs the main stream's.
    const sub0 = T0 - 4 * HOUR_US;
    const main0 = T0 - 150 * MIN_US;
    const items: StreamCoverageInput[] = [
      { stream: 'main', earliest_us: main0, runs: [{ start_us: main0, end_us: T0 - HOUR_US, recorded_us: 90 * MIN_US }] },
      { stream: 'sub', earliest_us: sub0, runs: [{ start_us: sub0, end_us: T0 - HOUR_US, recorded_us: 3 * HOUR_US }] },
    ];
    const without = prepareCoverageHistory({ items, footage: null, nowUs: T0, loadedDays: LOADED_DEC13, timeZone: UTC });
    expect(without.earliestUs).toBe(sub0);
    expect(without.mainEarliestUs).toBe(main0);
    // The mirror's entry, when there is one, gives the main stream's oldest.
    const footage: FootageInput = {
      main: { earliest_us: main0 + MIN_US, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: sub0, recording_since_us: null, rewrites: 0 },
    };
    const mirrored = prepareCoverageHistory({ items, footage, nowUs: T0, loadedDays: LOADED_DEC13, timeZone: UTC });
    expect(mirrored.mainEarliestUs).toBe(main0 + MIN_US);
    // Only sub footage: no main oldest.
    const subOnly = prepareCoverageHistory({ items: [items[1]], footage: null, nowUs: T0, loadedDays: LOADED_DEC13, timeZone: UTC });
    expect(subOnly.mainEarliestUs).toBeNull();
  });

  it('prepares a history from one item of 200,000 runs without hitting the call-stack argument limit', () => {
    const count = 200_000;
    const startUs = T0 - count * MIN_US;
    const runs = new Array<{ start_us: number; end_us: number; recorded_us: number }>(count);
    for (let i = 0; i < count; i++) {
      const s = startUs + i * MIN_US;
      runs[i] = { start_us: s, end_us: s + 30 * SEC_US, recorded_us: 30 * SEC_US };
    }
    const nowUs = T0;
    const loadedDays = new Set<string>();
    for (let t = startUs; t <= nowUs; t += DAY_US) loadedDays.add(localDayKeyOf(t, UTC));
    loadedDays.add(localDayKeyOf(nowUs, UTC));

    const history = prepareCoverageHistory({
      items: [{ stream: 'main', earliest_us: null, runs }],
      nowUs,
      loadedDays,
      timeZone: UTC,
    });
    expect(history.earliestUs).toBe(startUs);
    const slice = coverageInRange(history, nowUs, nowUs - 10 * MIN_US, nowUs);
    expect(slice.main).toHaveLength(10);
    expect(slice.main[0]).toEqual({ startUs: nowUs - 10 * MIN_US, endUs: nowUs - 10 * MIN_US + 30 * SEC_US, coverageRatio: 1 });
    expect(slice.main[9]).toEqual({ startUs: nowUs - MIN_US, endUs: nowUs - 30 * SEC_US, coverageRatio: 1 });
  });
});
