import { describe, expect, it, vi } from 'vitest';
import type { CoverageSummary, CoverageSummaryQuery, StreamCoverage } from '../src/lib/sw/api';
import { Control, type Result } from '../src/lib/sw/control';
import {
  coverageAtTime,
  coverageInRange,
  prepareCoverageHistory,
  type CoverageSummaryRun,
  type FootageInput,
  type StreamCoverageInput,
} from '../src/ui/timeline/coverage';
import { CameraCoverage, type Clock, type CoverageSummaryFetcher } from '../src/ui/timeline/coverage-loader';
import { localDaySpan } from '../src/ui/timeline/days';
import { localDateTimeToUtcUs, localDayKeyOf } from '../src/ui/timeline/timezone';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const CAM_ID = '00000000-0000-4000-8000-000000000002';
const us = (iso: string): number => Date.parse(iso) * 1_000;

/** A clock that moves only when told; timers run in scheduled order. */
class FakeClock implements Clock {
  time = 0;
  private timers: { at: number; run: () => void; id: number }[] = [];
  private issued = 0;

  now(): number {
    return this.time;
  }

  after(ms: number, run: () => void): () => void {
    const id = ++this.issued;
    this.timers.push({ at: this.time + ms, run, id });
    return () => {
      this.timers = this.timers.filter((timer) => timer.id !== id);
    };
  }

  advance(ms: number): void {
    const end = this.time + ms;
    for (;;) {
      this.timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const next = this.timers[0];
      if (!next || next.at > end) break;
      this.timers.shift();
      this.time = next.at;
      next.run();
    }
    this.time = end;
  }

  get pending(): number {
    return this.timers.length;
  }
}

interface PendingCall {
  readonly query: CoverageSummaryQuery;
  readonly signal: AbortSignal;
  resolve(result: Result<CoverageSummary>): void;
  reject(error: unknown): void;
}

class FakeFetcher {
  readonly calls: PendingCall[] = [];

  readonly fetch: CoverageSummaryFetcher = (query, signal) =>
    new Promise<Result<CoverageSummary>>((resolve, reject) => {
      this.calls.push({ query, signal, resolve, reject });
    });

  resolveOk(
    index: number,
    options: {
      mainRuns?: CoverageSummaryRun[];
      subRuns?: CoverageSummaryRun[];
      mainEarliestUs?: number | null;
      subEarliestUs?: number | null;
      cameraId?: string;
    } = {},
  ): void {
    const call = this.calls[index];
    const camId = options.cameraId ?? CAM_ID;
    const items: StreamCoverage[] = [
      {
        camera_id: camId,
        stream: 'main',
        earliest_us: options.mainEarliestUs ?? null,
        runs: options.mainRuns ?? [],
      },
      {
        camera_id: camId,
        stream: 'sub',
        earliest_us: options.subEarliestUs ?? null,
        runs: options.subRuns ?? [],
      },
    ];
    call.resolve({
      ok: true,
      status: 200,
      headers: new Headers(),
      value: {
        start_us: call.query.start_us,
        end_us: call.query.end_us,
        resolution_us: call.query.resolution_us,
        items,
      },
    });
  }
}

/**
 * The limit for the test that loads 90 days of 1,440 runs on both streams. Each loaded day rebuilds the history of every
 * loaded day, so the work grows with the square of the days and takes about 3.5 s of CPU on a quiet machine, which a busy one
 * stretches past vitest's 5 s default. It checks that the heavy history loads and reads back whole, not how fast, so the limit
 * only has to stay far enough out that a loader that hangs or runs away still fails.
 */
const HEAVY_LOAD_TIMEOUT_MS = 60_000;

async function flush(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

describe('CameraCoverage queries, spans, and resolutions', () => {
  it('asks for today on first setView, and yesterday when the view reaches within one view-width of it', () => {
    const tz = 'America/Boise';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    // Noon on 2026-12-13, 1 h view: only today is needed.
    const nowUs = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 12, 0, 0, tz);
    const noonView = createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 });
    loader.setView(noonView, nowUs);

    expect(loader.status).toEqual({ kind: 'loading' });
    expect(fetcher.calls).toHaveLength(1);
    const dec13 = localDaySpan('2026-12-13', tz);
    expect(fetcher.calls[0].query).toEqual({
      cameras: CAM_ID,
      start_us: dec13.startUs,
      end_us: dec13.endUs,
      resolution_us: 21_093_750,
    });
    expect('streams' in fetcher.calls[0].query).toBe(false);

    // Move near 01:00 so one view-width earlier crosses midnight into yesterday (2026-12-12).
    const nearMidnightPlayhead = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 1, 0, 0, tz);
    const nearMidnightView = createTimelineView({ playheadUs: nearMidnightPlayhead, spanUs: HOUR_US, widthPx: 800 });
    loader.setView(nearMidnightView, nowUs);

    expect(fetcher.calls).toHaveLength(2);
    const dec12 = localDaySpan('2026-12-12', tz);
    expect(fetcher.calls[1].query).toEqual({
      cameras: CAM_ID,
      start_us: dec12.startUs,
      end_us: dec12.endUs,
      resolution_us: 21_093_750,
    });
  });

  it('computes exact resolution_us for 23 h, 24 h, and 25 h days across bucket limits', () => {
    const tz = 'America/Boise';
    const cases = [
      { day: '2026-03-08', hours: 23, with4096: 20_214_844 },
      { day: '2026-12-13', hours: 24, with4096: 21_093_750 },
      { day: '2026-11-01', hours: 25, with4096: 21_972_657 },
    ] as const;

    for (const c of cases) {
      const span = localDaySpan(c.day, tz);
      expect(span.durationUs).toBe(c.hours * HOUR_US);
      const noon = span.startUs + 12 * HOUR_US;
      const view = createTimelineView({ playheadUs: noon, spanUs: HOUR_US, widthPx: 800 });

      for (const [maxBuckets, expectedRes] of [
        [4096, c.with4096],
        [null, 1_000_000],
        [undefined, 1_000_000],
        [100_000, 1_000_000],
      ] as const) {
        const fetcher = new FakeFetcher();
        const loader = new CameraCoverage({
          cameraId: CAM_ID,
          timeZone: tz,
          maxBuckets,
          fetchSummary: fetcher.fetch,
          clock: new FakeClock(),
        });
        loader.setView(view, noon + HOUR_US);
        expect(fetcher.calls).toHaveLength(1);
        expect(fetcher.calls[0].query).toEqual({
          cameras: CAM_ID,
          start_us: span.startUs,
          end_us: span.endUs,
          resolution_us: expectedRes,
        });
      }
    }
  });
});

describe('CameraCoverage concurrency, ordering, and deduplication', () => {
  it('keeps at most two requests in flight, reorders from the newest view, and never duplicates loaded or pending days', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const nowUs = us('2026-12-15T12:00:00Z');
    // 24 h view centered near Dec 12 06:00 -> visible Dec 12 & Dec 11; prefetch Dec 13 & Dec 10.
    const viewA = createTimelineView({
      playheadUs: us('2026-12-12T06:00:00Z'),
      spanUs: 24 * HOUR_US,
      widthPx: 960,
    });
    loader.setView(viewA, nowUs);

    // At most two out: visible Dec 12 first, then Dec 11.
    expect(fetcher.calls).toHaveLength(2);
    expect(fetcher.calls.map((c) => localDayKeyOf(c.query.start_us, tz))).toEqual(['2026-12-12', '2026-12-11']);

    // Calling setView again with the same view starts no duplicate request.
    loader.setView(viewA, nowUs);
    expect(fetcher.calls).toHaveLength(2);

    // Move view to Dec 15 while Dec 12 and Dec 11 are still in flight.
    const viewB = createTimelineView({
      playheadUs: us('2026-12-15T12:00:00Z'),
      spanUs: HOUR_US,
      widthPx: 960,
    });
    loader.setView(viewB, nowUs);
    expect(fetcher.calls).toHaveLength(2);

    // Resolve Dec 12: the freed slot must ask for Dec 15 (the newest view), not Dec 13 or Dec 10.
    fetcher.resolveOk(0, { mainEarliestUs: us('2026-12-01T00:00:00Z') });
    await flush();
    expect(fetcher.calls).toHaveLength(3);
    expect(localDayKeyOf(fetcher.calls[2].query.start_us, tz)).toBe('2026-12-15');

    // Resolve Dec 11 and Dec 15 -> nothing left to load, status becomes idle.
    fetcher.resolveOk(1, { mainEarliestUs: us('2026-12-01T00:00:00Z') });
    fetcher.resolveOk(2, { mainEarliestUs: us('2026-12-01T00:00:00Z') });
    await flush();
    expect(loader.status).toEqual({ kind: 'idle' });

    // Re-calling setView on already-loaded Dec 15 starts nothing.
    loader.setView(viewB, nowUs + MIN_US);
    expect(fetcher.calls).toHaveLength(3);
  });
});

