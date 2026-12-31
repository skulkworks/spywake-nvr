// [ and ]: the previous or next event, or with no events the previous or next break in recording,
// asked of the server rather than read from the days the track has loaded. The track holds only the days around its
// view, and nothing at all before the timeline first opens, so what it has loaded is never taken for the end of
// history: `]` goes live only when the server says there is nothing later.
//
// Both answer null when the step cannot be settled (a request failed): the caller then does nothing, rather than go
// live or stay put as if history ended there.

import type { IncidentItem, IncidentPage, IncidentsQuery, Page_for_Range, PageQuery, RangeQuery } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { ALL_EVENT_KINDS, OBJECT_AND_LEFT_KINDS } from '../events/filter';
import type { TimelineEvent } from './events';
import { jumpToNextEvent, jumpToNextRecordingBreak, jumpToPrevEvent, jumpToPrevRecordingBreak, prepareJumpEvents, type JumpResult, type TimeBounds } from './jumps';

/** Incidents looked at around the playhead per request: enough for the event it is in and the one before it. */
const EVENT_PAGE = 20;
/** Pages with events read at most for one step (a playhead under many long events): past them the step is left unsettled. */
const MAX_PAGES = 5;

/**
 * How far before a picked event's start its picture may begin: playback starts on the key frame at or before the
 * start, so the playhead can read up to about a group of pictures early.
 */
export const PICK_LEAD_US = 2_000_000;

/**
 * Where a step starts from (away from live). With playback begun at an event by its pick (`pickedStartUs`, see
 * `StepOrigin`) and the playhead just before its start (within `PICK_LEAD_US`, its picture begun on the key frame
 * before it), ] starts from the event's start, so it never takes that event for the next one; anywhere else the
 * playhead counts.
 */
export function stepFromUs(direction: -1 | 1, playheadUs: number, pickedStartUs: number | null): number {
  if (direction > 0 && pickedStartUs !== null && playheadUs < pickedStartUs && pickedStartUs - playheadUs <= PICK_LEAD_US) {
    return pickedStartUs;
  }
  return playheadUs;
}

/**
 * Where a step starts from on a camera screen: the lead-in rule of `stepFromUs` holds only for
 * playback that an event pick (or a step) began. `picked` when one begins it, `moved` at any other seek, after which
 * the playhead alone counts.
 */
export class StepOrigin {
  private startUs: number | null = null;
  /** An event pick or a step began playback at the event starting at `startUs`. */
  picked(startUs: number) { this.startUs = startUs; }
  /** Anything else moved the playhead (a seek, a step of a picture, Go live). */
  moved() { this.startUs = null; }
  from(direction: -1 | 1, playheadUs: number): number { return stepFromUs(direction, playheadUs, this.startUs); }
}

export type EventStepContext = {
  /** The camera, or the cameras of the all-cameras timeline: at least one (the server takes none for every camera). */
  readonly cameraId: string | readonly string[];
  /** Only objects seen (and plain motion with `includeMotion`): no left or removed objects, no camera incidents. */
  readonly objectsOnly?: boolean;
  /** A `[` from live (`fromUs` is now): it goes to the newest event, and says nothing of what is older. */
  readonly fromLive?: boolean;
  /** Plain motion counts as an event only where the person lists it (the plain-motion setting `listed`). */
  readonly includeMotion: boolean;
  /** Whether the server advertises `incidents.camera_events`: asks for `camera` in `kinds`. */
  readonly includeCamera?: boolean;
  readonly bounds: TimeBounds;
  readonly fetch: (query: IncidentsQuery, signal?: AbortSignal) => Promise<Result<IncidentPage>>;
  /** Aborted when the step no longer belongs to the screen: no more pages are read. */
  readonly signal?: AbortSignal;
  readonly toEvent: (item: IncidentItem) => TimelineEvent;
  /** The server has said that no event starts before `atUs`: a `[` from there or earlier finds nothing. */
  readonly noneOlder?: (atUs: number) => void;
};

/**
 * The previous (`-1`) or next (`1`) event from `fromUs`, as the jump helpers decide it (`[` more than 3 s into an event
 * starts it again; `]` past the newest goes live), over the server's incidents of the camera on any day. Over several
 * cameras events overlap, so `[` starts an event again only when no other has begun since (`overlapping`).
 */
