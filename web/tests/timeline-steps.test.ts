import { describe, expect, it } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery, Page_for_Range, PageQuery, RangeQuery } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import type { TimelineEvent } from '../src/ui/timeline/events';
import type { JumpResult } from '../src/ui/timeline/jumps';
import { MAX_QUEUED_STEPS, PICK_LEAD_US, StepOrigin, StepQueue, stepBreak, stepEvent, stepFromUs } from '../src/ui/timeline/steps';

// [ and ] asked of the server: never the days the track happens to have loaded.

const S = 1_000_000;
const DAY = 86_400 * S;
const NOW = 100 * DAY;

const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });
const failed: Result<never> = { ok: false, kind: 'network', message: 'down' };

function incident(id: string, startUs: number, endUs: number | null, kind: 'object' | 'motion' | 'left_object' | 'object_removed' | 'camera' = 'object'): IncidentItem {
  return {
    id, camera_id: 'cam', kind, start_us: startUs, end_us: endUs, activity_start_us: startUs, activity_end_us: endUs ?? startUs,
    track_ids: [], classes: kind === 'object' ? [1] : [], zone_ids: [], snapshot: null, motion_peak: null, detector_ran: true,
  } as unknown as IncidentItem;
}

/**
 * GET /incidents as the incident store answers it (query.rs): an incident still running after start_us (`end_us >
 * start_us`, or none) and begun before end_us (`start_us < end_us`, so one starting exactly at end_us is left out),
 * kinds, order by start, limit, a position cursor.
 */
function incidentServer(items: readonly IncidentItem[], calls: IncidentsQuery[] = []) {
  return async (query: IncidentsQuery): Promise<Result<IncidentPage>> => {
    calls.push(query);
    const kinds = query.kinds ? query.kinds.split(',') : ['object', 'motion'];
    const matching = items
      .filter((item) => kinds.includes(item.kind))
      .filter((item) => query.start_us == null || (item.end_us ?? Infinity) > query.start_us)
      .filter((item) => query.end_us == null || item.start_us < query.end_us)
      .sort((a, b) => (query.order === 'asc' ? a.start_us - b.start_us : b.start_us - a.start_us));
    const from = query.cursor ? Number(query.cursor) : 0;
    const limit = query.limit ?? 50;
    const page = matching.slice(from, from + limit);
    return ok({ items: page, next_cursor: from + limit < matching.length ? String(from + limit) : null } as IncidentPage);
  };
}

const toEvent = (item: IncidentItem): TimelineEvent => ({
  id: item.id, startUs: item.start_us, endUs: item.end_us ?? NOW,
  classes: item.kind === 'motion' ? ['motion'] : item.kind === 'object' ? ['person'] : ['left_object'],
  ...(item.end_us == null ? { active: true } : {}),
});

const context = (items: readonly IncidentItem[], extra: Partial<{ includeMotion: boolean; calls: IncidentsQuery[] }> = {}) => ({
  cameraId: 'cam', includeMotion: extra.includeMotion ?? false, bounds: { earliestUs: 0, nowUs: NOW },
  fetch: incidentServer(items, extra.calls), toEvent,
});

