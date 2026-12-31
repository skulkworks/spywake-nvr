import { describe, expect, it } from 'vitest';
import type { CoverageSummary, CoverageSummaryQuery } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { coverageInRange, type FootageInput } from '../src/ui/timeline/coverage';
import type { Clock } from '../src/ui/timeline/coverage-loader';
import { overviewRange, panOverview, zoomOverview, type OverviewView } from '../src/ui/timeline/overview';
import { OVERVIEW_CACHED_WINDOWS, OVERVIEW_SETTLE_MS, OverviewCoverage } from '../src/ui/timeline/overview-loader';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

const ZONE = 'Europe/London';
const NOW = Date.parse('2026-12-16T12:00:00Z') * 1_000;
const WIDTH = 1400;
const ids = (n: number) => Array.from({ length: n }, (_, i) => `00000000-0000-4000-8000-${String(i + 1).padStart(12, '0')}`);

class FakeClock implements Clock {
  time = 0;
  private timers: { at: number; run: () => void; id: number }[] = [];
  private issued = 0;
  now() { return this.time; }
  after(ms: number, run: () => void) {
    const id = ++this.issued;
    this.timers.push({ at: this.time + ms, run, id });
    return () => { this.timers = this.timers.filter((t) => t.id !== id); };
  }
  advance(ms: number) {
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
}

type Call = { query: CoverageSummaryQuery; signal: AbortSignal; resolve: (r: Result<CoverageSummary>) => void };

function setup(cameras = 20) {
  const clock = new FakeClock();
  const calls: Call[] = [];
  const loader = new OverviewCoverage({
    timeZone: ZONE,
    maxCameras: 16,
    maxBuckets: 2048,
    clock,
    random: () => 0.5,
    fetchSummary: (query, signal) => new Promise((resolve) => calls.push({ query, signal, resolve })),
  });
  const rows = ids(cameras);
  loader.setCameras(rows);
  let view: OverviewView = { spanUs: DAY_US, endUs: null };
  let now = NOW;
  const show = (next: OverviewView = view, at = now) => {
    view = next;
    now = at;
    const range = overviewRange(view, now);
    loader.setView(range, view.spanUs, WIDTH, now);
  };
  return { clock, calls, loader, rows, show, get view() { return view; }, get now() { return now; } };
}

const ok = (value: CoverageSummary): Result<CoverageSummary> => ({ ok: true, value, headers: new Headers(), status: 200 });

/** The server's reply to a call: one recorded hour on main for every camera, ending `endUs`. */
function answer(call: Call, endUs = NOW - HOUR_US) {
  const cameras = call.query.cameras.split(',');
  call.resolve(ok({
    start_us: call.query.start_us,
    end_us: call.query.end_us,
    resolution_us: call.query.resolution_us,
    items: cameras.flatMap((camera_id) => [
      { camera_id, stream: 'main', earliest_us: NOW - 3 * DAY_US, runs: [{ start_us: endUs - HOUR_US, end_us: endUs, recorded_us: HOUR_US }] },
      { camera_id, stream: 'sub', earliest_us: NOW - 3 * DAY_US, runs: [] },
    ]),
  }));
}

const settle = async () => { await Promise.resolve(); await Promise.resolve(); };

describe('OverviewCoverage', () => {
  it('asks for 20 cameras in two requests, 16 and 4, for the same window, at once', () => {
    const t = setup(20);
    t.show();
    expect(t.calls).toHaveLength(2);
    expect(t.calls.map((c) => c.query.cameras.split(',').length)).toEqual([16, 4]);
    expect(t.calls.map((c) => c.query.cameras).join(',')).toBe(t.rows.join(','));
    expect(new Set(t.calls.map((c) => `${c.query.start_us}-${c.query.end_us}-${c.query.resolution_us}`)).size).toBe(1);
    expect(t.calls[0].query.streams).toBe('main,sub');
    expect(t.calls[0].query.resolution_us).toBe(60 * SEC_US);
    expect(t.loader.requests).toBe(2);
  });

  it('asks nothing for no cameras', () => {
    const t = setup(0);
    t.show();
    expect(t.calls).toHaveLength(0);
  });

  it('builds each row from its group\'s reply, and says where the loaded coverage starts', async () => {
    const t = setup(20);
    t.show();
    expect(t.loader.historyFor(t.rows[0])).toBeNull();
    expect(t.loader.loadedFrom(t.rows[0])).toBeNull();
    let notified = 0;
    t.loader.subscribe(() => notified++);
    answer(t.calls[0]);
    await settle();
    expect(notified).toBe(1);
    const history = t.loader.historyFor(t.rows[0])!;
    const range = overviewRange(t.view, NOW);
    const shown = coverageInRange(history, NOW, range.startUs, range.endUs);
    expect(shown.main).toEqual([{ startUs: NOW - 2 * HOUR_US, endUs: NOW - HOUR_US, coverageRatio: 1 }]);
    expect(t.loader.loadedFrom(t.rows[0])).toBe(t.calls[0].query.start_us);
    // The other group has not answered yet.
    expect(t.loader.historyFor(t.rows[19])).toBeNull();
    answer(t.calls[1]);
    await settle();
    expect(t.loader.historyFor(t.rows[19])).not.toBeNull();
  });

  it('asks nothing while time moves on or the view pans a little, and asks again once it has settled after a long pan', async () => {
    const t = setup(20);
    t.show();
    t.calls.forEach((c) => answer(c));
    await settle();
    t.show(t.view, NOW + 10 * MIN_US);
    t.show(panOverview(t.view, -6 * HOUR_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS * 4);
    expect(t.calls).toHaveLength(2);
    t.show(panOverview(t.view, -20 * HOUR_US, NOW));
    // Not while the pan is still going on.
    t.clock.advance(OVERVIEW_SETTLE_MS - 1);
    t.show(panOverview(t.view, -MIN_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS - 1);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(1);
    expect(t.calls).toHaveLength(4);
    const range = overviewRange(t.view, NOW);
    expect(t.calls[2].query.start_us).toBeLessThanOrEqual(range.startUs);
    expect(t.calls[2].query.end_us).toBeGreaterThanOrEqual(range.endUs);
  });

  it('asks again at a finer resolution when zoomed in, and lets go of a request the view no longer needs', async () => {
    const t = setup(4);
    t.show();
    expect(t.calls).toHaveLength(1);
    t.show({ spanUs: HOUR_US, endUs: null });
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    expect(t.calls[0].signal.aborted).toBe(true);
    expect(t.calls[1].query.resolution_us).toBe(2 * SEC_US);
    // The old reply arriving late changes nothing.
    answer(t.calls[0]);
    await settle();
    expect(t.loader.historyFor(t.rows[0])).toBeNull();
    answer(t.calls[1]);
    await settle();
    expect(t.loader.historyFor(t.rows[0])).not.toBeNull();
  });

  it('lets go of a request the view no longer needs even when a window it holds serves the view, and never shows its reply', async () => {
    const t = setup(4);
    t.show();
    answer(t.calls[0]);
    await settle();
    const a = t.loader.loadedFrom(t.rows[0]);
    // Far into the past (B): a request goes out once the pan settles.
    const home = t.view;
    t.show(panOverview(t.view, -3 * DAY_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    // Back to now before B answers: A's window serves the view, so B is let go of at once.
    t.show(home);
    expect(t.calls[1].signal.aborted).toBe(true);
    t.clock.advance(OVERVIEW_SETTLE_MS * 4);
    expect(t.calls).toHaveLength(2);
    // B's reply arriving anyway is not shown: the rows keep A.
    let notified = 0;
    t.loader.subscribe(() => notified++);
    answer(t.calls[1], NOW - 3 * DAY_US);
    await settle();
    expect(notified).toBe(0);
    expect(t.loader.loadedFrom(t.rows[0])).toBe(a);
    const range = overviewRange(t.view, NOW);
    expect(coverageInRange(t.loader.historyFor(t.rows[0])!, NOW, range.startUs, range.endUs).main).toHaveLength(1);
  });

  it('asks at once only for a group\'s first request: a replacement after a cancel waits for the view to settle', () => {
    const t = setup(4);
    t.show();
    expect(t.calls).toHaveLength(1);
    // The slider dragged from 24 h to 1 h in 16 ms steps while the first reply is still out: every step changes the
    // resolution, so the first request is let go of, and nothing replaces it until the drag stops.
    let view = t.view;
    for (let i = 1; i <= 30; i++) {
      view = zoomOverview(view, DAY_US / 24 ** (i / 30), NOW);
      t.show(view);
      expect(t.calls).toHaveLength(1);
      t.clock.advance(16);
    }
    expect(t.calls[0].signal.aborted).toBe(true);
    expect(t.calls).toHaveLength(1);
    t.clock.advance(OVERVIEW_SETTLE_MS - 16);
    expect(t.calls).toHaveLength(2);
    expect(t.calls[1].query.resolution_us).toBeLessThan(t.calls[0].query.resolution_us);
  });

  it('drops a retry when the view no longer wants the window that failed', async () => {
    const t = setup(4);
    t.show();
    answer(t.calls[0]);
    await settle();
    const home = t.view;
    t.show(panOverview(t.view, -3 * DAY_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    // B fails and waits to be tried again; the view goes back to A, which is held.
    t.calls[1].resolve({ ok: false, kind: 'api', code: 'unavailable', error: { code: 'unavailable', message: 'busy' }, status: 503 });
    await settle();
    t.show(home);
    expect(t.calls).toHaveLength(2);
    expect(t.loader.loadedFrom(t.rows[0])).toBe(t.calls[0].query.start_us);
    // B's retry is dropped: nothing is asked, for B or for A.
    t.clock.advance(20_000);
    expect(t.calls).toHaveLength(2);
  });

  it('lets a dropped retry neither ask nor hurry the window the view moves on to', async () => {
    const t = setup(4);
    t.show();
    answer(t.calls[0]);
    await settle();
    const home = t.view;
    t.show(panOverview(t.view, -3 * DAY_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    // B fails (its retry would be due 250 ms later); 100 ms on, the view goes back to A and then on to C.
    t.calls[1].resolve({ ok: false, kind: 'api', code: 'unavailable', error: { code: 'unavailable', message: 'busy' }, status: 503 });
    await settle();
    t.clock.advance(100);
    t.show(home);
    t.show(panOverview(home, -6 * DAY_US, NOW));
    expect(t.calls).toHaveLength(2);
    // B's retry no longer exists, so C is asked for when the view settles, not when B's wait ends.
    t.clock.advance(OVERVIEW_SETTLE_MS - 1);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(1);
    expect(t.calls).toHaveLength(3);
  });

  it('keeps the wait of a retry for the window following now while time moves on', async () => {
    const t = setup(4);
    t.show();
    const busy = { ok: false as const, kind: 'api' as const, code: 'unavailable' as const, error: { code: 'unavailable' as const, message: 'busy' }, status: 503 };
    t.calls[0].resolve(busy);
    await settle();
    t.clock.advance(250);
    expect(t.calls).toHaveLength(2);
    // The second failure waits 500 ms.
    t.calls[1].resolve(busy);
    await settle();
    // Now ticks on (the window still reaches it): the retry stays, and nothing is asked before it is due.
    t.show(t.view, NOW + 100_000);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(500 - OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(3);
  });

  it('keeps a few recent windows per group, so going back to one asks nothing', async () => {
    const t = setup(4);
    t.show();
    answer(t.calls[0]);
    await settle();
    const home = t.view;
    const a = t.loader.loadedFrom(t.rows[0]);
    // A → B: B is asked for and shown.
    const away = panOverview(t.view, -3 * DAY_US, NOW);
    t.show(away);
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    answer(t.calls[1], NOW - 3 * DAY_US);
    await settle();
    const b = t.loader.loadedFrom(t.rows[0]);
    expect(b).not.toBe(a);
    // B → A → B: both windows are still here; nothing is asked and each is shown at once.
    t.show(home);
    expect(t.loader.loadedFrom(t.rows[0])).toBe(a);
    t.show(away);
    expect(t.loader.loadedFrom(t.rows[0])).toBe(b);
    t.clock.advance(OVERVIEW_SETTLE_MS * 4);
    expect(t.calls).toHaveLength(2);
    // The cache is bounded: after a handful more windows the first one is asked for again.
    for (let i = 1; i <= OVERVIEW_CACHED_WINDOWS; i++) {
      t.show(panOverview(home, -(3 + 3 * i) * DAY_US, NOW));
      t.clock.advance(OVERVIEW_SETTLE_MS);
      answer(t.calls[t.calls.length - 1], NOW - (3 + 3 * i) * DAY_US);
      await settle();
    }
    const before = t.calls.length;
    t.show(home);
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(before + 1);
  });

  it('grows the newest footage from the mirror without asking, and asks a group again when its footage is rewritten', async () => {
    const t = setup(20);
    t.show();
    t.calls.forEach((c) => answer(c, NOW - 30 * MIN_US));
    await settle();
    const recording = (since: number, rewrites = 0): FootageInput => ({ main: { earliest_us: NOW - 3 * DAY_US, recording_since_us: since, rewrites } });
    const footage = new Map(t.rows.map((id) => [id, recording(NOW - 30 * MIN_US)]));
    t.loader.setFootage(footage);
    const later = NOW + 20 * MIN_US;
    const shown = coverageInRange(t.loader.historyFor(t.rows[3])!, later, later - HOUR_US, later);
    expect(shown.main.at(-1)).toMatchObject({ endUs: later });
    expect(t.calls).toHaveLength(2);
    // Camera 18 (second group) has a rewrite: only its group is asked for again, at once.
    t.loader.setFootage(new Map([...footage, [t.rows[17], recording(NOW - 30 * MIN_US, 1)]]));
    expect(t.calls).toHaveLength(3);
    expect(t.calls[2].query.cameras.split(',')).toEqual(t.rows.slice(16));
  });

  it('keeps a run that ended between two mirror entries until a reply asked for after it', async () => {
    const t = setup(1);
    t.show();
    answer(t.calls[0], NOW - 2 * HOUR_US);
    await settle();
    const id = t.rows[0];
    t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 3 * DAY_US, recording_since_us: NOW - 20 * MIN_US, rewrites: 0 } }]]));
    t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 3 * DAY_US, last_end_us: NOW - 5 * MIN_US, rewrites: 0 } }]]));
    const shown = coverageInRange(t.loader.historyFor(id)!, NOW, NOW - HOUR_US, NOW);
    expect(shown.main).toEqual([{ startUs: NOW - 20 * MIN_US, endUs: NOW - 5 * MIN_US, coverageRatio: 1 }]);
  });

  it('keeps a mirrored run that a reply for another interval does not cover (a refresh a week back)', async () => {
    const t = setup(1);
    t.show();
    answer(t.calls[0], NOW - 2 * HOUR_US);
    await settle();
    const id = t.rows[0];
    t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 30 * DAY_US, recording_since_us: NOW - 20 * MIN_US, rewrites: 0 } }]]));
    t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 30 * DAY_US, last_end_us: NOW - 5 * MIN_US, rewrites: 0 } }]]));
    expect(t.loader.retainedFor(id)!.endedRuns).toBe(1);
    // The view pans a week back, and a refresh of that older interval is answered: it replaces every window held.
    t.show(panOverview(t.view, -7 * DAY_US, NOW));
    t.clock.advance(OVERVIEW_SETTLE_MS);
    expect(t.calls).toHaveLength(2);
    answer(t.calls[1], NOW - 7 * DAY_US);
    await settle();
    t.loader.reload();
    expect(t.calls).toHaveLength(3);
    expect(t.calls[2].query.end_us).toBeLessThan(NOW - 5 * MIN_US);
    answer(t.calls[2], NOW - 7 * DAY_US);
    await settle();
    // That reply's interval ends days before the run, so the run stays, and is drawn from the mirror.
    expect(t.loader.retainedFor(id)!.endedRuns).toBe(1);
    const shown = coverageInRange(t.loader.historyFor(id)!, NOW, NOW - HOUR_US, NOW);
    expect(shown.main).toEqual([{ startUs: NOW - 20 * MIN_US, endUs: NOW - 5 * MIN_US, coverageRatio: 1 }]);
  });

  it('keeps history only within the 30 days the sheet can reach, while it follows now through many stops and starts', async () => {
    const t = setup(1);
    t.show();
    answer(t.calls[0], NOW - 2 * HOUR_US);
    await settle();
    const id = t.rows[0];
    // Sixty days following now, the camera stopping and starting four times a day; no reply comes in meanwhile.
    for (let day = 0; day < 60; day++) {
      for (let cycle = 0; cycle < 4; cycle++) {
        const now = NOW + day * DAY_US + cycle * 6 * HOUR_US;
        t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 3 * DAY_US, recording_since_us: now - 3 * HOUR_US, rewrites: 0 } }]]));
        t.loader.setFootage(new Map([[id, { main: { earliest_us: NOW - 3 * DAY_US, last_end_us: now, rewrites: 0 } }]]));
        t.show(t.view, now);
        t.loader.historyFor(id, now);
      }
    }
    expect(t.calls).toHaveLength(1);
    const retained = t.loader.retainedFor(id)!;
    // About 31 days of four runs each, not sixty; and the days of the history likewise.
    expect(retained.endedRuns).toBeLessThanOrEqual(32 * 4);
    expect(retained.endedRuns).toBeGreaterThanOrEqual(30 * 4);
    expect(retained.days).toBeLessThanOrEqual(33);
    // The newest runs, which no reply has, are still drawn.
    const now = NOW + 59 * DAY_US + 18 * HOUR_US;
    const shown = coverageInRange(t.loader.historyFor(id, now)!, now, now - DAY_US, now);
    expect(shown.main.length).toBeGreaterThanOrEqual(4);
    expect(shown.main[shown.main.length - 1].endUs).toBe(now);
  });

  it('marks a group the server refused, keeps the others, and asks again on reload', async () => {
    const t = setup(20);
    t.show();
    t.calls[1].resolve({ ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'gone' } as never, status: 404 });
    answer(t.calls[0]);
    await settle();
    expect([...t.loader.failed]).toEqual(t.rows.slice(16));
    expect(t.loader.historyFor(t.rows[0])).not.toBeNull();
    t.clock.advance(60_000);
    expect(t.calls).toHaveLength(2);
    t.loader.reload();
    expect(t.calls).toHaveLength(4);
  });

  it('tries again after a network failure, waiting longer each time', async () => {
    const t = setup(4);
    t.show();
    t.calls[0].resolve({ ok: false, kind: 'network', message: 'down' });
    await settle();
    expect(t.calls).toHaveLength(1);
    t.clock.advance(400);
    expect(t.calls).toHaveLength(2);
    t.calls[1].resolve({ ok: false, kind: 'network', message: 'down' });
    await settle();
    t.clock.advance(400);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(400);
    expect(t.calls).toHaveLength(3);
    answer(t.calls[2]);
    await settle();
    expect(t.loader.failed.size).toBe(0);
    expect(t.loader.historyFor(t.rows[0])).not.toBeNull();
  });

  it('waits as long as a 429 says before asking again, and reads as retrying until a reply, unavailable once refused', async () => {
    const t = setup(20);
    t.show();
    expect(t.loader.stateOf(t.rows[0])).toBe('loading');
    t.calls[0].resolve({ ok: false, kind: 'api', code: 'rate_limited', error: { code: 'rate_limited', message: 'slow down' }, status: 429, retryAfter: 60 });
    t.calls[1].resolve({ ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'gone' }, status: 404 });
    await settle();
    expect(t.loader.stateOf(t.rows[0])).toBe('retrying');
    expect(t.loader.stateOf(t.rows[19])).toBe('unavailable');
    t.clock.advance(59_000);
    expect(t.calls).toHaveLength(2);
    t.clock.advance(1_000);
    expect(t.calls).toHaveLength(3);
    expect(t.calls[2].query.cameras).toBe(t.calls[0].query.cameras);
    answer(t.calls[2]);
    await settle();
    expect(t.loader.stateOf(t.rows[0])).toBe('loaded');
  });

  it('keeps the server\'s Retry-After for a group across a suspend and reload (a resnapshot), and across a move of the view', async () => {
    const t = setup(4);
    t.show();
    t.calls[0].resolve({ ok: false, kind: 'api', code: 'rate_limited', error: { code: 'rate_limited', message: 'slow down' }, status: 429, retryAfter: 60 });
    await settle();
    t.clock.advance(10_000);
    // A mirror reset: held, then let go once the grants are read. Nothing is asked before the server's 60 s are up.
    t.loader.suspend();
    t.loader.reload();
    expect(t.calls).toHaveLength(1);
    // Nor for a window the view moves on to.
    t.show(panOverview(t.view, -3 * DAY_US, NOW));
    expect(t.calls).toHaveLength(1);
    t.clock.advance(50_000 - 1);
    expect(t.calls).toHaveLength(1);
    t.clock.advance(1);
    expect(t.calls).toHaveLength(2);
    answer(t.calls[1]);
    await settle();
    expect(t.loader.stateOf(t.rows[0])).toBe('loaded');
  });

  it('stops on a 401: the session signs in again and makes a new one', async () => {
    const t = setup(4);
    t.show();
    t.calls[0].resolve({ ok: false, kind: 'api', code: 'unauthenticated', error: {} as never, status: 401 });
    await settle();
    t.clock.advance(60_000);
    t.show(panOverview(t.view, -20 * HOUR_US, NOW));
    t.clock.advance(60_000);
    expect(t.calls).toHaveLength(1);
    expect(t.loader.stopped).toBe(true);
  });

  it('keeps the groups that did not change when the cameras change', async () => {
    const t = setup(20);
    t.show();
    t.calls.forEach((c) => answer(c));
    await settle();
    // A 21st camera joins the second group: only that group is asked for.
    t.loader.setCameras([...t.rows, ...ids(21).slice(20)]);
    expect(t.calls).toHaveLength(3);
    expect(t.calls[2].query.cameras.split(',')).toHaveLength(5);
    expect(t.loader.historyFor(t.rows[0])).not.toBeNull();
  });

  it('asks nothing while suspended for a grants change, then regroups and asks without the camera that lost playback', async () => {
    const t = setup(3);
    t.show();
    expect(t.calls).toHaveLength(1);
    t.loader.suspend();
    expect(t.calls[0].signal.aborted).toBe(true);
    // Pans, a rewrite and retries ask nothing while suspended.
    t.show(panOverview(t.view, -20 * HOUR_US, NOW));
    t.clock.advance(60_000);
    expect(t.calls).toHaveLength(1);
    // The grants come back without the first camera: the rows regroup, and reload asks for the rest only.
    t.loader.setCameras(t.rows.slice(1));
    expect(t.calls).toHaveLength(1);
    t.loader.reload();
    expect(t.calls).toHaveLength(2);
    expect(t.calls[1].query.cameras).toBe(t.rows.slice(1).join(','));
    answer(t.calls[1]);
    await settle();
    expect(t.loader.loadedFrom(t.rows[1])).not.toBeNull();
    expect(t.loader.loadedFrom(t.rows[0])).toBeNull();
  });

  it('asks again without a removed camera: a batch that answered 404 for it, and a reply for the rows before, are let go of', async () => {
    const t = setup(3);
    t.show();
    // The camera is removed while its batch is out: the server answers 404, and the group reads as refused for now.
    t.calls[0].resolve({ ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'gone' } as never, status: 404 });
    await settle();
    expect([...t.loader.failed]).toEqual(t.rows);
    // The catalog drops it: the rest are asked for at once, without it.
    t.loader.setCameras([t.rows[0], t.rows[2]]);
    expect(t.calls).toHaveLength(2);
    expect(t.calls[1].query.cameras).toBe(`${t.rows[0]},${t.rows[2]}`);
    expect(t.loader.failed.size).toBe(0);
    // Another removal while that batch is out: its reply is for rows that have changed, so it is let go of.
    t.loader.setCameras([t.rows[0]]);
    expect(t.calls[1].signal.aborted).toBe(true);
    answer(t.calls[1]);
    await settle();
    expect(t.loader.loadedFrom(t.rows[0])).toBeNull();
    expect(t.calls[2].query.cameras).toBe(t.rows[0]);
    answer(t.calls[2]);
    await settle();
    expect(t.loader.loadedFrom(t.rows[0])).not.toBeNull();
  });

  it('lets go of everything when disposed', () => {
    const t = setup(20);
    t.show();
    t.loader.dispose();
    expect(t.calls.every((c) => c.signal.aborted)).toBe(true);
    t.show(panOverview(t.view, -20 * HOUR_US, NOW));
    t.clock.advance(60_000);
    expect(t.calls).toHaveLength(2);
  });
});