export async function stepEvent(direction: -1 | 1, fromUs: number, context: EventStepContext): Promise<JumpResult | null> {
  const cameras = typeof context.cameraId === 'string' ? context.cameraId : context.cameraId.join(',');
  if (!cameras) return null;
  const options = { includeMotion: context.includeMotion, overlapping: typeof context.cameraId !== 'string', fromLive: context.fromLive };
  // Motion incidents only where they count; left and removed objects always do; camera incidents when supported.
  const baseKinds = context.objectsOnly ? (context.includeMotion ? ['motion', 'object'] : ['object'])
    : context.includeMotion ? ALL_EVENT_KINDS : OBJECT_AND_LEFT_KINDS;
  const kinds = (context.includeCamera && !context.objectsOnly ? ['camera', ...baseKinds] : baseKinds).join(',');
  const query: IncidentsQuery = direction < 0
    // Every incident that started at or before `fromUs`, newest first: the one it is in, and the one before. The store
    // leaves out one starting exactly at `end_us`, so the bound is a microsecond past `fromUs`: an event starting at
    // the playhead is the one it is in, never taken for an earlier one still running.
    ? { cameras, kinds, end_us: fromUs + 1, order: 'desc', limit: EVENT_PAGE }
    // Every incident still running at or starting after `fromUs`, oldest first: the next start is among them.
    : { cameras, kinds, start_us: fromUs, order: 'asc', limit: EVENT_PAGE };
  const items: IncidentItem[] = [];
  let cursor: string | null = null;
  for (let pages = 0; pages < MAX_PAGES;) {
    const reply = await context.fetch(cursor ? { ...query, cursor } : query, context.signal);
    if (!reply.ok || context.signal?.aborted) return null;
    items.push(...reply.value.items);
    // One without events is a part of the way, in a search of an area.
    if (reply.value.items.length) pages++;
    const events = prepareJumpEvents(items.map(context.toEvent), options);
    cursor = reply.value.next_cursor ?? null;
    if (direction < 0) {
      // Newest first: two starts before the one the playhead is in settle the step (or the end of the list). Cameras
      // that saw one thing at one moment count as one start.
      const before = new Set(events.filter((event) => event.startUs < fromUs).map((event) => event.startUs)).size;
      if (cursor && before < 2) continue;
      const result = jumpToPrevEvent(fromUs, events, context.bounds, options);
      const reachedUs = result?.targetEvent?.startUs ?? fromUs;
      // From live, an event that began a moment ago may still be on its way: what is oldest is not known yet.
      if (!context.fromLive && !cursor && (!result || !events.some((event) => event.startUs < reachedUs))) context.noneOlder?.(reachedUs);
      return result;
    } else {
      // Oldest first: one start after `fromUs` settles it; with none and no more pages, nothing is later.
      if (!cursor || events.some((event) => event.startUs > fromUs)) return jumpToNextEvent(fromUs, events, context.bounds, options);
    }
  }
  return null;
}

export type BreakStepContext = {
  readonly bounds: TimeBounds;
  /** One page of the camera's exact coverage of a stream (GET /cameras/{id}/coverage). */
  readonly fetch: (range: RangeQuery, page: PageQuery, signal?: AbortSignal) => Promise<Result<Page_for_Range>>;
  /** Aborted when the step no longer belongs to the screen: no more pages are read. */
  readonly signal?: AbortSignal;
};

/** How far back a `[` looks for a break, widening in turn until the oldest footage. */
const BACK_WINDOWS_US = [3_600_000_000, 86_400_000_000, 7 * 86_400_000_000, 31 * 86_400_000_000];
const COVERAGE_PAGE = 200;

type Run = { startUs: number; endUs: number };

/**
 * Both streams' playable runs in `[startUs, endUs]`, merged where they touch or overlap, and how far they are known
 * (`knownUntilUs`): the range's end when every page was read, else where the shortest read of a stream with pages
 * left stops, past which a run's start may not be where footage resumes (the other stream may fill the gap before
 * it). Null when a request failed.
 */
async function runs(context: BreakStepContext, startUs: number, endUs: number): Promise<{ runs: Run[]; knownUntilUs: number } | null> {
  const all: Run[] = [];
  let knownUntilUs = endUs;
  for (const stream of ['main', 'sub'] as const) {
    let cursor: string | null = null;
    let readUntilUs = startUs;
    for (let page = 0; page < MAX_PAGES * 10; page++) {
      const reply = await context.fetch({ stream, start_us: startUs, end_us: endUs }, cursor ? { cursor, limit: COVERAGE_PAGE } : { limit: COVERAGE_PAGE }, context.signal);
      if (!reply.ok || context.signal?.aborted) return null;
      for (const item of reply.value.items) {
        all.push({ startUs: item.start_us, endUs: item.end_us });
        readUntilUs = Math.max(readUntilUs, item.end_us);
      }
      cursor = reply.value.next_cursor ?? null;
      if (!cursor) break;
    }
    if (cursor) knownUntilUs = Math.min(knownUntilUs, readUntilUs);
  }
  all.sort((a, b) => a.startUs - b.startUs);
  const merged: Run[] = [];
  for (const run of all) {
    const last = merged[merged.length - 1];
    if (last && run.startUs <= last.endUs) last.endUs = Math.max(last.endUs, run.endUs);
    else merged.push({ ...run });
  }
  return { runs: merged, knownUntilUs };
}

