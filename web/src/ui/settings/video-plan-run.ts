// A video plan from the camera page: the preview, Apply to Camera, and
// following the plan until the server says how it ended, through the save engine's action adapter (4.6 Action: an
// Idempotency-Key, repeated only with the same key). Everything belongs to the lifetime of the engine context it is
// given (the camera page's sheet or the page itself): once that ends nothing more is sent and late answers are ignored,
// so leaving the page with a plan held applies nothing.
//
// The server answers Apply at once (202) and goes on in a task of its own; the plan's state says when each camera is
// done. The client reads the plan every `POLL_MS` until its job is complete or failed, at most `FOLLOW_MS` (a camera
// gets 90 s to push and verify and 90 s more to be put back, after its login), while the event socket is up. A plan
// whose end is never seen is Not known; it is never applied again, and a stale or used plan is never swapped for another.
import type { Item_for_VideoPlan, PutPlanVideo } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { action, answered, type EngineContext, Lifetime, UNCLEAR_MS } from './engine';
import { refusalLine, stateLine, unknownLine, type OutcomeLine, type VideoField } from './camera-video';

/** What a plan needs from the API client. */
export type PlanClient = {
  planVideo(body: PutPlanVideo, key: string, signal?: AbortSignal): Promise<Result<Item_for_VideoPlan>>;
  videoPlan(id: string, signal?: AbortSignal): Promise<Result<Item_for_VideoPlan>>;
  applyVideoPlan(id: string, key: string, signal?: AbortSignal): Promise<Result<Item_for_VideoPlan>>;
  saveOwnVideoPlan(id: string, cameraId: string, version: number, key: string, signal?: AbortSignal): Promise<Result<Item_for_VideoPlan>>;
};

/** How often a running plan is read. */
const POLL_MS = 1_000;
/** How long a plan is followed after Apply before its outcome is Not known. */
const FOLLOW_MS = 240_000;

const FOREVER = new Lifetime();

/** What a preview ended with. */
export type PreviewResult =
  | { readonly kind: 'plan'; readonly plan: Item_for_VideoPlan }
  /** The server refused the preview: 412 when the camera changed since the sheet opened, 422 for a value it won't take. */
  | { readonly kind: 'refused'; readonly status: number; readonly code: string }
  /** No answer, even asked again with its key: nothing to review. A new preview is safe (a preview only reads). */
  | { readonly kind: 'unclear' }
  | { readonly kind: 'offline' }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'stopped' };

/** Previews `request`: the camera is read and nothing is changed. */
export async function previewPlan(context: EngineContext, client: PlanClient, request: PutPlanVideo): Promise<PreviewResult> {
  const outcome = await action(context, (key, signal) => client.planVideo(request, key, signal), {
    // A replay while the first preview's answer couldn't be stored answers 409 conflict: that settles nothing.
    unresolved: (failure) => failure.kind === 'api' && failure.status === 409 && failure.error.code === 'conflict',
  });
  switch (outcome.kind) {
    case 'done':
    case 'exists':
      return { kind: 'plan', plan: outcome.value };
    case 'refused':
      return { kind: 'refused', status: outcome.status, code: outcome.code };
    case 'offline':
    case 'forbidden':
    case 'stopped':
      return { kind: outcome.kind };
    default:
      return { kind: 'unclear' };
  }
}

/** What a reviewed own-value save ended with. */
type ReviewedSaveResult =
  | { readonly kind: 'done'; readonly plan: Item_for_VideoPlan }
  | { readonly kind: 'refused'; readonly status: number; readonly code: string }
  | { readonly kind: 'unclear' }
  | { readonly kind: 'offline' }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'stopped' };

/**
 * Saves plan `id`'s applied values as `cameraId`'s own after the person reviewed the camera at `version`:
 * the server writes the plan's values, never ones the page sends, and checks the addresses and any
 * newer apply itself.
 */
export async function saveOwnPlan(context: EngineContext, client: PlanClient, id: string, cameraId: string, version: number): Promise<ReviewedSaveResult> {
  const outcome = await action(context, (key, signal) => client.saveOwnVideoPlan(id, cameraId, version, key, signal));
  switch (outcome.kind) {
    case 'done':
    case 'exists':
      return { kind: 'done', plan: outcome.value };
    case 'refused':
      return { kind: 'refused', status: outcome.status, code: outcome.code };
    case 'offline':
    case 'forbidden':
    case 'stopped':
      return { kind: outcome.kind };
    default:
      return { kind: 'unclear' };
  }
}

