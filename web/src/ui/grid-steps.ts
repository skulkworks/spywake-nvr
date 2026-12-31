// ‹ and › (and [ ]) of the all-cameras timeline: the previous or next event across the timeline's
// cameras, by the camera screen's own search and queue (`timeline/steps.ts`), so nothing here depends on which days
// the sheet has loaded.
//
// What counts is what the rows show: every object seen, whatever its class, and plain motion only where the person
// lists it (Viewing). Left and removed objects and the cameras' own events have no mark in the rows, so no step goes
// to them. The grid's clock starts exactly at the time it is given, never early on a key frame, so the lead-in rule of
// a camera's playback (`StepOrigin`) has nothing to do here.
import { writable, type Readable } from 'svelte/store';
import type { IncidentPage, IncidentsQuery } from '../lib/sw/api';
import type { Result } from '../lib/sw/control';
import type { ClassParents } from './events/filter';
import type { OverviewRow } from './timeline/overview-rows';
import { stepEvent, StepQueue } from './timeline/steps';
import { incidentToTimelineEvent } from './timeline/track-events';

/** The cameras a step looks at: every row this person can play back, Hidden and Disabled ones included. */
export function stepCameras(rows: readonly OverviewRow[]): string[] {
  return rows.filter((row) => row.kind !== 'divider' && row.playback).map((row) => row.id);
}

/** The event a step landed on: whose it is, and from when until when. */
export type SteppedEvent = { readonly cameraId: string; readonly startUs: number; readonly endUs: number };

/** The camera whose tile is marked: the stepped event's, while the grid's time is within that event. */
export function steppedCamera(event: SteppedEvent | null, timeUs: number | null): string | null {
  return event && timeUs !== null && event.startUs <= timeUs && timeUs <= event.endUs ? event.cameraId : null;
}

/** What a step looks at, as one string: what an answer says of the oldest event holds only for the same one. */
export function stepScope(cameras: readonly string[], includeMotion: boolean): string {
  return `${includeMotion}|${cameras.join(',')}`;
}

export type GridStepsDeps = {
  /** The time in the grid's address, or null while live. Playing moves the grid's time on from it. */
  readonly selectedUs: () => number | null;
  /** The grid's time, playing included, or null while live. */
  readonly timeUs: () => number | null;
  readonly playing: () => boolean;
  /** The playhead is being dragged, or the grid arranged: no step moves it then. */
  readonly busy: () => boolean;
  /** The timeline is open. Closing it lets go of a step; at a past time [ ] also work while it is closed. */
  readonly timelineShown: () => boolean;
  readonly nowUs: () => number;
  /** The cameras now (`stepCameras`); none while nobody may be asked about (a grants change): a step does nothing. */
  readonly cameras: () => readonly string[];
  readonly includeMotion: () => boolean;
  readonly parents: () => ClassParents;
  readonly fetch: (query: IncidentsQuery, signal?: AbortSignal) => Promise<Result<IncidentPage>>;
  /** Moves the grid to a time, or live with null, stopped. */
  readonly seek: (timeUs: number | null) => void;
  /** Plays the grid from the time it is at. */
  readonly play: (timeUs: number) => void;
  /** Resolves once the screen has followed a seek. */
  readonly updated: () => Promise<void>;
};

export class GridSteps {
  private readonly queue: StepQueue;
  private readonly landed = writable<SteppedEvent | null>(null);
  private readonly end = writable<{ readonly scope: string; readonly atUs: number } | null>(null);
  /** The event the last step landed on, until the grid is moved some other way or that event may not count any more. */
  readonly stepped: Readable<SteppedEvent | null> = this.landed;
  /** The server said no event starts before `atUs`, for what `scope` (`stepScope`) looks at. */
  readonly oldest: Readable<{ readonly scope: string; readonly atUs: number } | null> = this.end;
  /** The address's time as the last step left it: any other change of it is somebody else's move. */
  private leftUs: number | null = null;