describe('[ and ] over the server’s events', () => {
  // Days apart, as the track would hold only the day around its view.
  const old = incident('old', 10 * DAY, 10 * DAY + 30 * S);
  const middle = incident('middle', 50 * DAY, 50 * DAY + 30 * S);
  const recent = incident('recent', 99 * DAY, 99 * DAY + 30 * S);

  it('finds the event before, days back, from live and from a time', async () => {
    expect((await stepEvent(-1, NOW, context([old, middle, recent])))?.targetEvent?.id).toBe('recent');
    expect((await stepEvent(-1, 99 * DAY - S, context([old, middle, recent])))?.targetEvent?.id).toBe('middle');
    expect((await stepEvent(-1, 50 * DAY - S, context([old, middle, recent])))?.targetEvent?.id).toBe('old');
  });

  it('finds the event after, days ahead, and goes live only when there is none', async () => {
    expect((await stepEvent(1, 10 * DAY, context([old, middle, recent])))?.targetEvent?.id).toBe('middle');
    expect((await stepEvent(1, 50 * DAY, context([old, middle, recent])))?.targetEvent?.id).toBe('recent');
    const past = await stepEvent(1, 99 * DAY, context([old, middle, recent]));
    expect(past).toMatchObject({ goLive: true });
  });

  it('never takes the selected event for the next one when its picture began on the key frame before it', async () => {
    // middle picked: its picture began half a second early. ] from the playhead alone would pick middle again.
    const playhead = 50 * DAY - S / 2;
    expect((await stepEvent(1, playhead, context([old, middle, recent])))?.targetEvent?.id).toBe('middle');
    const from = stepFromUs(1, playhead, 50 * DAY);
    expect(from).toBe(50 * DAY);
    expect((await stepEvent(1, from, context([old, middle, recent])))?.targetEvent?.id).toBe('recent');
    // Only just before the selected event's start, only for ], and only with one selected: elsewhere the playhead.
    expect(stepFromUs(1, 50 * DAY - PICK_LEAD_US - 1, 50 * DAY)).toBe(50 * DAY - PICK_LEAD_US - 1);
    expect(stepFromUs(1, 50 * DAY + S, 50 * DAY)).toBe(50 * DAY + S);
    expect(stepFromUs(-1, playhead, 50 * DAY)).toBe(playhead);
    expect(stepFromUs(1, playhead, null)).toBe(playhead);
  });

  it('] after a seek of its own starts from the playhead, even just before the selected event', async () => {
    // Picked at 100 s, then sought back to 98.5 s by the person: the event at 99 s is the next one.
    const at = (s: number) => 50 * DAY + s * S;
    const items = [incident('ninety-nine', at(99), at(110)), incident('hundred', at(100), at(130)), recent];
    const origin = new StepOrigin();
    origin.picked(at(100));
    // Just picked, its picture begun on the key frame before it: ] starts from its start.
    expect(origin.from(1, at(99.5))).toBe(at(100));
    origin.moved();
    expect(origin.from(1, at(98.5))).toBe(at(98.5));
    expect((await stepEvent(1, origin.from(1, at(98.5)), context(items)))?.targetEvent?.id).toBe('ninety-nine');
    // A step's own playback counts as a pick's.
    origin.picked(at(99));
    expect(origin.from(1, at(98.8))).toBe(at(99));
  });

  it('[ at an exact start, with an earlier event still running, opens that earlier event', async () => {
    const at = (s: number) => 50 * DAY + s * S;
    // 98 s still running when 100 s begins; one more long before.
    const items = [old, incident('ninety-eight', at(98), at(120)), incident('hundred', at(100), at(130))];
    expect((await stepEvent(-1, at(100), context(items)))?.targetEvent?.id).toBe('ninety-eight');
    // An active one (no end yet) the same.
    const active = [old, incident('ninety-eight', at(98), null), incident('hundred', at(100), null)];
    expect((await stepEvent(-1, at(100), context(active)))?.targetEvent?.id).toBe('ninety-eight');
  });

  it('starts an event again when [ comes more than 3 s into it, and goes to the one before within 3 s', async () => {
    expect((await stepEvent(-1, 50 * DAY + 10 * S, context([old, middle])))?.targetEvent?.id).toBe('middle');
    expect((await stepEvent(-1, 50 * DAY + 2 * S, context([old, middle])))?.targetEvent?.id).toBe('old');
  });

  it('counts plain motion only where it is listed, and always includes left-object kinds', async () => {
    const motion = incident('motion', 60 * DAY, 60 * DAY + 10 * S, 'motion');
    const calls: IncidentsQuery[] = [];
    expect((await stepEvent(1, 50 * DAY, context([middle, motion, recent], { calls })))?.targetEvent?.id).toBe('recent');
    expect(calls.every((query) => query.kinds === 'left_object,object,object_removed')).toBe(true);
    const listed: IncidentsQuery[] = [];
    expect((await stepEvent(1, 50 * DAY, context([middle, motion, recent], { includeMotion: true, calls: listed })))?.targetEvent?.id).toBe('motion');
    expect(listed.every((query) => query.kinds === 'left_object,motion,object,object_removed')).toBe(true);

    const left = incident('left', 55 * DAY, 55 * DAY + 30 * S, 'left_object');
    expect((await stepEvent(1, 50 * DAY, context([middle, left, recent])))?.targetEvent?.id).toBe('left');
  });

  it('includes camera in kinds when camera events are supported', async () => {
    const camEvent = incident('cam-ev', 60 * DAY, 60 * DAY + 10 * S, 'camera');
    const calls: IncidentsQuery[] = [];
    expect((await stepEvent(1, 50 * DAY, { ...context([middle, camEvent, recent], { calls }), includeCamera: true }))?.targetEvent?.id).toBe('cam-ev');
    expect(calls.every((query) => query.kinds === 'camera,left_object,object,object_removed')).toBe(true);
    const listed: IncidentsQuery[] = [];
    expect((await stepEvent(1, 50 * DAY, { ...context([middle, camEvent, recent], { includeMotion: true, calls: listed }), includeCamera: true }))?.targetEvent?.id).toBe('cam-ev');
    expect(listed.every((query) => query.kinds === 'camera,left_object,motion,object,object_removed')).toBe(true);
  });

  it('reads further pages when long events fill the first', async () => {
    const long = Array.from({ length: 25 }, (_, i) => incident(`long-${i}`, 40 * DAY + i * S, 60 * DAY));
    const result = await stepEvent(1, 50 * DAY, context([...long, recent]));
    expect(result?.targetEvent?.id).toBe('recent');
  });

  it('does nothing when the server cannot be asked: never live, never the end', async () => {
    const down = { ...context([old]), fetch: async () => failed };
    expect(await stepEvent(1, 10 * DAY, down)).toBeNull();
    expect(await stepEvent(-1, NOW, down)).toBeNull();
  });

  it('says there is nothing before the oldest event', async () => {
    expect(await stepEvent(-1, 10 * DAY, context([old]))).toBeNull();
  });
});