describe('CameraCoverage history assembly and listeners', () => {
  it('matches prepareCoverageHistory directly, joins runs across midnight, and leaves unloaded days between loaded ones unloaded', async () => {
    const tz = 'America/Boise';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const d11 = localDaySpan('2026-12-11', tz);
    const d12 = localDaySpan('2026-12-12', tz);
    const d13 = localDaySpan('2026-12-13', tz);
    const d14 = localDaySpan('2026-12-14', tz);
    const nowUs = d14.startUs + 10 * HOUR_US;
    const earliestUs = d11.startUs;

    // Load Dec 14 first.
    loader.setView(createTimelineView({ playheadUs: d14.startUs + 6 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    const dec14Main: CoverageSummaryRun[] = [
      { start_us: d14.startUs, end_us: d14.startUs + 2 * HOUR_US, recorded_us: 2 * HOUR_US },
      { start_us: d14.startUs + 4 * HOUR_US, end_us: d14.startUs + 6 * HOUR_US, recorded_us: 1 * HOUR_US },
    ];
    const dec14Sub: CoverageSummaryRun[] = [
      { start_us: d14.startUs, end_us: d14.startUs + 6 * HOUR_US, recorded_us: 6 * HOUR_US },
    ];
    fetcher.resolveOk(0, { mainRuns: dec14Main, subRuns: dec14Sub, mainEarliestUs: earliestUs, subEarliestUs: earliestUs });
    await flush();

    // Compare coverageInRange directly against prepareCoverageHistory.
    const expected1 = prepareCoverageHistory({
      items: [
        { stream: 'main', earliest_us: earliestUs, runs: dec14Main },
        { stream: 'sub', earliest_us: earliestUs, runs: dec14Sub },
      ],
      footage: null,
      endedRuns: [],
      nowUs,
      loadedDays: new Set(['2026-12-14']),
      timeZone: tz,
    });
    expect(coverageInRange(loader.history, nowUs, d11.startUs, nowUs)).toEqual(
      coverageInRange(expected1, nowUs, d11.startUs, nowUs),
    );

    // Jump to Dec 13 so a run continues across midnight from Dec 13 into Dec 14.
    loader.setView(createTimelineView({ playheadUs: d13.startUs + 12 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    const dec13Main: CoverageSummaryRun[] = [
      { start_us: d13.startUs + 22 * HOUR_US, end_us: d13.endUs, recorded_us: 90 * MIN_US },
    ];
    const dec13Sub: CoverageSummaryRun[] = [
      { start_us: d13.startUs + 21 * HOUR_US, end_us: d13.endUs, recorded_us: 3 * HOUR_US },
    ];
    fetcher.resolveOk(1, { mainRuns: dec13Main, subRuns: dec13Sub, mainEarliestUs: earliestUs, subEarliestUs: earliestUs });
    await flush();

    // The run crossing midnight Dec 13 -> Dec 14 is joined into one run with summed recorded_us.
    expect(loader.history.data.mainRaw[0]).toEqual({
      start_us: d13.startUs + 22 * HOUR_US,
      end_us: d14.startUs + 2 * HOUR_US,
      recorded_us: 90 * MIN_US + 2 * HOUR_US,
    });
    expect(loader.history.data.subRaw).toEqual([
      {
        start_us: d13.startUs + 21 * HOUR_US,
        end_us: d14.startUs + 6 * HOUR_US,
        recorded_us: 9 * HOUR_US,
      },
    ]);

    // Jump over Dec 12 to load Dec 11, leaving Dec 12 unloaded between two loaded days.
    loader.setView(createTimelineView({ playheadUs: d11.startUs + 12 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    const dec11Main: CoverageSummaryRun[] = [
      { start_us: d11.startUs + 8 * HOUR_US, end_us: d11.startUs + 14 * HOUR_US, recorded_us: 6 * HOUR_US },
    ];
    fetcher.resolveOk(2, { mainRuns: dec11Main, subRuns: [], mainEarliestUs: earliestUs, subEarliestUs: earliestUs });
    await flush();

    expect(loader.history.loadedDays).toEqual(new Set(['2026-12-11', '2026-12-13', '2026-12-14']));
    const prepared = coverageInRange(loader.history, nowUs, d11.startUs, nowUs);
    // Unloaded Dec 12 stays loading, never a gap.
    expect(coverageAtTime(prepared, d12.startUs + 12 * HOUR_US)).toEqual({ kind: 'loading' });

    const expectedAllItems: StreamCoverageInput[] = [
      {
        stream: 'main',
        earliest_us: earliestUs,
        runs: [
          ...dec11Main,
          { start_us: d13.startUs + 22 * HOUR_US, end_us: d14.startUs + 2 * HOUR_US, recorded_us: 90 * MIN_US + 2 * HOUR_US },
          dec14Main[1],
        ],
      },
      {
        stream: 'sub',
        earliest_us: earliestUs,
        runs: [{ start_us: d13.startUs + 21 * HOUR_US, end_us: d14.startUs + 6 * HOUR_US, recorded_us: 9 * HOUR_US }],
      },
    ];
    const expectedAll = prepareCoverageHistory({
      items: expectedAllItems,
      footage: null,
      endedRuns: [],
      nowUs,
      loadedDays: new Set(['2026-12-11', '2026-12-13', '2026-12-14']),
      timeZone: tz,
    });
    expect(prepared).toEqual(coverageInRange(expectedAll, nowUs, d11.startUs, nowUs));
  });

  it('notifies subscribers once per change, never for a no-op setView, and never after unsubscribe or dispose', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const listener = vi.fn();
    const unsubscribe = loader.subscribe(listener);

    const nowUs = us('2026-12-13T12:00:00Z');
    const view = createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 });

    // First setView transitions status idle -> loading: 1 notification.
    loader.setView(view, nowUs);
    expect(listener).toHaveBeenCalledTimes(1);

    // Repeating setView while pending changes nothing: no notification.
    loader.setView(view, nowUs + 5_000_000);
    expect(listener).toHaveBeenCalledTimes(1);

    // Reply updates history and returns status to idle in one notification.
    const prevHistory = loader.history;
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: us('2026-12-13T08:00:00Z'), end_us: nowUs, recorded_us: 4 * HOUR_US }],
      mainEarliestUs: us('2026-12-01T00:00:00Z'),
    });
    await flush();
    expect(listener).toHaveBeenCalledTimes(2);
    expect(loader.history).not.toBe(prevHistory);

    // Moving within the already-loaded day changes neither history nor status: no notification, same history object.
    const loadedHistory = loader.history;
    loader.setView(createTimelineView({ playheadUs: nowUs - 10 * MIN_US, spanUs: HOUR_US, widthPx: 800 }), nowUs + 10_000_000);
    expect(listener).toHaveBeenCalledTimes(2);
    expect(loader.history).toBe(loadedHistory);

    // Unsubscribing stops notifications.
    unsubscribe();
    loader.setView(createTimelineView({ playheadUs: nowUs - DAY_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(listener).toHaveBeenCalledTimes(2);

    // A second listener added before dispose receives nothing on or after dispose.
    const listener2 = vi.fn();
    loader.subscribe(listener2);
    loader.dispose();
    expect(listener2).not.toHaveBeenCalled();

    // Resolving an aborted request or calling methods after dispose does nothing.
    fetcher.resolveOk(1, { mainRuns: [] });
    await flush();
    loader.setView(view, nowUs);
    expect(listener2).not.toHaveBeenCalled();
  });

  it('stops notifying the rest of the round when a listener calls dispose(), and runs nothing afterwards', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const listener2 = vi.fn();
    const listener1 = vi.fn(() => loader.dispose());
    loader.subscribe(listener1);
    loader.subscribe(listener2);

    const nowUs = us('2026-12-13T12:00:00Z');
    const view = createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 });
    loader.setView(view, nowUs);

    expect(listener1).toHaveBeenCalledTimes(1);
    expect(listener2).not.toHaveBeenCalled();
    expect(fetcher.calls).toHaveLength(1);
    expect(fetcher.calls[0].signal.aborted).toBe(true);

    // Nothing runs afterwards: resolving the aborted request or calling methods notifies nobody and starts no request.
    fetcher.resolveOk(0, { mainRuns: [{ start_us: nowUs - HOUR_US, end_us: nowUs, recorded_us: HOUR_US }] });
    await flush();
    loader.setView(createTimelineView({ playheadUs: nowUs - DAY_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    loader.reconnected();
    expect(fetcher.calls).toHaveLength(1);
    expect(listener1).toHaveBeenCalledTimes(1);
    expect(listener2).not.toHaveBeenCalled();
  });

  it('skips a listener unsubscribed by an earlier listener in the same notification round', () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    let unsub2 = () => {};
    const listener1 = vi.fn(() => unsub2());
    const listener2 = vi.fn();
    loader.subscribe(listener1);
    unsub2 = loader.subscribe(listener2);

    const nowUs = us('2026-12-13T12:00:00Z');
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);

    expect(listener1).toHaveBeenCalledTimes(1);
    expect(listener2).not.toHaveBeenCalled();
  });
});

describe('2026 local day spans across clock changes in America/Boise, Europe/London, and UTC', () => {
  const table: readonly {
    zone: string;
    day: string;
    startIso: string;
    endIso: string;
    hours: number;
  }[] = [
    // America/Boise spring forward (2026-03-08) and fall back (2026-11-01)
    { zone: 'America/Boise', day: '2026-03-07', startIso: '2026-03-07T07:00:00Z', endIso: '2026-03-08T07:00:00Z', hours: 24 },
    { zone: 'America/Boise', day: '2026-03-08', startIso: '2026-03-08T07:00:00Z', endIso: '2026-03-09T06:00:00Z', hours: 23 },
    { zone: 'America/Boise', day: '2026-03-09', startIso: '2026-03-09T06:00:00Z', endIso: '2026-03-10T06:00:00Z', hours: 24 },
    { zone: 'America/Boise', day: '2026-10-31', startIso: '2026-10-31T06:00:00Z', endIso: '2026-11-01T06:00:00Z', hours: 24 },
    { zone: 'America/Boise', day: '2026-11-01', startIso: '2026-11-01T06:00:00Z', endIso: '2026-11-02T07:00:00Z', hours: 25 },
    { zone: 'America/Boise', day: '2026-11-02', startIso: '2026-11-02T07:00:00Z', endIso: '2026-11-03T07:00:00Z', hours: 24 },

    // Europe/London spring forward (2026-03-29) and fall back (2026-10-25)
    { zone: 'Europe/London', day: '2026-03-28', startIso: '2026-03-28T00:00:00Z', endIso: '2026-03-29T00:00:00Z', hours: 24 },
    { zone: 'Europe/London', day: '2026-03-29', startIso: '2026-03-29T00:00:00Z', endIso: '2026-03-29T23:00:00Z', hours: 23 },
    { zone: 'Europe/London', day: '2026-03-30', startIso: '2026-03-29T23:00:00Z', endIso: '2026-03-30T23:00:00Z', hours: 24 },
    { zone: 'Europe/London', day: '2026-10-24', startIso: '2026-10-23T23:00:00Z', endIso: '2026-10-24T23:00:00Z', hours: 24 },
    { zone: 'Europe/London', day: '2026-10-25', startIso: '2026-10-24T23:00:00Z', endIso: '2026-10-26T00:00:00Z', hours: 25 },
    { zone: 'Europe/London', day: '2026-10-26', startIso: '2026-10-26T00:00:00Z', endIso: '2026-10-27T00:00:00Z', hours: 24 },

    // UTC across all of those dates (always 24 h)
    { zone: 'UTC', day: '2026-03-08', startIso: '2026-03-08T00:00:00Z', endIso: '2026-03-09T00:00:00Z', hours: 24 },
    { zone: 'UTC', day: '2026-03-29', startIso: '2026-03-29T00:00:00Z', endIso: '2026-03-30T00:00:00Z', hours: 24 },
    { zone: 'UTC', day: '2026-10-25', startIso: '2026-10-25T00:00:00Z', endIso: '2026-10-26T00:00:00Z', hours: 24 },
    { zone: 'UTC', day: '2026-11-01', startIso: '2026-11-01T00:00:00Z', endIso: '2026-11-02T00:00:00Z', hours: 24 },
  ];

  it.each(table)('$zone $day spans $startIso .. $endIso ($hours h)', ({ zone, day, startIso, endIso, hours }) => {
    const span = localDaySpan(day, zone);
    expect(span.startUs).toBe(us(startIso));
    expect(span.endUs).toBe(us(endIso));
    expect(span.durationUs).toBe(hours * HOUR_US);

    // Confirm CameraCoverage sends those exact start_us and end_us values for the day.
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: zone,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });
    const midday = span.startUs + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: midday, spanUs: HOUR_US, widthPx: 800 }), span.endUs);
    expect(fetcher.calls).toHaveLength(1);
    expect(fetcher.calls[0].query.start_us).toBe(us(startIso));
    expect(fetcher.calls[0].query.end_us).toBe(us(endIso));
  });
});

