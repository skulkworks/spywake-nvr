// The life of a press on the camera screen's picture. A press asks the
// media worker which box is under it and then, for a box, asks the server which event it belongs to; by the time the
// answers come the person may have moved on. So each press gets a token with its own `AbortController`: a newer press,
// an event picked by any means, Go live, a seek, a change of lane or of the picture shown, the panel closing and the
// screen going all end it, and its requests are aborted. A press also ends `PRESS_BUDGET_MS` after its release: a late
// answer then opens nothing and toggles nothing. The token is checked after the worker's answer, after each server
// step and before either outcome. A frame step, a still taking over the picture and the grants going stale or
// losing playback end a press too (`pressScene`), which also tells a worker's confirmed miss apart from no
// answer (`HitAnswer`). Plain TypeScript.
import type { IncidentItem, Session } from '../lib/sw/api';
import { HIT_UNANSWERED, type BoxHit, type HitAnswer } from '../lib/sw/box-paint';

/** The longest a press waits, from its release to its outcome, before it does nothing. */
export const PRESS_BUDGET_MS = 1_500;

/** One press: live until it is ended or its budget runs out; its signal aborts the requests made for it. */
export type BoxPress = {
  readonly signal: AbortSignal;
  readonly live: boolean;
  /** Inside its budget, ended or not: a press on no box is a plain tap, which only the budget stops. */
  readonly inTime: boolean;
};

export type BoxPressesOptions = {
  /** The clock, in ms. */
  now?(): number;
  /** Runs `run` after `ms`; returns what cancels it. */
  after?(ms: number, run: () => void): () => void;
};

/** The presses of one screen: at most one is live, the latest. */
export class BoxPresses {
  private current: { controller: AbortController; cancel: () => void; scene: string } | null = null;
  private readonly now: () => number;
  private readonly after: (ms: number, run: () => void) => () => void;

  constructor(options: BoxPressesOptions = {}) {
    this.now = options.now ?? (() => performance.now());
    this.after = options.after ?? ((ms, run) => { const id = setTimeout(run, ms); return () => clearTimeout(id); });
  }

  /**
   * A new press, released now, in `scene` (what the screen shows: the event picked, live or not, the seek, the lane,
   * the panel): the one before it ends.
   */
  start(scene = ''): BoxPress {
    this.end();
    const controller = new AbortController();
    const deadline = this.now() + PRESS_BUDGET_MS;
    const cancel = this.after(PRESS_BUDGET_MS, () => this.endIf(controller));
    this.current = { controller, cancel, scene };
    const now = this.now;
    return {
      signal: controller.signal,
      get live() { return !controller.signal.aborted && now() <= deadline; },
      get inTime() { return now() <= deadline; },
    };
  }

  /** The person moved on (or the screen went): the live press, if any, ends and its requests are aborted. */
  end() {
    const current = this.current;
    this.current = null;
    current?.cancel();
    current?.controller.abort();
  }

  /**
   * The screen now shows `scene`: the live press ends if it was made in another. The screen learns of a change a little
   * after it happens, so a press made since (the second click of two, after the first toggled the panel) is kept.
   */
  moved(scene: string) {
    if (this.current && this.current.scene !== scene) this.end();
  }

  private endIf(controller: AbortController) {
    if (this.current?.controller === controller) this.end();
  }
}

/** What a press comes to: its box's event opened, the panel toggled (no box there, or a box in no event), or nothing. */
export type PressOutcome = { readonly kind: 'open'; readonly item: IncidentItem } | { readonly kind: 'toggle' } | { readonly kind: 'none' };

/**
 * Runs a press: `hit` asks the worker what is under it, `find` asks for that box's event with the press's signal, and
 * `mayOpen` says whether the session may still play this camera's recordings, asked again just before opening.
 * - A confirmed miss is a plain tap: it toggles within the budget even when the press has ended meanwhile
 *   (the second click of two ends the first before the worker answers it).
 * - No answer (the worker's time ran out, the lane or view closed) is no miss: it toggles only
 *   while the press is still live; once it has ended it does nothing.
 * - A box opens its event only while the press is live, checked after each answer.
 */
export async function pressOutcome(press: BoxPress, hit: () => Promise<HitAnswer>,
  find: (hit: BoxHit, signal: AbortSignal) => Promise<IncidentItem | null>, mayOpen: () => boolean = () => true): Promise<PressOutcome> {
  const answer = await hit().catch(() => HIT_UNANSWERED);
  if (answer.kind === 'miss') return press.inTime ? { kind: 'toggle' } : { kind: 'none' };
  if (answer.kind === 'unanswered') return press.live ? { kind: 'toggle' } : { kind: 'none' };
  if (!press.live || !mayOpen()) return { kind: 'none' };
  const item = await find(answer.hit, press.signal).catch(() => null);
  if (!press.live) return { kind: 'none' };
  if (!item) return { kind: 'toggle' };
  return mayOpen() ? { kind: 'open', item } : { kind: 'none' };
}

/**
 * Whether a press on a box may open its event: only while the grants are known to
 * be current (`ready`: no mirror reset is waiting on a fresh `/session`) and give playback for this camera, read when the
 * press is made and again before it opens. An admin may play every camera; otherwise the press is the plain tap.
 */
export function playbackAllowed(session: Pick<Session, 'role' | 'grants'> | null, cameraId: string, ready = true): boolean {
  if (!session || !ready) return false;
  if (session.role === 'admin') return true;
  return session.grants.some((grant) => grant.camera_id === cameraId && grant.playback);
}

/** What the camera screen shows, as far as a pending press cares: a change in any of it ends the press. */
export type PressSceneInput = {
  /** The event picked, or null. */
  readonly selectedEvent: string | null;
  readonly live: boolean;
  /** The time a seek is fetching, while seeking. */
  readonly seekUs: number | null;
  /** The recorded lane, and whether its picture is on screen. */
  readonly lane: number | null;
  readonly recordedShown: boolean;
  readonly cameraId: string;
  readonly panelUp: boolean;
  readonly signedIn: boolean;
  /** Frame steps taken on this screen. */
  readonly steps: number;
  /** A still between events covers the recorded picture. */
  readonly stillShown: boolean;
  /** `playbackAllowed` now. */
  readonly mayOpen: boolean;
};

/**
 * The scene a press is made in (`BoxPresses.start`) and that the screen reports (`moved`), as one value. Playback's
 * own progress (the time of the picture on screen) is no part of it, so a playing picture ends no press.
 */
export function pressScene(input: PressSceneInput): string {
  return JSON.stringify([input.selectedEvent, input.live, input.seekUs, input.lane, input.recordedShown, input.cameraId,
    input.panelUp, input.signedIn, input.steps, input.stillShown, input.mayOpen]);
}
