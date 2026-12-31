// The runs of a camera's Camera video group: each stream's plan sheet, Apply to Camera,
// following the plan to its outcome, and what the server's save of Applied values as the camera's own did. The server
// makes that save itself as it verifies them; only a save it didn't make over a change elsewhere
// (`changed_since`) is offered again, through the review. A review's Save as Own Values is the plan's own save on the
// server (POST /video-plans/{id}/save-own), which checks the addresses and any newer apply
// itself. Kept out of the component so its order of events can be tested with fake servers and clocks; the group shows
// what it holds and hears `changed` whenever that moves.
//
// A run belongs to a scope inside the camera page's: leaving the page ends it, so a plan held in a sheet is never
// applied and a late answer acts on nothing.
import type { Camera, Item_for_VideoPlan, OwnSave, Profile, Setting } from '../../lib/sw/api';
import {
  addressFields, fieldKeys, fieldTitle, fieldValues, ownVideoChange, previewReadBack, requestedSettings, sideBySide, valueText, withoutRead, withRead,
  type OutcomeLine, type ReadBacks, type VideoField,
} from './camera-video';
import { sameValue, type Baseline, type EngineContext, type FieldKey, type Item, type ItemWriter } from './engine';
import { leafKey, settingsFields } from './fields';
import { REASONS, REFUSALS, type RowLine } from './lines';
import type { Scope } from './scope';
import { applyLine, applyPlan, previewPlan, saveOwnPlan, type ApplyResult, type PlanClient, type PreviewResult } from './video-plan-run';
import { capital } from '../words';

/** The line of an own-value save; `saved` when the values were saved. */
type OwnLine = RowLine & { readonly saved?: boolean };

/** What a stream's row shows of its last apply: the outcome (or that it is running) and its own-value save. */
export type StreamLines = { readonly outcome?: OutcomeLine | 'applying'; readonly own?: OwnLine };

/** One sheet and the plan it applies: its scope, its writer and the baseline the person reviewed. */
export type Run = {
  readonly stream: Profile;
  readonly scope: Scope;
  readonly writer: ItemWriter<Camera>;
  baseline: Baseline<Camera> | null;
  settings: Setting[];
  /** Apply to Camera was taken for this sheet: it sends its plan once, however often it is activated. */
  claimed: boolean;
  /** The policy leaves its own-value save touches, once applied. */
  fields: readonly FieldKey[];
  /** The camera's management and stream addresses the plan was verified on: the save holds only for them. */
  hardware: unknown;
  /** Its own-value save is out: Change… on its stream waits. */
  saving: boolean;
  /** A newer run, or a new address, took its place: it saves nothing more and writes no line. */
  retired: boolean;
  /** The plan the server saved (or reviewed) its values for: a review's save goes through it. */
  plan: string | null;
};

/** What a plan's values were verified on: the camera's management address and stream addresses (not its name). */
const hardwareOf = (camera: Camera | undefined) => (camera ? { management: camera.management ?? null, endpoints: camera.endpoints } : null);

/**
 * A review of an own-value save: every value the save writes, on each stream
 * it writes (a time server on both), with the camera's own value there now and the applied one.
 */
export type OwnReview = {
  readonly stream: Profile;
  readonly rows: readonly { readonly stream: Profile; readonly title: string; readonly now: string; readonly yours: string }[];
};

type Retired = 'replaced' | 'address' | 'unknown';
const RETIRED: Readonly<Record<Retired, string>> = {
  replaced: 'Not saved as this camera’s own camera video values: a later change to the camera replaced them.',
  address: 'Not saved as this camera’s own camera video values: the camera’s address changed after they were applied.',
  unknown: 'Not saved as this camera’s own camera video values: the camera may have changed since; check before saving.',
};

/** The line of a retry that waits for a newer overlapping apply. */
const WAITING: OwnLine = { tone: 'slow', text: 'Waiting for the other change to finish before these are saved as this camera’s own camera video values.' };