/** Lets the replies a test holds come back. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

/** The server, each reply held until the test lets it go (as it is, or failed). */
function heldServer(items: readonly IncidentItem[]) {
  const server = incidentServer(items);
  const held: { query: IncidentsQuery; signal: AbortSignal | undefined; release: (reply?: Result<IncidentPage>) => Promise<void> }[] = [];
  const fetch = (query: IncidentsQuery, signal?: AbortSignal) => new Promise<Result<IncidentPage>>((resolve) => {
    held.push({ query, signal, release: async (reply) => { resolve(reply ?? await server(query)); await settle(); } });
  });
  return { fetch, held };
}

describe('a press of [ or ] belongs to the moment it was asked', () => {
  const events = [10, 20, 30, 40, 50].map((day) => incident(`day-${day}`, day * DAY, day * DAY + 30 * S));

  /** The screen's part: the playhead, the step asked of the held server, and what was opened (each opening a seek). */
  function screen(items: readonly IncidentItem[] = events, startUs = 5 * DAY) {
    const server = heldServer(items);
    const opened: string[] = [];
    let playheadUs = startUs;
    const queue: StepQueue = new StepQueue({
      from: () => playheadUs,
      ask: (direction, fromUs, signal) => stepEvent(direction, fromUs, { ...context(items), signal, fetch: server.fetch }),
      apply: (result: JumpResult) => {
        // Opening the event seeks, as every seek on the screen cancels a pending step: never the queue's own.
        queue.cancel();
        playheadUs = result.timeUs;
        opened.push(result.targetEvent?.id ?? 'live');
      },
    });
    return { queue, held: server.held, opened, seek: (atUs: number) => { playheadUs = atUs; queue.cancel(); } };
  }

  it('a reply held while the person seeks (Left) does nothing when it comes, and its request is aborted', async () => {
    const { queue, held, opened, seek } = screen();
    queue.press(1);
    expect(held).toHaveLength(1);
    seek(3 * DAY);
    expect(held[0].signal?.aborted).toBe(true);
    await held[0].release();
    expect(opened).toEqual([]);
    // The next press starts from where the seek put the playhead.
    queue.press(1);
    expect(held[1].query.start_us).toBe(3 * DAY);
  });

  it('three presses before the first answer move three events, each from the last one’s answer', async () => {
    const { queue, held, opened } = screen();
    queue.press(1);
    queue.press(1);
    queue.press(1);
    expect(held).toHaveLength(1);
    await held[0].release();
    expect(held[1].query.start_us).toBe(10 * DAY);
    await held[1].release();
    expect(held[2].query.start_us).toBe(20 * DAY);
    await held[2].release();
    expect(opened).toEqual(['day-10', 'day-20', 'day-30']);
    expect(held).toHaveLength(3);
  });

  it(`queues at most ${MAX_QUEUED_STEPS} presses behind the one asked`, async () => {
    const { queue, held, opened } = screen([...events, ...[60, 70, 80, 90].map((day) => incident(`day-${day}`, day * DAY, day * DAY + 30 * S))]);
    for (let i = 0; i < 9; i++) queue.press(1);
    for (let i = 0; held[i]; i++) await held[i].release();
    expect(opened).toHaveLength(1 + MAX_QUEUED_STEPS);
  });

  it('a failed reply in the middle drops the presses behind it and leaves the screen where it is', async () => {
    const { queue, held, opened } = screen();
    queue.press(1);
    queue.press(1);
    queue.press(1);
    await held[0].release();
    await held[1].release(failed);
    expect(opened).toEqual(['day-10']);
    expect(held).toHaveLength(2);
    // A press after it is asked afresh, from the playhead.
    queue.press(1);
    expect(held[2].query.start_us).toBe(10 * DAY);
  });

  it('a camera switch (the screen going) while a step reads its pages fetches no more of them', async () => {
    const long = Array.from({ length: 25 }, (_, i) => incident(`long-${i}`, 40 * DAY + i * S, 60 * DAY));
    // From day 50, under 25 long events: the first page settles nothing, so the step would read a second.
    const { queue, held, opened } = screen([...long, incident('recent', 99 * DAY, 99 * DAY + 30 * S)], 50 * DAY);
    queue.press(1);
    queue.press(1);
    queue.cancel();
    await held[0].release();
    expect(held).toHaveLength(1);
    expect(opened).toEqual([]);
  });
});

