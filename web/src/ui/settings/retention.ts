// Asking first before a change that may shorten retention (api.md "Retention estimate"): the
// change goes to `POST /retention-previews`, which estimates what the server's clean-up would then delete; the person
// confirms with the server's figures, and `POST /retention-previews/{id}/apply` makes exactly that change through its
// write. There is no sheet only when the estimate is complete and nothing goes: then the change is applied at once.
//
// A `RetentionFlow` is one **attempt** (the principle): made when the person presses the control, from
// what they saw then (`made`, the effect the control showed). It owns its Idempotency-Keys, its answers and the step
// its sheet shows, and nothing else ever updates it.
// - Each proposal is built from the newest items, checked against what the person saw as a PUT is: a field the
//   change touches that moved elsewhere is the row's conflict line and nothing is estimated.
// - Anything that would change what it applies is compared with what the person confirmed (or, before they confirmed
//   anything, with what the control showed when pressed), and any difference asks again with the new figures, a zero
//   estimate included; it never applies by itself. That covers the estimate's answer (what the change does is worked
//   out again from the items as they are then, and estimated again when it differs), a 412 on the
//   estimate (read again and built again, once; a failed read ends the attempt), a 409 `stale_preview` or 404
//   on the apply (estimated again) and Try Again on an estimate with no answer (resumed with its key only
//   while the proposal is the one sent, otherwise estimated anew).
// - 429 on the estimate: the server is busy estimating others; it says so and offers Try Again. Nothing is saved.
// - No answer: both are actions with an Idempotency-Key, sent once more with the same key; an apply still unclear reads
//   the item and says what the server has. An estimate can take about 40 seconds (api.md), so it waits
//   `ESTIMATE_MS` for its answer.
// - Dismissed (Cancel): dead. A request already out still says how it ended, but nothing more is sent from it, the
//   engine's same-key replay included.
import type { Control, RetentionApplied } from '../../lib/sw/control';
import type { RetentionChange, RetentionEstimate, RetentionPreview } from '../../lib/sw/api';
import { action, sameValue, type Baseline, type Change, type EngineContext, type Fields, type Invocation, type ItemView, type Outcome } from './engine';
import { retentionChange, type Target } from './recording';
import { shortDate } from './people';

export type RetentionClient = Pick<Control, 'retentionPreview' | 'applyRetention'>;

/** Where a retention change is now. */
export type RetentionStep<T> =
  /**
   * Something goes, the estimate is incomplete, or what it does isn't what the person last saw or confirmed: the sheet
   * asks with these figures, and `shows` (the list the proposal was made from, when the plan has one). `again` when
   * asked again after something it depends on changed.
   */
  | { readonly kind: 'ask'; readonly preview: RetentionPreview; readonly again: boolean; readonly shows?: readonly string[] }
  /** Made: the items the write returned. */
  | { readonly kind: 'saved'; readonly items: RetentionApplied }
  /** 429: the server is busy estimating other changes. Nothing was changed; Try Again estimates again. */
  | { readonly kind: 'busy' }
  /** The estimate had no answer, even sent again with its key. Nothing was changed. */
  | { readonly kind: 'not-estimated' }
  /**
   * The sheet was closed (Cancel) while a request was out, and its answer would have asked again or applied: nothing
   * more is started from it, and nothing was changed.
   */
  | { readonly kind: 'ended' }
  /** What the change does kept changing while it was estimated: nothing was changed. */
  | { readonly kind: 'changing' }
  /** Anything else, as a write's outcome: a conflict, a refusal, an unclear apply, offline, stopped. */
  | { readonly kind: 'outcome'; readonly outcome: Outcome<T> };

/**
 * A change ready to estimate: its body, and what it does in a form to compare (`effect`), with the list a sheet shows
 * for it (`shows`), from the items as they are now.
 */
type Proposal = { readonly kind: 'ready'; readonly body: RetentionChange; readonly effect: string; readonly shows?: readonly string[] };

/** What a retention change needs from the page: how to build it, and what to do with its answers. */
export type RetentionPlan<T> = {
  /** The change's body from the newest items, or the outcome when it can't be built (a conflict, gone). */
  readonly propose: () => Proposal | { readonly kind: 'outcome'; readonly outcome: Outcome<T> };
  /** After a 412 on the estimate: read what the change is built on again. Null when read, or the outcome that ends the attempt. */
  readonly refresh: () => Promise<Outcome<T> | null>;
  /** The apply's answer: the items its write made. */
  readonly applied: (items: RetentionApplied) => void;
  /** After an apply with no answer: what the server has now. */
  readonly unclear: () => Promise<Outcome<T>>;
};