describe('CameraCoverage footage tracking, ended runs, reloads, and midnight', () => {
  it('grows a live run without refetching, ignores duplicate footage, and preserves then drops ended runs', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const t0 = us('2026-12-13T10:00:00Z');
    const now1 = t0 + 1 * HOUR_US;
    const view1 = createTimelineView({ playheadUs: now1, spanUs: 2 * HOUR_US, widthPx: 800 });

    loader.setView(view1, now1);
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: t0, end_us: t0 + 30 * MIN_US, recorded_us: 30 * MIN_US }],
      mainEarliestUs: t0,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    const listener = vi.fn();
    loader.subscribe(listener);

    // Initial footage with active recording since +40 min: no request, history grows to now.
    const activeFootage: FootageInput = {
      main: { earliest_us: t0, last_end_us: t0 + 30 * MIN_US, recording_since_us: t0 + 40 * MIN_US, rewrites: 0 },
      sub: null,
    };
    loader.setFootage(activeFootage);
    expect(fetcher.calls).toHaveLength(1);
    expect(listener).toHaveBeenCalledTimes(1);

    // Passing identical footage (even a new object) changes nothing and notifies nobody.
    const historyAfterActive = loader.history;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: t0 + 30 * MIN_US, recording_since_us: t0 + 40 * MIN_US, rewrites: 0 },
      sub: null,
    });
    expect(listener).toHaveBeenCalledTimes(1);
    expect(loader.history).toBe(historyAfterActive);

    // Advancing now grows the live run with no new request and no rebuild.
    const now2 = now1 + 15 * MIN_US;
    loader.setView(createTimelineView({ playheadUs: now2, spanUs: 2 * HOUR_US, widthPx: 800 }), now2);
    expect(fetcher.calls).toHaveLength(1);
    expect(listener).toHaveBeenCalledTimes(1);
    const grown = coverageInRange(loader.history, now2, t0, now2);
    expect(grown.main.at(-1)).toEqual({ startUs: t0 + 40 * MIN_US, endUs: now2, coverageRatio: 1 });

    // Recording stops at +65 min: ended run is drawn immediately with no reload.
    const stoppedAt = t0 + 65 * MIN_US;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: stoppedAt, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(1);
    expect(listener).toHaveBeenCalledTimes(2);
    const afterStop = coverageInRange(loader.history, now2, t0, now2);
    expect(afterStop.main.at(-1)).toEqual({ startUs: t0 + 40 * MIN_US, endUs: stoppedAt, coverageRatio: 1 });
    expect(loader.history.data.mainRaw).toHaveLength(2);

    // After that day reloads, the ended run is dropped and the reply's run stands alone.
    loader.reconnected();
    expect(fetcher.calls).toHaveLength(2);
    fetcher.resolveOk(1, {
      mainRuns: [
        { start_us: t0, end_us: t0 + 30 * MIN_US, recorded_us: 30 * MIN_US },
        { start_us: t0 + 40 * MIN_US, end_us: stoppedAt, recorded_us: 25 * MIN_US },
      ],
      mainEarliestUs: t0,
    });
    await flush();
    expect(loader.history.data.mainRaw).toEqual([
      { start_us: t0, end_us: t0 + 30 * MIN_US, recorded_us: 30 * MIN_US },
      { start_us: t0 + 40 * MIN_US, end_us: stoppedAt, recorded_us: 25 * MIN_US },
    ]);

    // A stop and restart between two entries emits an ended run and grows the new run without reloading.
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: stoppedAt, recording_since_us: t0 + 70 * MIN_US, rewrites: 0 },
      sub: null,
    });
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: t0 + 80 * MIN_US, recording_since_us: t0 + 85 * MIN_US, rewrites: 0 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(2);
    const now3 = t0 + 95 * MIN_US;
    const afterRestart = coverageInRange(loader.history, now3, t0, now3);
    expect(afterRestart.main.map((r) => [r.startUs, r.endUs])).toEqual([
      [t0, t0 + 30 * MIN_US],
      [t0 + 40 * MIN_US, stoppedAt],
      [t0 + 70 * MIN_US, t0 + 80 * MIN_US],
      [t0 + 85 * MIN_US, now3],
    ]);
  });

  it('passes a later earliest_us on without reloading', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const t0 = us('2026-12-13T08:00:00Z');
    const nowUs = us('2026-12-13T12:00:00Z');
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: t0, end_us: nowUs, recorded_us: 4 * HOUR_US }],
      mainEarliestUs: t0,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(1);
    expect(loader.history.earliestUs).toBe(t0);

    // Retention removes old footage: earliest_us moves later -> no reload, history reflects new earliestUs.
    const laterEarliest = t0 + 2 * HOUR_US;
    loader.setFootage({
      main: { earliest_us: laterEarliest, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(1);
    expect(loader.history.earliestUs).toBe(laterEarliest);
    expect(coverageAtTime(coverageInRange(loader.history, nowUs, t0, nowUs), t0 + HOUR_US)).toEqual({
      kind: 'before-oldest',
      earliestUs: laterEarliest,
    });
  });

  it.each([
    {
      name: 'main rewrites increased',
      trigger: (loader: CameraCoverage, base: FootageInput) =>
        loader.setFootage({ ...base, main: { ...base.main!, rewrites: 1 } }),
    },
    {
      name: 'sub rewrites increased',
      trigger: (loader: CameraCoverage, base: FootageInput) =>
        loader.setFootage({ ...base, sub: { ...base.sub!, rewrites: 1 } }),
    },
    {
      name: 'recording_since_us moved without an ended run',
      trigger: (loader: CameraCoverage, base: FootageInput) =>
        loader.setFootage({
          ...base,
          main: { ...base.main!, recording_since_us: base.main!.recording_since_us! + 10 * MIN_US },
        }),
    },
    {
      name: 'sub went from present to null',
      trigger: (loader: CameraCoverage, base: FootageInput) => loader.setFootage({ ...base, sub: null }),
    },
    {
      name: 'whole footage entry went from present to null',
      trigger: (loader: CameraCoverage) => loader.setFootage(null),
    },
    {
      name: 'reconnected() called',
      trigger: (loader: CameraCoverage) => loader.reconnected(),
    },
  ])('reloads every loaded day nearest the view first while keeping old data shown ($name)', async ({ trigger }) => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const d11 = localDaySpan('2026-12-11', tz);
    const d12 = localDaySpan('2026-12-12', tz);
    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    const baseFootage: FootageInput = {
      main: { earliest_us: d11.startUs, last_end_us: d13.startUs + 8 * HOUR_US, recording_since_us: d13.startUs + 9 * HOUR_US, rewrites: 0 },
      sub: { earliest_us: d11.startUs, last_end_us: d13.startUs + 8 * HOUR_US, recording_since_us: null, rewrites: 0 },
    };
    loader.setFootage(baseFootage);

    // Load Dec 11, Dec 13, then Dec 12 (view ends up on Dec 12 at 06:00, closer to Dec 11 than Dec 13).
    loader.setView(createTimelineView({ playheadUs: d11.startUs + 12 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [{ start_us: d11.startUs + 1 * HOUR_US, end_us: d11.startUs + 2 * HOUR_US, recorded_us: HOUR_US }], mainEarliestUs: d11.startUs });
    await flush();

    loader.setView(createTimelineView({ playheadUs: d13.startUs + 10 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(1, { mainRuns: [{ start_us: d13.startUs + 1 * HOUR_US, end_us: d13.startUs + 2 * HOUR_US, recorded_us: HOUR_US }], mainEarliestUs: d11.startUs });
    await flush();

    loader.setView(createTimelineView({ playheadUs: d12.startUs + 6 * HOUR_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(2, { mainRuns: [{ start_us: d12.startUs + 1 * HOUR_US, end_us: d12.startUs + 2 * HOUR_US, recorded_us: HOUR_US }], mainEarliestUs: d11.startUs });
    await flush();

    expect(loader.status).toEqual({ kind: 'idle' });
    expect(fetcher.calls).toHaveLength(3);

    // Trigger reload: old data remains in history (all 3 days still loaded, no loading flash).
    trigger(loader, baseFootage);
    expect(loader.status).toEqual({ kind: 'loading' });
    expect(loader.history.loadedDays).toEqual(new Set(['2026-12-11', '2026-12-12', '2026-12-13']));
    expect(coverageAtTime(coverageInRange(loader.history, nowUs, d12.startUs, d12.endUs), d12.startUs + 90 * MIN_US)).toEqual({
      kind: 'recorded',
    });

    // At most 2 out: visible Dec 12 first, then closer Dec 11; Dec 13 waits for a slot.
    expect(fetcher.calls).toHaveLength(5);
    expect(fetcher.calls.slice(3).map((c) => localDayKeyOf(c.query.start_us, tz))).toEqual(['2026-12-12', '2026-12-11']);

    // Resolve Dec 12 with updated runs -> Dec 13 starts immediately.
    fetcher.resolveOk(3, {
      mainRuns: [{ start_us: d12.startUs + 4 * HOUR_US, end_us: d12.startUs + 5 * HOUR_US, recorded_us: HOUR_US }],
      mainEarliestUs: d11.startUs,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(6);
    expect(localDayKeyOf(fetcher.calls[5].query.start_us, tz)).toBe('2026-12-13');
    // Dec 12 updated while Dec 11 still shows old data until its reply lands.
    expect(coverageAtTime(coverageInRange(loader.history, nowUs, d12.startUs, d12.endUs), d12.startUs + 4 * HOUR_US + 30 * MIN_US)).toEqual({
      kind: 'recorded',
    });
    expect(coverageAtTime(coverageInRange(loader.history, nowUs, d11.startUs, d11.endUs), d11.startUs + 90 * MIN_US)).toEqual({
      kind: 'recorded',
    });

    fetcher.resolveOk(4, { mainRuns: [], mainEarliestUs: d11.startUs });
    fetcher.resolveOk(5, { mainRuns: [], mainEarliestUs: d11.startUs });
    await flush();
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(fetcher.calls).toHaveLength(6);
  });

  it('reloads when a stream goes from null to present, including after an explicit null footage entry', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setFootage(null);
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], subRuns: [] });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    // main appears (null -> present) -> reloads Dec 13.
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(2);
    fetcher.resolveOk(1, { mainRuns: [{ start_us: d13.startUs, end_us: nowUs, recorded_us: 12 * HOUR_US }], mainEarliestUs: d13.startUs });
    await flush();

    // sub appears (null -> present) -> reloads Dec 13.
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
    });
    expect(fetcher.calls).toHaveLength(3);
  });

  it('coalesces multiple reload triggers during an active reload into one extra request per day after it returns', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: d13.startUs, end_us: d13.startUs + 2 * HOUR_US, recorded_us: 2 * HOUR_US }],
      mainEarliestUs: d13.startUs,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    // Trigger 1 starts reload request #1.
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 1 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(2);

    // Triggers 2 and 3 arrive while request #1 is in flight: must not start another request yet.
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 2 },
      sub: null,
    });
    loader.setFootage({
      main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 3 },
      sub: null,
    });
    expect(fetcher.calls).toHaveLength(2);
    expect(fetcher.calls[1].signal.aborted).toBe(false);

    // When request #1 returns with stale data, it is ignored and exactly one fresh reload goes out.
    fetcher.resolveOk(1, {
      mainRuns: [{ start_us: d13.startUs + 5 * HOUR_US, end_us: d13.startUs + 6 * HOUR_US, recorded_us: HOUR_US }],
      mainEarliestUs: d13.startUs,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(3);
    // Old data stayed in history while superseded reply was ignored.
    expect(loader.history.data.mainRaw).toEqual([
      { start_us: d13.startUs, end_us: d13.startUs + 2 * HOUR_US, recorded_us: 2 * HOUR_US },
    ]);

    // Resolving the one follow-up reload applies the new data and goes idle (no further requests).
    fetcher.resolveOk(2, {
      mainRuns: [{ start_us: d13.startUs + 7 * HOUR_US, end_us: d13.startUs + 9 * HOUR_US, recorded_us: 2 * HOUR_US }],
      mainEarliestUs: d13.startUs,
    });
    await flush();
    expect(fetcher.calls).toHaveLength(3);
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(loader.history.data.mainRaw).toEqual([
      { start_us: d13.startUs + 7 * HOUR_US, end_us: d13.startUs + 9 * HOUR_US, recorded_us: 2 * HOUR_US },
    ]);
  });

  it('loads the new local day after midnight while keeping yesterday loaded', async () => {
    const tz = 'America/Boise';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const beforeMidnight = localDateTimeToUtcUs({ year: 2026, month: 12, day: 13 }, 23, 55, 0, tz);
    loader.setView(createTimelineView({ playheadUs: beforeMidnight, spanUs: HOUR_US, widthPx: 800 }), beforeMidnight);
    expect(fetcher.calls).toHaveLength(1);
    expect(localDayKeyOf(fetcher.calls[0].query.start_us, tz)).toBe('2026-12-13');
    fetcher.resolveOk(0, { mainEarliestUs: beforeMidnight - 2 * DAY_US });
    await flush();

    // Advance clock past midnight into 2026-12-14.
    const afterMidnight = localDateTimeToUtcUs({ year: 2026, month: 12, day: 14 }, 0, 5, 0, tz);
    loader.setView(createTimelineView({ playheadUs: afterMidnight, spanUs: HOUR_US, widthPx: 800 }), afterMidnight);
    expect(fetcher.calls).toHaveLength(2);
    expect(localDayKeyOf(fetcher.calls[1].query.start_us, tz)).toBe('2026-12-14');
    fetcher.resolveOk(1, { mainEarliestUs: beforeMidnight - 2 * DAY_US });
    await flush();

    expect(loader.history.loadedDays).toEqual(new Set(['2026-12-13', '2026-12-14']));
  });

  it('bounds ended runs on a flapping camera by reloading that day once more than 64 wait on it', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const t0 = d13.startUs + 1 * HOUR_US;
    const totalEntries = 20_000;
    const nowUs = t0 + (totalEntries + 10) * SEC_US;

    // Initial footage recording since t0, and today loaded with no runs yet.
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: null, recording_since_us: t0, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], mainEarliestUs: t0 });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    let lastReplyRunCount = 0;
    let lastRepliedEndUs = t0;
    let lastRepliedRecordedUs = 0;
    let maxKeptWhileIdle = 0;
    let maxKeptWhileInFlight = 0;
    let arrivedWhileOut = 0;
    let inFlightIdx: number | null = null;

    // 20,000 stop-and-start transitions 1 second apart (500 ms recorded, 500 ms gap each).
    for (let i = 0; i < totalEntries; i++) {
      const runEndUs = t0 + i * SEC_US + 500_000;
      const nextStartUs = t0 + (i + 1) * SEC_US;
      loader.setFootage({
        main: { earliest_us: t0, last_end_us: runEndUs, recording_since_us: nextStartUs, rewrites: 0 },
        sub: null,
      });

      const currentKept = loader.history.data.mainRaw.length - lastReplyRunCount;
      if (inFlightIdx === null && fetcher.calls.length > 1 + Math.floor(i / 65)) {
        // Reload just started on the 65th waiting ended run.
        inFlightIdx = fetcher.calls.length - 1;
        arrivedWhileOut = 0;
      } else if (inFlightIdx !== null) {
        arrivedWhileOut++;
      }

      if (inFlightIdx !== null) {
        // On the first reload, hold it out for 3 extra entries to confirm no duplicate request is started.
        const holdForThree = inFlightIdx === 1 && arrivedWhileOut < 3;
        const keptBeforeReply = currentKept;
        if (keptBeforeReply > maxKeptWhileInFlight) maxKeptWhileInFlight = keptBeforeReply;
        expect(keptBeforeReply).toBeLessThanOrEqual(65 + arrivedWhileOut);
        expect(fetcher.calls).toHaveLength(inFlightIdx + 1);

        if (!holdForThree) {
          // Answer as GET /coverage does at 21 s resolution: 500 ms gaps are joined into one run.
          const replyEndUs = holdForThree ? lastRepliedEndUs : t0 + (i - arrivedWhileOut) * SEC_US + 500_000;
          const runsCovered = i - arrivedWhileOut + 1;
          lastRepliedEndUs = replyEndUs;
          lastRepliedRecordedUs = runsCovered * 500_000;
          fetcher.resolveOk(inFlightIdx, {
            mainRuns: [{ start_us: t0, end_us: lastRepliedEndUs, recorded_us: lastRepliedRecordedUs }],
            mainEarliestUs: t0,
          });
          lastReplyRunCount = 1;
          inFlightIdx = null;
          await flush();
        }
      } else {
        if (currentKept > maxKeptWhileIdle) maxKeptWhileIdle = currentKept;
      }
    }

    // 1 initial load + floor(20_000 / 65) = 307 reloads = 308 requests total.
    expect(fetcher.calls).toHaveLength(1 + Math.floor(totalEntries / 65));
    expect(maxKeptWhileIdle).toBe(64);
    expect(maxKeptWhileInFlight).toBe(68);
    expect(loader.history.data.mainRaw.length - lastReplyRunCount).toBe(totalEntries % 65);
    expect(loader.status).toEqual({ kind: 'idle' });

    // Drawn history covers from t0 all the way to the newest active run at nowUs.
    const prepared = coverageInRange(loader.history, nowUs, t0, nowUs);
    expect(prepared.main[0].startUs).toBe(t0);
    expect(prepared.main.at(-1)?.endUs).toBe(nowUs);
    expect(coverageAtTime(prepared, t0 + 100_000)).toEqual({ kind: 'recorded' });
    expect(coverageAtTime(prepared, t0 + (totalEntries - 1) * SEC_US + 100_000)).toEqual({ kind: 'recorded' });
  });

  it('does not issue a second ended-run reload while the first is waiting on a retry timer', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
      random: () => 0.5,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const t0 = d13.startUs + HOUR_US;
    const nowUs = t0 + 200 * SEC_US;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: null, recording_since_us: t0, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], mainEarliestUs: t0 });
    await flush();

    // 65 stops trigger one reload; fail it with 503 so it sits on a retry timer.
    for (let i = 0; i < 65; i++) {
      loader.setFootage({
        main: { earliest_us: t0, last_end_us: t0 + i * SEC_US + 500_000, recording_since_us: t0 + (i + 1) * SEC_US, rewrites: 0 },
        sub: null,
      });
    }
    expect(fetcher.calls).toHaveLength(2);
    fetcher.calls[1].resolve({ ok: false, kind: 'api', code: 'unavailable', error: { code: 'unavailable', message: 'busy' }, status: 503 });
    await flush();
    expect(clock.pending).toBe(1);

    // More stops arriving while waiting to retry must not start another request or arm a second timer.
    for (let i = 65; i < 70; i++) {
      loader.setFootage({
        main: { earliest_us: t0, last_end_us: t0 + i * SEC_US + 500_000, recording_since_us: t0 + (i + 1) * SEC_US, rewrites: 0 },
        sub: null,
      });
    }
    expect(fetcher.calls).toHaveLength(2);
    expect(clock.pending).toBe(1);

    // Once the retry fires and succeeds, all 70 ended runs are dropped.
    clock.advance(187.5);
    expect(fetcher.calls).toHaveLength(3);
    fetcher.resolveOk(2, {
      mainRuns: [{ start_us: t0, end_us: t0 + 69 * SEC_US + 500_000, recorded_us: 70 * 500_000 }],
      mainEarliestUs: t0,
    });
    await flush();
    expect(loader.history.data.mainRaw).toHaveLength(1);
    expect(loader.status).toEqual({ kind: 'idle' });
  });

  it('tracks ended runs on sub and drops them after reload', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const t0 = us('2026-12-13T10:00:00Z');
    const nowUs = t0 + 2 * HOUR_US;
    loader.setFootage({
      main: null,
      sub: { earliest_us: t0, last_end_us: null, recording_since_us: t0, rewrites: 0 },
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: 2 * HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], subRuns: [], subEarliestUs: t0 });
    await flush();

    // Sub stops at +30 min: drawn as sub-only without refetching.
    const stoppedAt = t0 + 30 * MIN_US;
    loader.setFootage({
      main: null,
      sub: { earliest_us: t0, last_end_us: stoppedAt, recording_since_us: null, rewrites: 0 },
    });
    expect(fetcher.calls).toHaveLength(1);
    const beforeReload = coverageInRange(loader.history, nowUs, t0, nowUs);
    expect(beforeReload.subOnly).toEqual([{ startUs: t0, endUs: stoppedAt, coverageRatio: 1 }]);
    expect(loader.history.data.subRaw).toEqual([{ start_us: t0, end_us: stoppedAt, recorded_us: 30 * MIN_US }]);

    // After reload, the ended run is dropped and the reply's sub run stands alone.
    loader.reconnected();
    fetcher.resolveOk(1, {
      mainRuns: [],
      subRuns: [{ start_us: t0, end_us: stoppedAt, recorded_us: 30 * MIN_US }],
      subEarliestUs: t0,
    });
    await flush();
    expect(loader.history.data.subRaw).toEqual([{ start_us: t0, end_us: stoppedAt, recorded_us: 30 * MIN_US }]);
    expect(coverageInRange(loader.history, nowUs, t0, nowUs).subOnly).toEqual([
      { startUs: t0, endUs: stoppedAt, coverageRatio: 1 },
    ]);
  });

  it.each([
    { stream: 'main' as const, kind: 'neither entry recording (later last_end_us)', prevEnd: 10 * MIN_US, nextEnd: 20 * MIN_US, nextSince: null },
    { stream: 'sub' as const, kind: 'neither entry recording (later last_end_us)', prevEnd: 10 * MIN_US, nextEnd: 20 * MIN_US, nextSince: null },
    { stream: 'main' as const, kind: 'neither entry recording (null to value)', prevEnd: null, nextEnd: 20 * MIN_US, nextSince: null },
    { stream: 'sub' as const, kind: 'neither entry recording (null to value)', prevEnd: null, nextEnd: 20 * MIN_US, nextSince: null },
    { stream: 'main' as const, kind: 'started, stopped, and started again while previously idle', prevEnd: 10 * MIN_US, nextEnd: 20 * MIN_US, nextSince: 25 * MIN_US },
    { stream: 'sub' as const, kind: 'started, stopped, and started again while previously idle', prevEnd: 10 * MIN_US, nextEnd: 20 * MIN_US, nextSince: 25 * MIN_US },
  ])('reloads when $stream last_end_us moves with no ended run ($kind)', async ({ stream, prevEnd, nextEnd, nextSince }) => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const t0 = us('2026-12-13T10:00:00Z');
    const nowUs = t0 + HOUR_US;
    const makeEntry = (lastEndOffset: number | null, sinceOffset: number | null): FootageInput => ({
      main: stream === 'main'
        ? { earliest_us: t0, last_end_us: lastEndOffset === null ? null : t0 + lastEndOffset, recording_since_us: sinceOffset === null ? null : t0 + sinceOffset, rewrites: 0 }
        : null,
      sub: stream === 'sub'
        ? { earliest_us: t0, last_end_us: lastEndOffset === null ? null : t0 + lastEndOffset, recording_since_us: sinceOffset === null ? null : t0 + sinceOffset, rewrites: 0 }
        : null,
    });

    loader.setFootage(makeEntry(prevEnd, null));
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], subRuns: [], mainEarliestUs: stream === 'main' ? t0 : null, subEarliestUs: stream === 'sub' ? t0 : null });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    // Unexplained last_end_us advance must trigger a reload of loaded days.
    loader.setFootage(makeEntry(nextEnd, nextSince));
    expect(fetcher.calls).toHaveLength(2);
    expect(loader.status).toEqual({ kind: 'loading' });
  });

  it('does not reload on an ordinary stop whose last_end_us advance is explained by an ended run', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const t0 = us('2026-12-13T10:00:00Z');
    const nowUs = t0 + HOUR_US;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: null, recording_since_us: t0, rewrites: 0 },
      sub: { earliest_us: t0, last_end_us: t0 + 5 * MIN_US, recording_since_us: t0 + 10 * MIN_US, rewrites: 0 },
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [], subRuns: [], mainEarliestUs: t0, subEarliestUs: t0 });
    await flush();
    expect(fetcher.calls).toHaveLength(1);

    // Both streams stop cleanly: last_end_us moves null -> value on main and later on sub, both explained by ended runs.
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: t0 + 30 * MIN_US, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: t0, last_end_us: t0 + 30 * MIN_US, recording_since_us: null, rewrites: 0 },
    });
    expect(fetcher.calls).toHaveLength(1);
    expect(loader.status).toEqual({ kind: 'idle' });
  });

  it('keeps an ended run that arrived while its day first request was in flight after the older reply lands', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const t0 = us('2026-12-13T10:00:00Z');
    const nowUs = t0 + HOUR_US;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: null, recording_since_us: t0, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: 2 * HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    // Recording stops at +45 min while the initial request for today is still in flight.
    const stoppedAt = t0 + 45 * MIN_US;
    loader.setFootage({
      main: { earliest_us: t0, last_end_us: stoppedAt, recording_since_us: null, rewrites: 0 },
      sub: null,
    });

    // The older in-flight reply lands with coverage only up to +30 min: the ended run must keep the bar drawn to +45 min.
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: t0, end_us: t0 + 30 * MIN_US, recorded_us: 30 * MIN_US }],
      mainEarliestUs: t0,
    });
    await flush();

    const afterOlderReply = coverageInRange(loader.history, nowUs, t0, nowUs);
    expect(afterOlderReply.main).toEqual([{ startUs: t0, endUs: stoppedAt, coverageRatio: 1 }]);
    expect(loader.history.data.mainRaw).toHaveLength(2);

    // A later reload (started after the stop) drops the ended run cleanly.
    loader.reconnected();
    fetcher.resolveOk(1, {
      mainRuns: [{ start_us: t0, end_us: stoppedAt, recorded_us: 45 * MIN_US }],
      mainEarliestUs: t0,
    });
    await flush();
    expect(loader.history.data.mainRaw).toEqual([{ start_us: t0, end_us: stoppedAt, recorded_us: 45 * MIN_US }]);
  });
});