  /** The step playing goes on from once the screen has followed it, one object for each: null when none is waiting. */
  private resuming: object | null = null;
  /** The step being asked starts from live, not from a time. */
  private fromLive = false;

  constructor(private readonly deps: GridStepsDeps) {
    /** Whose each event read is: the search's own events name no camera. */
    const cameraOf = new Map<string, string>();
    this.queue = new StepQueue({
      from: () => {
        const at = deps.timeUs();
        this.fromLive = at === null;
        return at ?? deps.nowUs();
      },
      ask: async (direction, fromUs, signal) => {
        // Behind a step that went live: there is nothing later than live to ask for.
        if (this.fromLive && direction > 0) return { timeUs: fromUs, goLive: true, clampedToEarliest: false };
        cameraOf.clear();
        const cameras = deps.cameras();
        const includeMotion = deps.includeMotion();
        const scope = stepScope(cameras, includeMotion);
        const shown = deps.timelineShown();
        const result = await stepEvent(direction, fromUs, {
          cameraId: cameras,
          objectsOnly: true,
          fromLive: this.fromLive,
          includeMotion,
          // An event older than the footage kept keeps its own time: another camera may still have that moment.
          bounds: { earliestUs: null, nowUs: deps.nowUs() },
          signal,
          fetch: deps.fetch,
          toEvent: (item) => {
            cameraOf.set(item.id, item.camera_id);
            return incidentToTimelineEvent(item, deps.parents());
          },
          noneOlder: (atUs) => { this.end.set({ scope, atUs }); },
        });
        // The answer can come before the screen has told of a move or a change (`moved`, `cancel`), so what the grid is
        // at now is read here.
        const still = !deps.busy() && (deps.timelineShown() || !shown) && deps.selectedUs() === this.leftUs
          && stepScope(deps.cameras(), deps.includeMotion()) === scope;
        return still ? result : null;
      },
      apply: (result) => {
        const event = result.targetEvent;
        const cameraId = event && cameraOf.get(event.id);
        if (result.goLive) this.goLive();
        else if (event && cameraId) this.open({ cameraId, startUs: event.startUs, endUs: event.endUs });
      },
    });
  }

  press(direction: 'previous' | 'next') {
    if (this.deps.busy()) return;
    this.moved(this.deps.selectedUs());
    this.queue.press(direction === 'previous' ? -1 : 1);
  }

  /** Lets go of a step: one still being answered does nothing, and one just made does not go on playing. */
  cancel() {
    this.queue.cancel();
    this.resuming = null;
  }

  /** What a step looks at, or who is signed in, has changed: the event landed on may not count any more. */
  changed() {
    this.cancel();
    this.landed.set(null);
  }

  /** The address's time is now `selectedUs`: unless a step put it there, one still being answered does nothing. */
  moved(selectedUs: number | null) {
    if (selectedUs === this.leftUs) return;
    this.changed();
    this.leftUs = selectedUs;
  }

  /** The grid is being paused, at `timeUs`: that changes its address but moves it nowhere, so its event stays. */
  paused(timeUs: number | null) {
    this.cancel();
    this.leftUs = timeUs;
  }

  private goLive() {
    if (this.deps.selectedUs() === null) return;
    this.leftUs = null;
    this.resuming = null;
    this.landed.set(null);
    this.deps.seek(null);
  }

  private open(event: SteppedEvent) {
    const { deps } = this;
    // Behind a step the screen has not followed yet, the grid is stopped but was playing.
    const resume = deps.playing() || this.resuming !== null;
    this.leftUs = event.startUs;
    this.fromLive = false;
    this.landed.set(event);
    deps.seek(event.startUs);
    // Playing goes on from there. Stopped for one update first, so the tiles' players start again at the new time.
    const step = resume ? {} : null;
    this.resuming = step;
    if (step) void deps.updated().then(() => {
      if (this.resuming !== step) return;
      this.resuming = null;
      if (!deps.busy() && deps.selectedUs() === event.startUs) deps.play(event.startUs);
    });
  }
}