/** Whether the estimate says nothing goes and is complete: then there is no sheet. Unknown events are not nothing. */
export function nothingGoes(estimate: RetentionEstimate): boolean {
  return estimate.incomplete.length === 0 && estimate.cameras.every((camera) =>
    camera.events === 0 && camera.streams.every((stream) => stream.recorded_us === 0 && stream.bytes === 0));
}

/** An estimate's figures, to compare with those the person confirmed: what goes, never when it was worked out. */
function figures(estimate: RetentionEstimate): string {
  return JSON.stringify([estimate.cameras, estimate.incomplete]);
}

const failed = <T>(status: number, code: string, message: string): RetentionStep<T> =>
  ({ kind: 'outcome', outcome: { kind: 'refused', status, code, message } });

/** How long an estimate is waited for (api.md: about 40 seconds for a large change), each time it is sent. */
export const ESTIMATE_MS = 90_000;
/** How many times an estimate is made again because what the change does moved while it was out. */
const MOVES = 3;

const sameBody = (a: RetentionChange, b: RetentionChange) => sameValue(a, b);

/** One retention change, from its estimate to its apply: one attempt. */
export class RetentionFlow<T> {
  private preview: RetentionPreview | null = null;
  /** The proposal the current preview was estimated from. */
  private proposal: Proposal | null = null;
  /** What the person last confirmed: the effect and the figures their sheet showed. */
  private confirmed: { readonly effect: string; readonly figures: string } | null = null;
  /** Cancel closed the sheet: nothing more is sent from this attempt. */
  private dismissed = false;
  /** An apply was sent. */
  private sent = false;
  /** Asked again once: every later sheet of this attempt says so, a timed-out replacement's included. */
  private again = false;
  /** An estimate sent whose answer never came: Try Again asks about it again, with its key, while its proposal holds. */
  private unresolved: { readonly invocation: Invocation; readonly proposal: Proposal } | null = null;

  /**
   * `made`: what the change does as the control showed it when pressed (a proposal's `effect`). Absent, the first
   * proposal's effect is taken.
   */
  constructor(private readonly client: RetentionClient, private readonly context: EngineContext, private readonly plan: RetentionPlan<T>,
    private made?: string) {}

  /** Whether the sheet was closed: then nothing more is sent from this attempt. */
  get ended(): boolean {
    return this.dismissed;
  }

  /** Whether an apply was sent: only then can a dismissed attempt have changed something, and have an outcome to say. */
  get wrote(): boolean {
    return this.sent;
  }

  /**
   * Estimates the change. When it is complete, nothing goes and it does what the person saw, it is applied at once (no
   * sheet); after a confirmation, when the effect and figures are those confirmed. Otherwise the step asks. `again`
   * marks an estimate made because the last one went stale.
   */
  async estimate(again = false): Promise<RetentionStep<T>> {
    if (again) this.again = true;
    this.preview = null;
    for (let tries = 0, moves = 0; ;) {
      if (this.dismissed) return { kind: 'ended' };
      const now = this.plan.propose();
      if (now.kind === 'outcome') {
        this.unresolved = null;
        return now;
      }
      this.made ??= now.effect;
      // Try Again resumes the estimate with no answer only while it is still the change to make.
      const resumed = this.unresolved && sameBody(this.unresolved.proposal.body, now.body) && this.unresolved.proposal.effect === now.effect ? this.unresolved : null;
      if (this.unresolved && !resumed) this.again = true;
      this.unresolved = null;
      const proposal = resumed?.proposal ?? now;
      const body = proposal.body;
      const outcome = await action({ ...this.context, timeoutMs: ESTIMATE_MS }, (key, signal) => this.client.retentionPreview(body, key, signal),
        { ...(resumed ? { resume: resumed.invocation } : {}), halt: () => this.dismissed });
      if (this.dismissed) return { kind: 'ended' };
      if ((outcome.kind === 'unclear' || outcome.kind === 'pending') && outcome.invocation) this.unresolved = { invocation: outcome.invocation, proposal };
      switch (outcome.kind) {
        case 'done': {
          // What the change does, from the items as they are now: the server estimated the list it was sent, so a
          // different one is estimated again.
          const after = this.plan.propose();
          if (after.kind === 'outcome') return after;
          if (after.effect !== proposal.effect) {
            if (++moves >= MOVES) return { kind: 'changing' };
            this.again = true;
            continue;
          }
          this.preview = outcome.value;
          this.proposal = proposal;
          return this.decide();
        }
        case 'refused':
          if (outcome.status === 429) return { kind: 'busy' };
          if (outcome.status === 412 && tries++ === 0) {
            // Read again and built again; a failed read ends the attempt, never sending the old body again.
            const ended = await this.plan.refresh();
            if (ended) return { kind: 'outcome', outcome: ended };
            continue;
          }
          return failed(outcome.status, outcome.code, outcome.message);
        case 'unclear':
        case 'pending':
          return { kind: 'not-estimated' };
        case 'forbidden':
        case 'offline':
        case 'stopped':
          return { kind: 'outcome', outcome: { kind: outcome.kind } };
        default:
          return { kind: 'not-estimated' };
      }
    }
  }