describe('CameraCoverage failure handling, backoff, late replies, and disposal', () => {
  it('retries network and server failures with doubling jittered backoff, resets on any success, and loads other days meanwhile', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    // Fixed random = 0.5 -> multiplier 0.5 + 0.5 * 0.5 = 0.75.
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
      random: () => 0.5,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    // Five consecutive failures (mixing 500, network Result, and rejected promise):
    // caps 250, 500, 1000, 2000, 4000 -> * 0.75 = 187.5, 375, 750, 1500, 3000 ms.
    const expectedDelays = [187.5, 375, 750, 1500, 3000];
    const observedDelays: number[] = [];

    for (let i = 0; i < expectedDelays.length; i++) {
      const idx = fetcher.calls.length - 1;
      const before = clock.now();
      if (i === 0) {
        fetcher.calls[idx].resolve({
          ok: false,
          kind: 'api',
          code: 'unavailable',
          error: { code: 'unavailable', message: 'Server busy' },
          status: 503,
        });
      } else if (i === 1) {
        fetcher.calls[idx].resolve({ ok: false, kind: 'network', message: 'offline' });
      } else if (i === 2) {
        fetcher.calls[idx].reject(new Error('socket reset'));
      } else {
        fetcher.calls[idx].resolve({
          ok: false,
          kind: 'api',
          code: 'unavailable',
          error: { code: 'unavailable', message: 'Server error' },
          status: 500,
        });
      }
      await flush();

      expect(loader.status).toEqual({ kind: 'loading' });
      expect(clock.pending).toBe(1);

      // Not retried before the scheduled delay expires.
      const delay = expectedDelays[i];
      clock.advance(delay - 0.5);
      expect(fetcher.calls).toHaveLength(idx + 1);

      clock.advance(0.5);
      expect(fetcher.calls).toHaveLength(idx + 2);
      observedDelays.push(clock.now() - before);
    }
    expect(observedDelays).toEqual(expectedDelays);

    // Two more failures verify the 10 s cap (8000 * 0.75 = 6000, 10000 * 0.75 = 7500, then stays 7500).
    fetcher.calls[5].resolve({ ok: false, kind: 'network', message: 'offline' });
    await flush();
    clock.advance(6000);
    expect(fetcher.calls).toHaveLength(7);

    fetcher.calls[6].resolve({ ok: false, kind: 'network', message: 'offline' });
    await flush();
    clock.advance(7500);
    expect(fetcher.calls).toHaveLength(8);

    // Fail Dec 13 once more (timer armed for 7500 ms), then pan to include Dec 12 so Dec 12 loads meanwhile!
    fetcher.calls[7].resolve({ ok: false, kind: 'network', message: 'offline' });
    await flush();
    expect(clock.pending).toBe(1);

    const viewBoth = createTimelineView({ playheadUs: d13.startUs + 1 * HOUR_US, spanUs: HOUR_US, widthPx: 800 });
    loader.setView(viewBoth, nowUs);
    expect(fetcher.calls).toHaveLength(9);
    expect(localDayKeyOf(fetcher.calls[8].query.start_us, tz)).toBe('2026-12-12');

    // Dec 12 succeeds while Dec 13 is still waiting -> resets backoff!
    fetcher.resolveOk(8, { mainRuns: [], mainEarliestUs: d13.startUs - 5 * DAY_US });
    await flush();
    expect(loader.history.loadedDays.has('2026-12-12')).toBe(true);

    // Dec 13's existing timer fires, then fails again -> new delay starts back at 187.5 ms (250 * 0.75).
    clock.advance(7500);
    expect(fetcher.calls).toHaveLength(10);
    expect(localDayKeyOf(fetcher.calls[9].query.start_us, tz)).toBe('2026-12-13');

    fetcher.calls[9].resolve({ ok: false, kind: 'network', message: 'offline' });
    await flush();
    clock.advance(187);
    expect(fetcher.calls).toHaveLength(10);
    clock.advance(0.5);
    expect(fetcher.calls).toHaveLength(11);

    fetcher.resolveOk(10, { mainRuns: [], mainEarliestUs: d13.startUs - 5 * DAY_US });
    await flush();
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(clock.pending).toBe(0);
  });

  it.each([
    { status: 404, code: 'not_found' as const, reason: 'not_found' as const },
    { status: 401, code: 'unauthenticated' as const, reason: 'unauthenticated' as const },
  ])('stops completely on HTTP $status, aborts in-flight calls, cancels timers, and preserves history', async ({ status, code, reason }) => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
      random: () => 0.5,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;

    // Load Dec 13 first so history has real data.
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: d13.startUs + HOUR_US, end_us: d13.startUs + 2 * HOUR_US, recorded_us: HOUR_US }],
      mainEarliestUs: d13.startUs - 10 * DAY_US,
    });
    await flush();
    const historyBeforeStop = loader.history;

    // Start two more days (Dec 12 and Dec 11), plus fail Dec 10 into a retry timer? Let's put Dec 11 and Dec 10 in flight.
    loader.setView(createTimelineView({ playheadUs: d13.startUs - DAY_US, spanUs: 24 * HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(3);

    const listener = vi.fn();
    loader.subscribe(listener);

    // Call 1 returns 404 or 401 -> stops loader, aborts call 2, keeps history unchanged.
    fetcher.calls[1].resolve({
      ok: false,
      kind: 'api',
      code,
      error: { code, message: 'stopped' },
      status,
    });
    await flush();

    expect(loader.status).toEqual({ kind: 'stopped', reason });
    expect(loader.history).toBe(historyBeforeStop);
    expect(fetcher.calls[2].signal.aborted).toBe(true);
    expect(clock.pending).toBe(0);
    expect(listener).toHaveBeenCalledTimes(1);

    // Further calls do nothing and start no requests.
    loader.setView(createTimelineView({ playheadUs: d13.startUs - 3 * DAY_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    loader.setFootage({ main: { earliest_us: d13.startUs, last_end_us: nowUs, recording_since_us: null, rewrites: 5 }, sub: null });
    loader.reconnected();
    expect(fetcher.calls).toHaveLength(3);
    expect(loader.history).toBe(historyBeforeStop);
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it('marks a 422 day failed without retrying until reconnected() or a footage reload', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setFootage({
      main: { earliest_us: d13.startUs - 5 * DAY_US, last_end_us: nowUs, recording_since_us: null, rewrites: 0 },
      sub: null,
    });
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    fetcher.calls[0].resolve({
      ok: false,
      kind: 'api',
      code: 'invalid_value',
      error: { code: 'invalid_value', message: 'Bad interval' },
      status: 422,
    });
    await flush();

    expect(loader.failedDays).toEqual(new Set(['2026-12-13']));
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(clock.pending).toBe(0);

    // Repeated setView does not retry the 422 day.
    loader.setView(createTimelineView({ playheadUs: nowUs - 10 * MIN_US, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    // reconnected() clears failedDays and tries it again.
    loader.reconnected();
    expect(loader.failedDays.size).toBe(0);
    expect(fetcher.calls).toHaveLength(2);

    // Fail it with 422 again, then verify a footage reload trigger (rewrites++) also retries it.
    fetcher.calls[1].resolve({
      ok: false,
      kind: 'api',
      code: 'invalid_value',
      error: { code: 'invalid_value', message: 'Bad interval' },
      status: 422,
    });
    await flush();
    expect(loader.failedDays).toEqual(new Set(['2026-12-13']));

    loader.setFootage({
      main: { earliest_us: d13.startUs - 5 * DAY_US, last_end_us: nowUs, recording_since_us: null, rewrites: 1 },
      sub: null,
    });
    expect(loader.failedDays.size).toBe(0);
    expect(fetcher.calls).toHaveLength(3);

    fetcher.resolveOk(2, { mainRuns: [], mainEarliestUs: d13.startUs - 5 * DAY_US });
    await flush();
    expect(loader.history.loadedDays).toEqual(new Set(['2026-12-13']));
  });

  it.each([400, 403, 409, 410, 413])('marks non-retryable HTTP %i in failedDays without retrying until reconnected()', async (status) => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    fetcher.calls[0].resolve({
      ok: false,
      kind: 'api',
      code: 'malformed',
      error: { code: 'malformed', message: `HTTP ${status}` },
      status,
    });
    await flush();

    expect(loader.failedDays).toEqual(new Set(['2026-12-13']));
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(clock.pending).toBe(0);

    loader.reconnected();
    expect(loader.failedDays.size).toBe(0);
    expect(fetcher.calls).toHaveLength(2);
  });

  it('retries 408 and 429 with backoff and uses Retry-After on 429 as a lower bound', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
      random: () => 0.5,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);

    // 408 retries with normal first backoff (250 * 0.75 = 187.5 ms).
    fetcher.calls[0].resolve({
      ok: false,
      kind: 'api',
      code: 'unavailable',
      error: { code: 'unavailable', message: 'timeout' },
      status: 408,
    });
    await flush();
    expect(loader.status).toEqual({ kind: 'loading' });
    expect(loader.failedDays.size).toBe(0);
    clock.advance(187);
    expect(fetcher.calls).toHaveLength(1);
    clock.advance(0.5);
    expect(fetcher.calls).toHaveLength(2);

    // 429 with Retry-After: 3 (3000 ms > second backoff 375 ms) waits the full 3000 ms.
    fetcher.calls[1].resolve({
      ok: false,
      kind: 'api',
      code: 'rate_limited',
      error: { code: 'rate_limited', message: 'slow down' },
      status: 429,
      retryAfter: 3,
    });
    await flush();
    clock.advance(2_999);
    expect(fetcher.calls).toHaveLength(2);
    clock.advance(1);
    expect(fetcher.calls).toHaveLength(3);

    // 429 with Retry-After: 0 (0 ms < third backoff 750 ms) still waits the 750 ms backoff.
    fetcher.calls[2].resolve({
      ok: false,
      kind: 'api',
      code: 'rate_limited',
      error: { code: 'rate_limited', message: 'slow down' },
      status: 429,
      retryAfter: 0,
    });
    await flush();
    clock.advance(749);
    expect(fetcher.calls).toHaveLength(3);
    clock.advance(1);
    expect(fetcher.calls).toHaveLength(4);
  });

  it('keeps existing loaded data when a reload gets HTTP 422 and marks the day failed', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    const run: CoverageSummaryRun = { start_us: d13.startUs + HOUR_US, end_us: d13.startUs + 3 * HOUR_US, recorded_us: 2 * HOUR_US };
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(0, { mainRuns: [run], mainEarliestUs: d13.startUs });
    await flush();
    const historyBeforeReload = loader.history;

    loader.reconnected();
    expect(fetcher.calls).toHaveLength(2);
    fetcher.calls[1].resolve({
      ok: false,
      kind: 'api',
      code: 'invalid_value',
      error: { code: 'invalid_value', message: 'bad query' },
      status: 422,
    });
    await flush();

    expect(loader.failedDays).toEqual(new Set(['2026-12-13']));
    expect(loader.status).toEqual({ kind: 'idle' });
    expect(clock.pending).toBe(0);
    expect(loader.history).toBe(historyBeforeReload);
    expect(loader.history.data.mainRaw).toEqual([run]);
  });

  it('ignores late replies after a replaced request and after dispose, and dispose aborts and cancels every timer', async () => {
    const tz = 'UTC';
    const clock = new FakeClock();
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock,
      random: () => 0.5,
    });

    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;

    // Initial request #0 for Dec 13 is in flight, then replaced by reconnected().
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(1);

    loader.reconnected();
    expect(fetcher.calls[0].signal.aborted).toBe(true);
    expect(fetcher.calls).toHaveLength(2);

    // Replacement #1 resolves with the true run.
    const realRun: CoverageSummaryRun = { start_us: d13.startUs + 2 * HOUR_US, end_us: d13.startUs + 4 * HOUR_US, recorded_us: 2 * HOUR_US };
    fetcher.resolveOk(1, { mainRuns: [realRun], mainEarliestUs: d13.startUs - 5 * DAY_US });
    await flush();
    const historyAfterReplacement = loader.history;
    expect(historyAfterReplacement.data.mainRaw).toEqual([realRun]);

    const listener = vi.fn();
    loader.subscribe(listener);

    // Replaced request #0 resolves late with stale data: ignored, history and listeners unchanged.
    fetcher.resolveOk(0, {
      mainRuns: [{ start_us: d13.startUs, end_us: d13.startUs + HOUR_US, recorded_us: HOUR_US }],
      mainEarliestUs: d13.startUs - 5 * DAY_US,
    });
    await flush();
    expect(loader.history).toBe(historyAfterReplacement);
    expect(listener).not.toHaveBeenCalled();

    // Put one day in flight (Dec 11) and one day on a retry timer (Dec 12), then dispose().
    loader.setView(createTimelineView({ playheadUs: d13.startUs - 12 * HOUR_US, spanUs: 24 * HOUR_US, widthPx: 800 }), nowUs);
    expect(fetcher.calls).toHaveLength(4); // call 2 = Dec 12, call 3 = Dec 11
    fetcher.calls[2].resolve({ ok: false, kind: 'network', message: 'offline' });
    await flush();
    expect(clock.pending).toBe(1);

    const historyBeforeDispose = loader.history;
    listener.mockClear();
    loader.dispose();

    expect(fetcher.calls[3].signal.aborted).toBe(true);
    expect(clock.pending).toBe(0);

    // Late reply after dispose changes nothing and notifies nobody.
    fetcher.resolveOk(3, { mainRuns: [{ start_us: d13.startUs - 2 * DAY_US, end_us: d13.startUs - 2 * DAY_US + HOUR_US, recorded_us: HOUR_US }] });
    await flush();
    expect(loader.history).toBe(historyBeforeDispose);
    expect(listener).not.toHaveBeenCalled();
  });
});