/** GET /cameras/{id}/coverage as the API says: runs clipped to the range, by start, paged. */
function coverageServer(runs: { main: [number, number][]; sub?: [number, number][] }, calls: RangeQuery[] = []) {
  return async (range: RangeQuery, page: PageQuery): Promise<Result<Page_for_Range>> => {
    calls.push(range);
    const items = (range.stream === 'main' ? runs.main : runs.sub ?? [])
      .filter(([start, end]) => end > range.start_us && start < range.end_us)
      .map(([start, end]) => ({ start_us: Math.max(start, range.start_us), end_us: Math.min(end, range.end_us) }));
    const from = page.cursor ? Number(page.cursor) : 0;
    const limit = page.limit ?? 50;
    return ok({ items: items.slice(from, from + limit), next_cursor: from + limit < items.length ? String(from + limit) : null });
  };
}

describe('[ and ] over breaks in recording (no events)', () => {
  // Footage from day 1 with gaps: a break at day 20 and at day 99 + 1 h; the sub stream fills nothing in between.
  const runs = { main: [[1 * DAY, 10 * DAY], [20 * DAY, 99 * DAY], [99 * DAY + 3_600 * S, NOW]] as [number, number][] };
  const breaks = (calls: RangeQuery[] = []) => ({ bounds: { earliestUs: 1 * DAY, nowUs: NOW }, fetch: coverageServer(runs, calls) });

  it('finds the break before, weeks back, widening its look', async () => {
    const calls: RangeQuery[] = [];
    expect(await stepBreak(-1, 50 * DAY, breaks(calls))).toMatchObject({ timeUs: 20 * DAY, goLive: false });
    // An hour, a day and a week found nothing; a month did.
    expect(new Set(calls.map((call) => call.start_us)).size).toBe(4);
  });

  it('takes the nearest break before, and none before the oldest footage', async () => {
    expect(await stepBreak(-1, NOW, breaks())).toMatchObject({ timeUs: 99 * DAY + 3_600 * S });
    expect(await stepBreak(-1, 15 * DAY, breaks())).toBeNull();
  });

  it('finds the break after, and goes live with none', async () => {
    expect(await stepBreak(1, 50 * DAY, breaks())).toMatchObject({ timeUs: 99 * DAY + 3_600 * S, goLive: false });
    expect(await stepBreak(1, 5 * DAY, breaks())).toMatchObject({ timeUs: 20 * DAY });
    expect(await stepBreak(1, 99 * DAY + 7_200 * S, breaks())).toMatchObject({ goLive: true });
  });

  it('counts a gap only where neither stream recorded', async () => {
    const both = { main: runs.main, sub: [[10 * DAY, 20 * DAY]] as [number, number][] };
    const context = { bounds: { earliestUs: 1 * DAY, nowUs: NOW }, fetch: coverageServer(both) };
    expect(await stepBreak(1, 5 * DAY, context)).toMatchObject({ timeUs: 99 * DAY + 3_600 * S });
  });

  it('calls nothing past what it read a break while pages remain: unknown, it does nothing', async () => {
    // Main's many short runs from day 50, their gaps all filled by sub's footage from day 49 to 50½; past the pages
    // one step reads, main's next page holds the real resumptions at days 55 and 70. Before it all, footage on days
    // 40 to 45, so day 49 is a real resumption too, on the pages read.
    const short = Array.from({ length: 10_050 }, (_, i): [number, number] => [50 * DAY + i * 2 * S, 50 * DAY + i * 2 * S + S]);
    const many = {
      main: [[40 * DAY, 45 * DAY], ...short, [55 * DAY, 56 * DAY], [70 * DAY, NOW]] as [number, number][],
      sub: [[49 * DAY, 50 * DAY + DAY / 2]] as [number, number][],
    };
    const context = { bounds: { earliestUs: 40 * DAY, nowUs: NOW }, fetch: coverageServer(many) };
    // ] never goes live as if nothing were after the pages read; [ never takes day 49 for the nearest break before
    // day 57 when day 55 may lie in the pages not read.
    expect(await stepBreak(1, 49 * DAY + S, context)).toBeNull();
    expect(await stepBreak(-1, 57 * DAY, context)).toBeNull();
  });

  it('the start of the first recording is no break: ] before it on a camera with one continuous run goes live', async () => {
    const one = { main: [[10 * DAY, NOW]] as [number, number][] };
    const context = { bounds: { earliestUs: 10 * DAY, nowUs: NOW }, fetch: coverageServer(one) };
    expect(await stepBreak(1, 5 * DAY, context)).toMatchObject({ goLive: true });
    // The oldest footage unknown, the first run is no break either.
    expect(await stepBreak(1, 5 * DAY, { ...context, bounds: { earliestUs: null, nowUs: NOW } })).toMatchObject({ goLive: true });
    // With footage before the gap, the run after it is one.
    const two = { main: [[1 * DAY, 3 * DAY], [10 * DAY, NOW]] as [number, number][] };
    expect(await stepBreak(1, 5 * DAY, { bounds: { earliestUs: 1 * DAY, nowUs: NOW }, fetch: coverageServer(two) })).toMatchObject({ timeUs: 10 * DAY, goLive: false });
  });

  it('does nothing when the server cannot be asked', async () => {
    const down = { bounds: { earliestUs: 1 * DAY, nowUs: NOW }, fetch: async () => failed };
    expect(await stepBreak(1, 50 * DAY, down)).toBeNull();
    expect(await stepBreak(-1, 50 * DAY, down)).toBeNull();
  });
});