  /** An estimate in: applied at once only when it changes nothing the person saw or confirmed; otherwise asked. */
  private decide(): Promise<RetentionStep<T>> | RetentionStep<T> {
    const preview = this.preview!;
    const proposal = this.proposal!;
    const confirmed = this.confirmed;
    const same = confirmed
      ? proposal.effect === confirmed.effect && figures(preview.estimate) === confirmed.figures
      : proposal.effect === this.made && nothingGoes(preview.estimate);
    if (same) return this.send();
    const again = this.again || (confirmed ? true : proposal.effect !== this.made);
    if (again) this.again = true;
    return { kind: 'ask', preview, again, ...(proposal.shows ? { shows: proposal.shows } : {}) };
  }

  /**
   * The sheet was closed: a request already out still says how it ended, but nothing more is sent from this attempt.
   */
  dismiss(): void {
    this.dismissed = true;
  }

  /** The person confirmed the sheet: applies the change it showed. */
  async apply(): Promise<RetentionStep<T>> {
    if (!this.preview || !this.proposal) return this.estimate(true);
    this.confirmed = { effect: this.proposal.effect, figures: figures(this.preview.estimate) };
    return this.send();
  }

  private async send(): Promise<RetentionStep<T>> {
    const preview = this.preview;
    if (!preview) return this.estimate(true);
    this.sent = true;
    const outcome = await action(this.context, (key, signal) => this.client.applyRetention(preview.id, key, signal), { halt: () => this.dismissed });
    switch (outcome.kind) {
      case 'done':
        this.plan.applied(outcome.value);
        return { kind: 'saved', items: outcome.value };
      case 'refused':
        // What the person decided on changed, or the preview expired: estimate again and ask again, unless the
        // sheet was closed meanwhile: then the attempt ends there.
        if ((outcome.status === 409 && outcome.code === 'stale_preview') || outcome.status === 404) {
          return this.dismissed ? { kind: 'ended' } : this.estimate(true);
        }
        if (outcome.status === 429) return { kind: 'busy' };
        return failed(outcome.status, outcome.code, outcome.message);
      case 'unclear':
      case 'pending':
        return { kind: 'outcome', outcome: await this.plan.unclear() };
      case 'forbidden':
      case 'offline':
      case 'stopped':
        return { kind: 'outcome', outcome: { kind: outcome.kind } };
      default:
        return { kind: 'outcome', outcome: await this.plan.unclear() };
    }
  }
}

/**
 * The plan for a change to one target's item (the defaults, a preset or a camera) made from `baseline`: built on the
 * writer's newest item with its version, unless a field the change touches is no longer as the person saw it.
 * `effect` says what the change does to an item value, as the items it depends on are now (empty by default).
 */
export function itemPlan<T>(target: Target, writer: ItemView<T>, baseline: Baseline<T>, change: Change<T>, fields: Fields<T>,
  effect: (value: T) => string = () => ''): RetentionPlan<T> {
  const seen = baseline.seen ?? baseline.value;
  return {
    propose: () => {
      const current = writer.item;
      if (!current) return { kind: 'outcome', outcome: { kind: 'gone' } };
      const keys = [...change.fields, ...(change.depends ?? [])];
      const movedKeys = keys.filter((key) => !sameValue(fields(current.value, key), fields(seen, key)));
      if (movedKeys.length) return { kind: 'outcome', outcome: { kind: 'conflict', current, wanted: change.apply(seen), moved: movedKeys } };
      return { kind: 'ready', body: retentionChange(target, change.apply(current.value), current.version), effect: effect(current.value) };
    },
    refresh: async () => {
      const read = await writer.readAgain();
      if (read === 'gone') return { kind: 'gone' };
      return read ? null : { kind: 'conflict', current: null, wanted: change.apply(seen), moved: [] };
    },
    applied: (items) => {
      const mine = target.kind === 'defaults' ? items[0] : items.find((item) => item.id === target.id);
      if (mine) writer.observe({ version: mine.version, value: mine.value as T });
    },
    unclear: async () => ({ kind: 'unclear', observed: await writer.readAgain() }),
  };
}