/**
 * The starts of the runs in a range that resume footage after a gap: every run after another
 * does; the first only when it starts after the range's start with footage older than it (the oldest footage known
 * comes before it), since the start of the first recording is no break. Only starts before `knownUntilUs` count.
 */
function resumptions(found: { runs: Run[]; knownUntilUs: number }, fromUs: number, earliestUs: number | null): number[] {
  return found.runs
    .filter((run, i) => i > 0 || (run.startUs > fromUs && earliestUs !== null && earliestUs < run.startUs))
    .map((run) => run.startUs)
    .filter((at) => at < found.knownUntilUs);
}

/**
 * The previous or next break in recording (where footage starts again after a gap) from `fromUs`, over the camera's
 * exact coverage (a server without events): `[` looks back an hour, a day, a week, a month and then to the
 * oldest footage until it finds one; `]` looks from `fromUs` to now, and goes live with none. Where coverage has
 * more pages than one step reads, what lies past them is unknown: a break there is never assumed, nor its absence,
 * and the step does nothing.
 */
export async function stepBreak(direction: -1 | 1, fromUs: number, context: BreakStepContext): Promise<JumpResult | null> {
  const { nowUs, earliestUs } = context.bounds;
  if (direction > 0) {
    const found = await runs(context, fromUs, nowUs);
    if (!found) return null;
    // A run starting after `fromUs` begins after a gap (the playhead's own run, clipped, starts at `fromUs`).
    const breaks = resumptions(found, fromUs, earliestUs);
    if (!breaks.length && found.knownUntilUs < nowUs) return null;
    return jumpToNextRecordingBreak(fromUs, breaks, context.bounds);
  }
  // Windows reaching back from `fromUs`, widening, the last from the oldest footage (when it is known).
  const starts = BACK_WINDOWS_US.map((span) => fromUs - span);
  if (earliestUs !== null) starts.push(earliestUs);
  for (const start of starts) {
    const from = earliestUs !== null ? Math.max(start, earliestUs) : start;
    const found = await runs(context, from, fromUs);
    if (!found) return null;
    // The nearest break before `fromUs` may lie past what was read: unknown.
    if (found.knownUntilUs < fromUs) return null;
    const breaks = resumptions(found, from, earliestUs).filter((at) => at < fromUs);
    if (breaks.length) return jumpToPrevRecordingBreak(fromUs, breaks, context.bounds);
    if (earliestUs !== null && from <= earliestUs) break;
  }
  return jumpToPrevRecordingBreak(fromUs, [], context.bounds);
}

/** Presses of [ and ] kept while one is being answered: more are dropped. */
export const MAX_QUEUED_STEPS = 5;

export type StepQueueDeps = {
  /** Where a press with nothing before it starts: the playhead, or now when live. */
  readonly from: (direction: -1 | 1) => number;
  /** The step from `fromUs` (`stepEvent` or `stepBreak`), its requests tied to `signal`. */
  readonly ask: (direction: -1 | 1, fromUs: number, signal: AbortSignal) => Promise<JumpResult | null>;
  /** Opens what a step found (an event, a break, live). */
  readonly apply: (result: JumpResult) => void;
};

/**
 * The presses of [ and ] on a camera screen or the grid. A step belongs to the moment it was asked: `cancel`
 * (any seek, event pick, Go live, camera switch, sign-out or the screen going) aborts its requests, and its answer
 * then does nothing. Presses while one is pending wait, at most `MAX_QUEUED_STEPS`, and run one after another, each
 * from the last one's answer, so three presses move three events; a step that cannot be answered drops those waiting
 * and leaves the screen where it is.
 */
export class StepQueue {
  private controller: AbortController | null = null;
  private waiting: (-1 | 1)[] = [];
  /** While the queue opens what a step found: the seek that makes is its own, and cancels nothing. */
  private applying = false;

  constructor(private readonly deps: StepQueueDeps) {}

  press(direction: -1 | 1) {
    if (this.controller) {
      if (this.waiting.length < MAX_QUEUED_STEPS) this.waiting.push(direction);
      return;
    }
    void this.run(direction, this.deps.from(direction));
  }

  cancel() {
    if (this.applying) return;
    this.controller?.abort();
    this.controller = null;
    this.waiting = [];
  }

  private async run(direction: -1 | 1, fromUs: number) {
    const controller = new AbortController();
    this.controller = controller;
    let result: JumpResult | null;
    try {
      result = await this.deps.ask(direction, fromUs, controller.signal);
    } catch {
      result = null;
    }
    if (this.controller !== controller) return;
    this.controller = null;
    if (!result) {
      this.waiting = [];
      return;
    }
    this.applying = true;
    try {
      this.deps.apply(result);
    } finally {
      this.applying = false;
    }
    const next = this.waiting.shift();
    if (next === undefined) return;
    // Live has no time of its own: a press after going live starts from now.
    void this.run(next, result.goLive ? this.deps.from(next) : result.timeUs);
  }
}