describe('CameraCoverage 90-day eviction bound', () => {
  it('keeps at most 90 loaded days, dropping the farthest from the playhead and never today or a visible day', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const todaySpan = localDaySpan('2026-12-13', tz);
    const nowUs = todaySpan.startUs + 12 * HOUR_US;
    const earliestUs = todaySpan.startUs - 120 * DAY_US;

    // Load 90 days: today (offset 0) back to offset 89.
    for (let offset = 0; offset < 90; offset++) {
      const playhead = todaySpan.startUs - offset * DAY_US + 12 * HOUR_US;
      loader.setView(createTimelineView({ playheadUs: playhead, spanUs: HOUR_US, widthPx: 800 }), nowUs);
      const callIdx = fetcher.calls.length - 1;
      fetcher.resolveOk(callIdx, { mainEarliestUs: earliestUs });
      await flush();
    }
    expect(loader.history.loadedDays.size).toBe(90);

    const todayKey = localDayKeyOf(nowUs, tz);
    const offset1Key = localDayKeyOf(todaySpan.startUs - 1 * DAY_US + 12 * HOUR_US, tz);
    const offset89Key = localDayKeyOf(todaySpan.startUs - 89 * DAY_US + 12 * HOUR_US, tz);
    const offset90Key = localDayKeyOf(todaySpan.startUs - 90 * DAY_US + 12 * HOUR_US, tz);

    // Now jump to offset 90 (90 days in the past!):
    // Today (offset 0) is farthest from playhead (90 days away), but today MUST NOT be dropped!
    // The next farthest unprotected day is offset 1 (89 days away) -> offset 1 must be dropped!
    const playhead90 = todaySpan.startUs - 90 * DAY_US + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: playhead90, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(fetcher.calls.length - 1, { mainEarliestUs: earliestUs });
    await flush();

    expect(loader.history.loadedDays.size).toBe(90);
    expect(loader.history.loadedDays.has(todayKey)).toBe(true);
    expect(loader.history.loadedDays.has(offset90Key)).toBe(true);
    expect(loader.history.loadedDays.has(offset89Key)).toBe(true);
    expect(loader.history.loadedDays.has(offset1Key)).toBe(false);

    // Returning to offset 1 reloads it; with playhead now at offset 1, offset 90 is farthest and is dropped.
    const playhead1 = todaySpan.startUs - 1 * DAY_US + 12 * HOUR_US;
    loader.setView(createTimelineView({ playheadUs: playhead1, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(fetcher.calls.length - 1, { mainEarliestUs: earliestUs });
    await flush();

    expect(loader.history.loadedDays.size).toBe(90);
    expect(loader.history.loadedDays.has(todayKey)).toBe(true);
    expect(loader.history.loadedDays.has(offset1Key)).toBe(true);
    expect(loader.history.loadedDays.has(offset90Key)).toBe(false);
  });

  it('aborts an in-flight reload when its day is evicted, frees its slot, and ignores a late reply without notifying', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const todaySpan = localDaySpan('2026-12-13', tz);
    const nowUs = todaySpan.startUs + 12 * HOUR_US;
    const earliestUs = todaySpan.startUs - 120 * DAY_US;
    const keyOfOffset = (offset: number) => localDayKeyOf(todaySpan.startUs - offset * DAY_US + 12 * HOUR_US, tz);

    // 1. Load days -1 down to -90 (90 days, ending with view on day -90).
    for (let offset = 1; offset <= 90; offset++) {
      const playhead = todaySpan.startUs - offset * DAY_US + 12 * HOUR_US;
      loader.setView(createTimelineView({ playheadUs: playhead, spanUs: HOUR_US, widthPx: 800 }), nowUs);
      fetcher.resolveOk(fetcher.calls.length - 1, { mainEarliestUs: earliestUs });
      await flush();
    }
    expect(loader.history.loadedDays.size).toBe(90);
    expect(fetcher.calls).toHaveLength(90);

    // 2. reconnected() starts reloads for -90 (visible) and -89 (nearest).
    loader.reconnected();
    expect(fetcher.calls).toHaveLength(92);
    expect(localDayKeyOf(fetcher.calls[90].query.start_us, tz)).toBe(keyOfOffset(90));
    expect(localDayKeyOf(fetcher.calls[91].query.start_us, tz)).toBe(keyOfOffset(89));

    // 3. Move view to today and resolve -89 so today's first load takes the freed slot while -90's reload stays out.
    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    fetcher.resolveOk(91, { mainEarliestUs: earliestUs });
    await flush();
    expect(fetcher.calls).toHaveLength(93);
    expect(localDayKeyOf(fetcher.calls[92].query.start_us, tz)).toBe(keyOfOffset(0));

    // 4. Today's reply makes 91 days -> -90 is evicted, its in-flight reload is aborted, and its slot is freed immediately.
    fetcher.resolveOk(92, { mainEarliestUs: earliestUs });
    await flush();
    expect(loader.history.loadedDays.size).toBe(90);
    expect(loader.history.loadedDays.has(keyOfOffset(0))).toBe(true);
    expect(loader.history.loadedDays.has(keyOfOffset(90))).toBe(false);
    expect(fetcher.calls[90].signal.aborted).toBe(true);
    // Both slots are now free to carry on reloading the remaining days nearest today (-1 and -2).
    expect(fetcher.calls).toHaveLength(95);
    expect(fetcher.calls.slice(93).map((c) => localDayKeyOf(c.query.start_us, tz))).toEqual([keyOfOffset(1), keyOfOffset(2)]);

    // 5. Late reply for evicted -90's reload keeps -90 evicted, leaves history untouched, and notifies nobody.
    const historyBeforeLateReply = loader.history;
    const listener = vi.fn();
    loader.subscribe(listener);
    fetcher.resolveOk(90, {
      mainRuns: [{ start_us: todaySpan.startUs - 90 * DAY_US + HOUR_US, end_us: todaySpan.startUs - 90 * DAY_US + 2 * HOUR_US, recorded_us: HOUR_US }],
      mainEarliestUs: earliestUs,
    });
    await flush();
    expect(loader.history.loadedDays.has(keyOfOffset(90))).toBe(false);
    expect(loader.history).toBe(historyBeforeLateReply);
    expect(listener).not.toHaveBeenCalled();
  });

  it('never drops a visible day when the moving-model playhead is outside the view and makes the visible days farthest', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const todaySpan = localDaySpan('2026-12-13', tz);
    const nowUs = todaySpan.startUs + 12 * HOUR_US;
    const earliestUs = todaySpan.startUs - 120 * DAY_US;
    const keyOfOffset = (offset: number) => localDayKeyOf(todaySpan.startUs - offset * DAY_US + 12 * HOUR_US, tz);

    // Load 90 days (offsets 0..89).
    for (let offset = 0; offset < 90; offset++) {
      const playhead = todaySpan.startUs - offset * DAY_US + 12 * HOUR_US;
      loader.setView(createTimelineView({ playheadUs: playhead, spanUs: HOUR_US, widthPx: 800 }), nowUs);
      fetcher.resolveOk(fetcher.calls.length - 1, { mainEarliestUs: earliestUs });
      await flush();
    }

    // Moving-model 24 h view straddling midnight between offset 90 and offset 89 while the playhead stays at today (offset 0).
    // Offsets 90 and 89 are farthest from the playhead (90 and 89 days away), but both are visible so offset 88 must be evicted instead!
    const midnight90to89 = todaySpan.startUs - 89 * DAY_US;
    const viewStraddling = createTimelineView({
      model: 'moving',
      playheadUs: nowUs,
      spanUs: 24 * HOUR_US,
      widthPx: 800,
      viewEndUs: midnight90to89 + 12 * HOUR_US,
    });
    loader.setView(viewStraddling, nowUs);
    const key90 = keyOfOffset(90);
    const key89 = keyOfOffset(89);
    const key88 = keyOfOffset(88);
    const idx90 = fetcher.calls.findIndex((c) => localDayKeyOf(c.query.start_us, tz) === key90);
    expect(idx90).toBeGreaterThanOrEqual(0);
    fetcher.resolveOk(idx90, { mainEarliestUs: earliestUs });
    await flush();

    expect(loader.history.loadedDays.size).toBe(90);
    expect(loader.history.loadedDays.has(key90)).toBe(true);
    expect(loader.history.loadedDays.has(key89)).toBe(true);
    expect(loader.history.loadedDays.has(key88)).toBe(false);
    expect(loader.history.loadedDays.has('2026-12-13')).toBe(true);
  });

  it('wires directly to Control.coverageSummary with no adapter', async () => {
    const tz = 'UTC';
    const d13 = localDaySpan('2026-12-13', tz);
    const nowUs = d13.startUs + 12 * HOUR_US;
    const send = vi.fn<typeof fetch>().mockResolvedValue(
      Response.json({
        start_us: d13.startUs,
        end_us: d13.endUs,
        resolution_us: 21_093_750,
        items: [
          {
            camera_id: CAM_ID,
            stream: 'main',
            earliest_us: d13.startUs,
            runs: [{ start_us: d13.startUs + HOUR_US, end_us: d13.startUs + 2 * HOUR_US, recorded_us: HOUR_US }],
          },
          { camera_id: CAM_ID, stream: 'sub', earliest_us: null, runs: [] },
        ],
      }),
    );
    const control = new Control('https://127.0.0.1', send);
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: control.coverageSummary.bind(control),
      clock: new FakeClock(),
    });

    loader.setView(createTimelineView({ playheadUs: nowUs, spanUs: HOUR_US, widthPx: 800 }), nowUs);
    await flush();
    await flush();

    expect(loader.status).toEqual({ kind: 'idle' });
    expect(loader.history.loadedDays).toEqual(new Set(['2026-12-13']));
    expect(send).toHaveBeenCalledTimes(1);
    expect(send.mock.calls[0][1]?.signal).toBeInstanceOf(AbortSignal);
  });

  it('loads 90 days one after another with 1,440 runs per day on both streams without crashing', async () => {
    const tz = 'UTC';
    const fetcher = new FakeFetcher();
    const loader = new CameraCoverage({
      cameraId: CAM_ID,
      timeZone: tz,
      maxBuckets: 4096,
      fetchSummary: fetcher.fetch,
      clock: new FakeClock(),
    });

    const todaySpan = localDaySpan('2026-12-13', tz);
    const nowUs = todaySpan.startUs + 12 * HOUR_US;
    const earliestUs = todaySpan.startUs - 95 * DAY_US;

    const minuteRunsForDay = (dayStartUs: number): CoverageSummaryRun[] => {
      const runs = new Array<CoverageSummaryRun>(1_440);
      for (let m = 0; m < 1_440; m++) {
        const s = dayStartUs + m * MIN_US;
        runs[m] = { start_us: s, end_us: s + 30 * SEC_US, recorded_us: 30 * SEC_US };
      }
      return runs;
    };

    let lastDayStartUs = 0;
    for (let offset = 0; offset < 90; offset++) {
      const dayStartUs = todaySpan.startUs - offset * DAY_US;
      lastDayStartUs = dayStartUs;
      const playhead = dayStartUs + 12 * HOUR_US;
      loader.setView(createTimelineView({ playheadUs: playhead, spanUs: HOUR_US, widthPx: 800 }), nowUs);
      const callIdx = fetcher.calls.length - 1;
      const runs = minuteRunsForDay(dayStartUs);
      fetcher.resolveOk(callIdx, {
        mainRuns: runs,
        subRuns: runs,
        mainEarliestUs: earliestUs,
        subEarliestUs: earliestUs,
      });
      await flush();
    }

    expect(loader.status).toEqual({ kind: 'idle' });
    expect(loader.history.loadedDays.size).toBe(90);
    const lastDaySlice = coverageInRange(loader.history, nowUs, lastDayStartUs, lastDayStartUs + DAY_US - 1);
    expect(lastDaySlice.main).toHaveLength(1_440);
    expect(lastDaySlice.main[0]).toEqual({ startUs: lastDayStartUs, endUs: lastDayStartUs + 30 * SEC_US, coverageRatio: 1 });
    expect(lastDaySlice.main[1_439]).toEqual({
      startUs: lastDayStartUs + 1_439 * MIN_US,
      endUs: lastDayStartUs + 1_439 * MIN_US + 30 * SEC_US,
      coverageRatio: 1,
    });
  }, HEAVY_LOAD_TIMEOUT_MS);
});