// --- Words for the sheet ------------------------------------------------------------------------------------------

const HOUR_US = 3_600_000_000;

/** "about 192 hours", "about 1 hour", "about 40 minutes". */
function hoursWords(us: number): string {
  if (us >= HOUR_US) {
    const hours = Math.round(us / HOUR_US);
    return hours === 1 ? 'about 1 hour' : `about ${hours} hours`;
  }
  const minutes = Math.max(1, Math.round(us / 60_000_000));
  return minutes === 1 ? 'about 1 minute' : `about ${minutes} minutes`;
}

/** What the sheet lists for one camera. */
type CameraLines = { readonly cameraId: string; readonly lines: readonly string[] };

/**
 * The estimate in the sheet's words: per camera and stream about how many hours and which dates, and about how
 * many events with their pictures, or that events can't be counted now. A camera with nothing to go says so.
 */
export function estimateLines(estimate: RetentionEstimate, timeZone: string): CameraLines[] {
  return estimate.cameras.map((camera) => {
    const lines: string[] = [];
    let mainDays: string | null = null;
    for (const stream of camera.streams) {
      if (stream.recorded_us === 0 && stream.bytes === 0) continue;
      const days = stream.first_us != null && stream.last_us != null
        ? (() => {
          const from = shortDate(stream.first_us, estimate.at_us, timeZone);
          const to = shortDate(stream.last_us, estimate.at_us, timeZone);
          return from === to ? from : `${from} – ${to}`;
        })()
        : null;
      const name = stream.stream === 'main' ? 'Main stream' : 'Sub stream';
      if (stream.stream === 'sub' && days !== null && days === mainDays) lines.push(`${name}: ${hoursWords(stream.recorded_us)}, the same days`);
      else lines.push(`${name}: ${hoursWords(stream.recorded_us)} of footage${days ? `, ${days}` : ''}`);
      if (stream.stream === 'main') mainDays = days;
    }
    const events = camera.events;
    if (events === null || events === undefined) lines.push('Events can’t be counted now.');
    else if (events > 0) lines.push(events === 1 ? 'About 1 event, with its pictures' : `About ${events} events, with their pictures`);
    if (!lines.length) lines.push('Nothing of its footage goes.');
    return { cameraId: camera.camera_id, lines };
  });
}

/**
 * The line for each location the estimate couldn't count: "“Disk Two 2TB” isn't connected, so footage this
 * camera recorded there isn't counted."
 */
export function incompleteLines(estimate: RetentionEstimate, cameras: number): string[] {
  const whose = cameras === 1 ? 'this camera' : 'these cameras';
  return estimate.incomplete.map((location) => location.reason === 'away'
    ? `“${location.name}” isn’t connected, so footage ${whose} recorded there isn’t counted. It goes too once the drive is back.`
    : `Footage on “${location.name}” is being checked, so footage ${whose} recorded there isn’t counted.`);
}

/** What a 429 from the estimate says (the row's line, or the sheet's). */
export const BUSY = 'The server is busy working out what other changes delete, so nothing was changed.';
/** What an estimate with no answer says. */
export const NOT_ESTIMATED = 'Couldn’t find out what this change deletes, so nothing was changed.';
/** While the estimate is being worked out (it can take a while for months of footage). */
export const ESTIMATING = 'Working out what this change deletes…';
/** What a change that kept changing on another device while it was estimated says. */
export const CHANGING = 'Changed on another device while this was worked out, so nothing was changed.';
/** An attempt whose sheet was closed while its apply was out, which then went stale: nothing more was started. */
export const ENDED = 'Nothing was changed. Something it depended on changed on another device, and the confirmation was closed.';
/** Above a sheet asked again after a stale preview. */
export const ASKED_AGAIN = 'Something this change depends on changed on another device, so the server worked it out again.';