const SAVED_TEXT = 'Saved as this camera’s own camera video values too.';
const NOT_OWN = 'The camera has the new values, but they weren’t saved as this camera’s own camera video values:';
const CHANGED_MEANWHILE = 'The camera has the new values, but this camera’s settings were changed on another device meanwhile, so they aren’t saved as its own camera video values yet.';
const KEPT = 'Not saved as this camera’s own camera video values: kept what was there.';
const UNREAD = 'The camera has the new values, but this camera’s settings were changed on another device meanwhile and the server couldn’t be read to show what is there now, so they aren’t saved as its own camera video values yet.';
const NOT_OWN_YET = 'not set as its own';
const UNTOLD = 'The camera has the new values, but the server didn’t say whether it saved them as this camera’s own camera video values.';

/** A save the server refused (`not_saved`), in words: the camera gone, the server busy, or the check's reason. */
function notSavedText(save: Extract<OwnSave, { result: 'not_saved' }>): string {
  if (save.code === 'not_found') return `${NOT_OWN} the camera isn’t on the server any more.`;
  if (save.code === 'rate_limited' || save.code === 'unavailable') return `${NOT_OWN} the server was too busy to save them.`;
  const message = save.message?.trim().replace(/\.$/, '');
  const why = (save.reason && Object.hasOwn(REASONS, save.reason) ? REASONS[save.reason] : null)
    ?? (Object.hasOwn(REFUSALS, save.code) ? REFUSALS[save.code] : null)
    ?? (message ? `${capital(message)}.` : null);
  return `${NOT_OWN} the server didn’t accept them${why ? `. ${why}` : '.'}`;
}

export class VideoRuns {
  #read: ReadBacks = {};
  /** The addresses the read-backs were read on: a move clears the streams it affects. */
  #readOn: ReturnType<typeof hardwareOf> = null;
  /** The review open now, with the run and the server's item it showed. */
  #review: (OwnReview & { readonly run: Run; readonly current: Item<Camera> }) | null = null;
  /** Each stream's pending review: what its line's Review Changes shows. */
  readonly #pending = new Map<Run, Item<Camera>>();
  /** Runs whose save met a change elsewhere when the server couldn't be read: Try Again reads it before anything else. */
  readonly #unread = new Set<Run>();
  #lines: Partial<Record<Profile, StreamLines>> = {};
  /** The run whose line each stream shows, for Save as Own Values after a refused save. */
  #runs: Partial<Record<Profile, Run>> = {};
  /**
   * Older runs whose retry waits for newer overlapping applies: the applies they wait for, and the
   * own line each would show now.
   */
  readonly #waiting = new Map<Run, { readonly newer: Set<Run>; line: OwnLine | undefined }>();
  /** Every run whose scope is alive: each hears of mirror changes. */
  readonly #live = new Set<Run>();
  #ended = false;

  constructor(private readonly deps: {
    readonly cameraId: string;
    readonly plans: PlanClient;
    readonly engine: EngineContext;
    /** A camera writer in `context`, or null while the camera isn't known. */
    readonly writer: (context: EngineContext) => ItemWriter<Camera> | null;
    readonly canWrite: () => boolean;
    /** What the group shows moved. */
    readonly changed: () => void;
    readonly now?: () => number;
  }) {}

  get readBack(): ReadBacks {
    return this.#read;
  }

  get lines(): Partial<Record<Profile, StreamLines>> {
    return this.#lines;
  }

  /** The own-value review open now, or null. */
  get reviewing(): OwnReview | null {
    return this.#review ? { stream: this.#review.stream, rows: this.#review.rows } : null;
  }

  /** An apply is running on some stream: Change… waits. */
  get busy(): boolean {
    return Object.values(this.#lines).some((lines) => lines?.outcome === 'applying');
  }

  #now(): number {
    return this.deps.now?.() ?? Date.now();
  }