describe('[ and ] over several cameras (the all-cameras timeline)', () => {
  const T = 50 * DAY;
  const many = (items: readonly IncidentItem[], calls: IncidentsQuery[] = [], older: number[] = []) => ({
    ...context(items, { calls }), cameraId: ['a', 'b'], noneOlder: (atUs: number) => { older.push(atUs); },
  });

  it('asks about every camera at once, and about none when there is none', async () => {
    const calls: IncidentsQuery[] = [];
    await stepEvent(1, T, many([incident('one', T + S, T + 2 * S)], calls));
    expect(calls.map((query) => query.cameras)).toEqual(['a,b']);
    // No cameras in the request would mean every camera.
    expect(await stepEvent(1, T, { ...many([incident('one', T + S, T + 2 * S)], calls), cameraId: [] })).toBeNull();
    expect(calls).toHaveLength(1);
  });

  it('[ goes to each shorter event begun during a long one, then starts the long one again', async () => {
    const items = [incident('long', T, T + 600 * S), incident('first', T + 60 * S, T + 70 * S), incident('second', T + 120 * S, T + 130 * S)];
    const visited: (string | undefined)[] = [];
    let at = T + 300 * S;
    for (let i = 0; i < 3; i++) {
      const result = await stepEvent(-1, at, many(items));
      visited.push(result?.targetEvent?.id);
      at = result!.timeUs;
    }
    expect(visited).toEqual(['second', 'first', 'long']);
    // One camera keeps its own rule: the event it is in starts again.
    expect((await stepEvent(-1, T + 300 * S, context(items)))?.targetEvent?.id).toBe('long');
  });

  it('counts events that start together as one step, however many cameras saw it', async () => {
    const together = Array.from({ length: 25 }, (_, i) => incident(`same-${String(i).padStart(2, '0')}`, T, T + 60 * S));
    const items = [incident('before', T - 100 * S, T - 90 * S), ...together];
    // The first page holds only the shared start: the one before is on the next page.
    expect((await stepEvent(-1, T + S, many(items)))?.targetEvent?.id).toBe('before');
    expect((await stepEvent(1, T - 100 * S, many(items)))?.timeUs).toBe(T);
    expect(await stepEvent(1, T, many(items))).toMatchObject({ goLive: true });
  });

  it('[ soon after two events began together goes to the one before them, though one has ended', async () => {
    const before = incident('before', T - 50 * S, T - 40 * S);
    // The two sort by ID, so either may come last.
    for (const [long, short] of [['a', 'b'], ['b', 'a']]) {
      const items = [before, incident(long, T, T + 100 * S), incident(short, T, T + S)];
      expect((await stepEvent(-1, T + 2 * S, many(items)))?.targetEvent?.id, `${long} still going`).toBe('before');
    }
  });

  it('says when nothing is older, as it lands on the oldest event and where it finds none, never when a request failed', async () => {
    const items = [incident('one', T, T + 10 * S), incident('two', T + 100 * S, T + 110 * S)];
    const older: number[] = [];
    await stepEvent(-1, T + 200 * S, many(items, [], older));
    expect(older).toEqual([]);
    await stepEvent(-1, T + 100 * S, many(items, [], older));
    expect(older).toEqual([T]);
    expect(await stepEvent(-1, T - S, many(items, [], older))).toBeNull();
    expect(older).toEqual([T, T - S]);
    expect(await stepEvent(-1, T, { ...many(items, [], older), fetch: async () => failed })).toBeNull();
    expect(older).toHaveLength(2);
  });

  it('with objects only, asks for no left objects or camera events', async () => {
    const calls: IncidentsQuery[] = [];
    await stepEvent(1, T, { ...many([], calls), objectsOnly: true, includeCamera: true });
    await stepEvent(1, T, { ...many([], calls), objectsOnly: true, includeMotion: true });
    expect(calls.map((query) => query.kinds)).toEqual(['object', 'motion,object']);
  });
});