/** What an apply ended with, as far as the client could learn. */
export type ApplyResult =
  /** The plan's job finished (complete or failed): its outcomes say what happened to each camera. */
  | { readonly kind: 'finished'; readonly plan: Item_for_VideoPlan }
  /** The server refused the apply before touching a camera. */
  | { readonly kind: 'refused'; readonly status: number; readonly code: string }
  /** The client couldn't learn how it ended. */
  | { readonly kind: 'unknown'; readonly code: 'client:unclear' | 'client:plan_gone' | 'client:no_end' }
  /** Not sent: the server isn't answering (the banner says so). */
  | { readonly kind: 'offline' }
  | { readonly kind: 'forbidden' }
  /** Not sent, or its answer ignored: the page closed, or this person's sign-in or access changed. */
  | { readonly kind: 'stopped' };

const finished = (plan: Item_for_VideoPlan) => plan.value.state === 'complete' || plan.value.state === 'failed';

/** Waits `ms`, or less when `life` ends first. */
function pause(ms: number, life: Lifetime): Promise<void> {
  // An ended lifetime calls back at once from `onEnd`, before the timer exists: nothing is registered then.
  if (!life.alive) return Promise.resolve();
  return new Promise((done) => {
    const off = life.onEnd(() => {
      clearTimeout(timer);
      done();
    });
    const timer = setTimeout(() => {
      off();
      done();
    }, ms);
  });
}

/**
 * Apply to Camera for plan `id`, then the plan read until its job finishes. `onAccepted` hears when the server took the
 * apply (it then runs on whatever happens to this page). Polls only while the event socket is up; the time limit runs
 * meanwhile.
 */
export async function applyPlan(context: EngineContext, client: PlanClient, id: string, options: {
  readonly pollMs?: number;
  readonly followMs?: number;
  readonly onAccepted?: () => void;
} = {}): Promise<ApplyResult> {
  const life = context.lifetime?.() ?? FOREVER;
  const outcome = await action(context, (key, signal) => client.applyVideoPlan(id, key, signal), {
    // A same-key replay is answered with the plan when the first send ran; a plan the server no longer has can't say
    // whether it did, so the apply stays unresolved: Not known, never Not sent.
    unresolved: (failure) => failure.kind === 'api' && failure.status === 404,
  });
  switch (outcome.kind) {
    case 'done':
    case 'exists':
      break;
    case 'refused':
      return { kind: 'refused', status: outcome.status, code: outcome.code };
    case 'offline':
    case 'forbidden':
    case 'stopped':
      return { kind: outcome.kind };
    default:
      return { kind: 'unknown', code: 'client:unclear' };
  }
  options.onAccepted?.();
  let plan = outcome.value;
  const until = Date.now() + (options.followMs ?? FOLLOW_MS);
  const left = () => until - Date.now();
  while (!finished(plan)) {
    if (left() <= 0) return { kind: 'unknown', code: 'client:no_end' };
    await pause(Math.min(options.pollMs ?? POLL_MS, left()), life);
    if (!life.alive || context.allowed?.() === false) return { kind: 'stopped' };
    if (left() <= 0) return { kind: 'unknown', code: 'client:no_end' };
    if (!context.connected()) continue;
    // A read out when the time runs out is abandoned, and an answer after it counts for nothing.
    const read = await answered((signal) => client.videoPlan(id, signal), Math.min(context.timeoutMs ?? UNCLEAR_MS, left()), life.signal);
    if (!life.alive) return { kind: 'stopped' };
    if (left() <= 0) return { kind: 'unknown', code: 'client:no_end' };
    if (read.ok) {
      // A read is never older than what is known: versions only grow.
      if (read.value.version >= plan.version) plan = read.value;
      continue;
    }
    if (read.kind === 'api' && read.status === 404) return { kind: 'unknown', code: 'client:plan_gone' };
    if (read.kind === 'api' && read.status === 403) {
      context.forbidden?.();
      return { kind: 'forbidden' };
    }
  }
  return { kind: 'finished', plan };
}

/**
 * The group's line for an apply's result for `cameraId`, or null when there is none to show (not sent while the
 * server isn't answering, a 403 whose session check decides, or a page that went). `requested` is what the plan asked
 * for and `before` what the preview read from the camera.
 */
export function applyLine(result: ApplyResult, cameraId: string, requested: ReadonlyMap<VideoField, unknown>,
  before: ReadonlyMap<VideoField, unknown>): OutcomeLine | null {
  switch (result.kind) {
    case 'finished': {
      const outcome = result.plan.value.outcomes.find((each) => each.camera_id === cameraId);
      return outcome ? stateLine(outcome, requested, before) : unknownLine('client:plan_gone');
    }
    case 'refused':
      return refusalLine(result.status, result.code);
    case 'unknown':
      return unknownLine(result.code);
    default:
      return null;
  }
}