  #set(stream: Profile, lines: StreamLines) {
    this.#lines = { ...this.#lines, [stream]: lines };
    this.deps.changed();
  }

  #setRead(read: ReadBacks) {
    this.#read = read;
    this.deps.changed();
  }

  /** Change…: a run for a new sheet on `stream`, inside `parent` (the page's scope). Null when nothing may start. */
  open(stream: Profile, parent: Scope): Run | null {
    if (this.#ended || !this.deps.canWrite() || this.busy || this.saving(stream)) return null;
    const scope = parent.child();
    const writer = this.deps.writer(scope.context(this.deps.engine));
    if (!writer) {
      scope.end();
      return null;
    }
    const run: Run = { stream, scope, writer, baseline: null, settings: [], claimed: false, fields: [], hardware: null, saving: false, retired: false, plan: null };
    this.#live.add(run);
    scope.onEnd(() => this.#live.delete(run));
    return run;
  }

  /** The stream's own-value save is out: its Change… waits until it has finished or failed with its line. */
  saving(stream: Profile): boolean {
    return !!this.#runs[stream]?.saving;
  }

  /**
   * The camera as the mirror has it now: every live run's writer hears of it (never moving a baseline). A run whose
   * values were verified on other addresses than the camera has now can't save them as its own any more (a rename can).
   */
  observe(item: Item<Camera>) {
    for (const run of this.#live) run.writer.observe(item);
    const now = hardwareOf(item.value);
    // Read-backs belong to the addresses they were read on: a stream's address takes its own, the management address
    // both streams'. The outcome lines stay.
    const was = this.#readOn;
    if (was && now) {
      const management = !sameValue(was.management, now.management);
      const gone = (['main', 'sub'] as const).filter((stream) => management || !sameValue(was.endpoints[stream], now.endpoints[stream]));
      if (gone.length) this.#setRead(Object.fromEntries(Object.entries(this.#read).filter(([stream]) => !gone.includes(stream as Profile))));
    }
    if (was) this.#readOn = now;
    for (const run of new Set([...Object.values(this.#runs), ...this.#waiting.keys()])) {
      if (run && run.hardware && !run.retired && !sameValue(run.hardware, now)) this.#retire(run, 'address');
    }
  }

  /** Whether `run` may still write its stream's lines: it is the stream's latest, not retired, and its page is open. */
  #current(run: Run): boolean {
    return this.#runs[run.stream] === run && !run.retired && run.scope.alive;
  }

  /**
   * A newer run or a new address took `run`'s place: its scope ends (an own-value save out is abandoned, its late
   * answer ignored) and its retry goes; its line says why, unless its values were saved.
   */
  #retire(run: Run, why: Retired, say = false) {
    if (run.retired) return;
    const shown = this.#runs[run.stream] === run;
    const lines = this.#lines[run.stream];
    this.#waiting.delete(run);
    const wasSaving = run.saving;
    run.retired = true;
    run.saving = false;
    run.scope.end();
    this.#pending.delete(run);
    this.#unread.delete(run);
    if (this.#review?.run === run) this.#review = null;
    if (shown && (say || wasSaving || (lines?.own && !lines.own.saved))) this.#set(run.stream, { ...lines, own: { tone: 'slow', text: RETIRED[why] } });
    else this.deps.changed();
  }

  /** The sheet's Preview: the baseline is taken now, and the plan targets the version the person is looking at. */
  async preview(run: Run, wanted: Setting[]): Promise<PreviewResult> {
    const baseline = run.writer.begin();
    run.baseline = baseline;
    run.settings = wanted;
    const result = await previewPlan(run.scope.context(this.deps.engine), this.deps.plans, {
      targets: [{ camera_id: this.deps.cameraId, version: baseline.version }],
      stream: run.stream,
      settings: wanted,
    });
    if (result.kind === 'plan' && run.scope.alive) this.#record(run, (read) => withRead(read, run.stream, previewReadBack(result.plan, this.deps.cameraId), this.#now()));
    return result;
  }

  /**
   * Records what `run` read from the camera, only while the camera has the addresses the run read it on: a late
   * answer for old addresses puts nothing back.
   */
  #record(run: Run, read: (known: ReadBacks) => ReadBacks) {
    const now = run.writer.begin().value;
    if (this.#addressMoved(run, now)) return;
    this.#readOn ??= hardwareOf(now);
    this.#setRead(read(this.#read));
  }

  /** Apply to Camera: the stream's row follows the plan to its end, then what the server's own save of Applied values did. */
  async apply(run: Run, plan: Item_for_VideoPlan): Promise<void> {
    // Claimed before anything is sent: a second activation (a double click, Enter twice) does nothing.
    if (run.claimed || !run.scope.alive || !this.deps.canWrite()) return;
    run.claimed = true;
    const stream = run.stream;
    const settings = requestedSettings(plan);
    run.fields = ownVideoChange(stream, settings).fields;
    // The run this one follows on its stream, and any on the other stream whose values it changes, wait for its
    // outcome: their retries would save values the camera may no longer have, but only a write
    // retires them.
    const overlaps = (other: Run) => other !== run && !other.retired && (other.stream === stream || other.fields.some((field) => run.fields.includes(field)));
    for (const other of new Set([...Object.values(this.#runs), ...this.#waiting.keys()])) {
      if (other && overlaps(other)) this.#suspend(other, run);
    }
    this.#runs = { ...this.#runs, [stream]: run };
    this.#set(stream, { outcome: 'applying' });
    const requested = fieldValues(plan.value.request.settings);
    const before = previewReadBack(plan, this.deps.cameraId);
    const result: ApplyResult = await applyPlan(run.scope.context(this.deps.engine), this.deps.plans, plan.id);
    const line = applyLine(result, this.deps.cameraId, requested, before);
    const current = this.#current(run);
    if (current) {
      this.#set(stream, { outcome: line ?? undefined });
      this.#learn(run, line, requested, before);
    }
    // The runs waiting for this one hear its outcome once its own line is written.
    this.#settleWaits(run, line);
    if (!current || line?.kind !== 'applied') {
      run.scope.end();
      return;
    }
    // From here the save holds only for the addresses the plan was verified on (the ones the person reviewed): the
    // change depends on them, so the engine never sends it on another camera's addresses; a mirror delivery with new
    // addresses retires its retry. Never earlier: the outcome is always shown.
    run.hardware = hardwareOf(run.baseline?.value);
    // The server saved them already, as it verified them: its answer is the line.
    run.settings = settings;
    run.plan = plan.id;
    return this.#serverSaved(run, result.kind === 'finished' ? this.#ownSaveOf(result.plan) : null);
  }

  /**
   * What the server's own save did with `run`'s verified values. Saved, refused or untold ends the run; a moved address
   * retires it; a change elsewhere reads what the server has and offers its review.
   */
  async #serverSaved(run: Run, save: OwnSave | null) {
    switch (save?.result) {
      case 'saved':
        this.#showOwn(run, { tone: 'info', text: SAVED_TEXT, saved: true });
        break;
      case 'address_changed':
        return this.#retire(run, 'address', true);
      case 'superseded':
        return this.#retire(run, 'replaced', true);
      case 'changed_since':
        return this.#readFirst(run, false);
      case 'not_saved':
        this.#showOwn(run, { tone: 'bad', text: notSavedText(save) });
        break;
      default:
        this.#showOwn(run, { tone: 'bad', text: UNTOLD });
    }
    run.scope.end();
  }

  /** This camera's `own_save` in `plan`, or null. */
  #ownSaveOf(plan: Item_for_VideoPlan): OwnSave | null {
    return plan.value.outcomes.find((each) => each.camera_id === this.deps.cameraId)?.own_save ?? null;
  }

  /**
   * The review's Save as Own Values: the plan's own save on the
   * server, against the camera version the review showed. A version moved since is read and reviewed again; a newer
   * apply or a moved address ends the run with its line; nothing left to review reads the plan to say what happened.
   */
  async #saveReviewed(run: Run, current: Item<Camera>) {
    const plan = run.plan;
    if (!plan) return;
    run.saving = true;
    this.#set(run.stream, { ...this.#lines[run.stream], own: undefined });
    const result = await saveOwnPlan(run.scope.context(this.deps.engine), this.deps.plans, plan, this.deps.cameraId, current.version);
    if (!this.#current(run)) return;
    run.saving = false;
    const again = (text: string) => {
      this.#pending.set(run, current);
      this.#showOwn(run, { tone: 'bad', text, action: { label: 'Review Changes', kind: 'review' } });
    };
    switch (result.kind) {
      case 'done':
        return this.#serverSaved(run, this.#ownSaveOf(result.plan));
      case 'refused':
        if (result.status === 412) return this.#readFirst(run);
        if (result.code === 'superseded') return this.#retire(run, 'replaced', true);
        if (result.code === 'stale_plan') return this.#retire(run, 'address', true);
        if (result.code === 'conflict') {
          const read = await this.deps.plans.videoPlan(plan);
          if (!this.#current(run)) return;
          return this.#serverSaved(run, read.ok ? this.#ownSaveOf(read.value) : null);
        }
        return again(`${NOT_OWN} the server didn’t accept them${Object.hasOwn(REFUSALS, result.code) ? `. ${REFUSALS[result.code]}` : '.'}`);
      case 'offline':
      case 'unclear':
        // A save that may have been made is asked about again by the next attempt: a server that made it answers that
        // there is nothing left to review, and the plan says it saved.
        return again(`${NOT_OWN} the server stopped answering.`);
      default:
        this.#pending.set(run, current);
        this.#showOwn(run, { tone: 'slow', text: CHANGED_MEANWHILE, action: { label: 'Review Changes', kind: 'review' } });
    }
  }

  /** `older` waits for `newer`'s apply: its retry is held back, its line says so. */
  #suspend(older: Run, newer: Run) {
    const shown = this.#runs[older.stream] === older;
    const wait = this.#waiting.get(older) ?? { newer: new Set<Run>(), line: shown ? this.#lines[older.stream]?.own : undefined };
    wait.newer.add(newer);
    this.#waiting.set(older, wait);
    if (this.#review?.run === older) this.#review = null;
    if (shown && wait.line?.action) this.#set(older.stream, { ...this.#lines[older.stream], own: WAITING });
  }

  /**
   * `newer`'s apply ended with `line`. Applied or Undone wrote the camera: the runs waiting for it are retired. Not
   * known may have: they are retired, saying so. Not sent wrote nothing: once nothing else holds them they come back,
   * if the camera's addresses still match the ones they were verified on.
   */
  #settleWaits(newer: Run, line: OutcomeLine | null) {
    for (const [older, wait] of [...this.#waiting]) {
      if (!wait.newer.has(newer)) continue;
      if (line?.kind === 'applied' || line?.kind === 'undone') this.#retire(older, 'replaced');
      else if (line?.kind !== 'not-sent') this.#retire(older, 'unknown');
      else {
        wait.newer.delete(newer);
        if (wait.newer.size) continue;
        this.#waiting.delete(older);
        if (older.hardware && !sameValue(older.hardware, hardwareOf(older.writer.begin().value))) this.#retire(older, 'address', true);
        else this.#restore(older, wait.line);
      }
    }
  }

  /**
   * A waiting run comes back as its stream's run, with the line it would show now. On its own stream it follows the
   * newer run's Not sent line.
   */
  #restore(run: Run, line: OwnLine | undefined) {
    this.#runs = { ...this.#runs, [run.stream]: run };
    if (line) this.#set(run.stream, { ...this.#lines[run.stream], own: line });
    else this.deps.changed();
  }

  /** What the outcome tells about the camera's values: each value keeps its own time. */
  #learn(run: Run, line: OutcomeLine | null, requested: ReadonlyMap<VideoField, unknown>, before: ReadonlyMap<VideoField, unknown>) {
    const stream = run.stream;
    // Checked against the addresses first: values read on old addresses are never recorded.
    if (line?.kind === 'applied') this.#record(run, (read) => withRead(read, stream, requested, this.#now()));
    else if (line?.kind === 'undone') this.#record(run, (read) => withRead(read, stream, before, this.#now()));
    else if (line?.kind === 'not-known' || line?.again) this.#setRead(withoutRead(this.#read, stream, requested.keys()));
  }

  /** Shows `line` as the run's own line; a retry offered while a newer overlapping apply is out waits for its outcome. */
  #showOwn(run: Run, line: OwnLine | undefined) {
    const wait = this.#waiting.get(run);
    if (wait) wait.line = line;
    this.#set(run.stream, { ...this.#lines[run.stream], own: wait && line?.action ? WAITING : line });
  }

  /** Whether `camera`'s addresses the run's save depends on differ from the ones it was verified on. */
  #addressMoved(run: Run, camera: Camera): boolean {
    const verified = run.baseline?.value;
    if (!verified) return false;
    return addressFields(run.stream).some((key) => !sameValue(settingsFields(camera, key), settingsFields(verified, key)));
  }

  /**
   * Try Again after a save whose 412 couldn't be read, or the server's `changed_since`: reads what the server has, then
   * offers its review (opened at once when the person asked); nothing is sent.
   */
  async #readFirst(run: Run, open = true) {
    run.saving = true;
    this.#set(run.stream, { ...this.#lines[run.stream], own: undefined });
    const read = await run.writer.readAgain();
    if (!this.#current(run)) return;
    run.saving = false;
    if (read === 'gone') {
      this.#unread.delete(run);
      this.#showOwn(run, { tone: 'slow', text: `${NOT_OWN} the camera isn’t on the server any more.` });
      return run.scope.end();
    }
    if (read && this.#addressMoved(run, read.value)) return this.#retire(run, 'address', true);
    if (read) {
      this.#unread.delete(run);
      this.#pending.set(run, read);
      this.#showOwn(run, { tone: 'slow', text: CHANGED_MEANWHILE, action: { label: 'Review Changes', kind: 'review' } });
      // The review opens at once, unless a newer overlapping apply is out: then its line offers it once that is done.
      if (open && !this.#waiting.has(run)) this.#openReview(run);
      return;
    }
    // Its Try Again reads again first, and saves nothing before a review.
    this.#unread.add(run);
    this.#showOwn(run, { tone: 'slow', text: UNREAD, action: { label: 'Try Again', kind: 'try-again' } });
  }

  /**
   * Review Changes: every value the save writes, from the change's own fields, on each stream it writes, with the
   * camera's own value there now beside the applied one; nothing is sent.
   */
  #openReview(run: Run) {
    const current = this.#pending.get(run);
    if (!current) return;
    const other: Profile = run.stream === 'main' ? 'sub' : 'main';
    const rows: { stream: Profile; title: string; now: string; yours: string }[] = [];
    for (const stream of [run.stream, other]) {
      for (const [field, value] of fieldValues(run.settings)) {
        const keys = fieldKeys(field);
        if (!keys.some((key) => run.fields.includes(leafKey(stream, key)))) continue;
        const own = fieldValues(current.value.settings[stream] ?? []);
        // Two values that read alike are written out exactly.
        const [now, yours] = own.has(field) ? sideBySide(field, own.get(field), value) : [ownNowText(current.value, stream, field), valueText(field, value) ?? ''];
        rows.push({ stream, title: fieldTitle(field), now, yours });
      }
    }
    this.#review = { stream: run.stream, rows, run, current };
    this.deps.changed();
  }

  /**
   * The review closed: Save as Own Values saves the applied values on the item the review showed (a change since then is
   * reviewed again); Cancel keeps what the server has, and the run is done.
   */
  async closeReview(use: boolean): Promise<void> {
    const review = this.#review;
    this.#review = null;
    this.deps.changed();
    if (!review || !this.#current(review.run)) return;
    this.#pending.delete(review.run);
    if (use && this.deps.canWrite()) return this.#saveReviewed(review.run, review.current);
    this.#set(review.run.stream, { ...this.#lines[review.run.stream], own: { tone: 'info', text: KEPT } });
    review.run.scope.end();
  }

  /** The own-value line's action, only for the stream's run, while it holds: Review Changes, or Try Again's read. */
  ownAction(stream: Profile) {
    const run = this.#runs[stream];
    if (!run || !this.#current(run) || run.saving || this.#waiting.has(run) || !this.deps.canWrite()) return;
    if (this.#pending.has(run)) this.#openReview(run);
    else if (this.#unread.has(run)) void this.#readFirst(run);
  }

  /**
   * The group went (its page, or the camera dropped from the catalog while the route stays open): every scope it holds
   * ends, so nothing more is sent and late answers act on nothing; nothing new starts.
   */
  end() {
    this.#ended = true;
    this.#review = null;
    for (const run of [...this.#live]) run.scope.end();
  }

  /** Preview Again: the stream's old line goes (a fresh sheet follows, never the old plan). */
  forget(stream: Profile) {
    this.#set(stream, { ...this.#lines[stream], outcome: undefined });
  }
}

/** A review's Now when the camera has no whole own value of `field` on `stream`; a size with one side set names that side. */
function ownNowText(camera: Camera, stream: Profile, field: VideoField): string {
  const leaves = camera.settings[stream] ?? [];
  if (field === 'size') {
    const side = (key: string) => leaves.find((leaf) => leaf.key === key)?.value;
    const [width, height] = [side('width'), side('height')];
    if (width !== undefined && width !== null) return `width ${String(width)}, height ${NOT_OWN_YET}`;
    if (height !== undefined && height !== null) return `height ${String(height)}, width ${NOT_OWN_YET}`;
  }
  return NOT_OWN_YET;
}
