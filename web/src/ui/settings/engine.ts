// The Settings save engine: every write a Settings page makes goes through one of the
// adapters here, so another admin's change is never overwritten unseen and an unclear outcome never pretends to know.
// Plain TypeScript with no component and no DOM, so it is tested against the API's fixtures without a browser.
//
// - The writer keeps two things apart: the **authoritative item** (version and value from the server, through
//   `observe` or a write's answer) and what the person set while writes are out (`shown`). A PUT is only ever built
//   from an authoritative item, and its `If-Match` is that item's version.
// - An edit starts from a **baseline** (`ItemWriter.begin`): the authoritative version and value, what the person saw,
//   and which of this writer's own writes were still out then (their returned values count as what the person saw).
// - A **change** names the fields it touches (and any it depends on) and applies itself to a value.
// - Each item has one write in flight at a time. At send time the newest authoritative item is taken; when a field the
//   change touches or depends on is no longer as the person saw it, it is a conflict and nothing is sent.
// - A 412 takes the current item (the mirror's when it is newer than what was sent, otherwise a read) and compares
//   again: a single-field row is sent once more; a form, a multi-field change or one that replaces a write-only value
//   goes to review.
// - 422, 409 and 400 are refusals with the server's code; 403 asks the session to check access again; no answer
//   in `UNCLEAR_MS`, a dropped connection or a 5xx after sending is **unclear**, said at once, and the item is read to
//   show what the server has now. A reconnected event socket proves nothing about a request.
// - An accepted save's first send, sent requests and their confirming reads belong to the sign-in. Page and sheet
//   lifetimes govern progress, confirmations and retries. The sign-in owns the shared queues and off-page notices.
// - Nothing a write-only value was typed into outlives the write: the writer keeps only field keys and what the server
//   returned once a write settles, and outcomes name a replaced write-only field instead of carrying it.
import { actionKey, FULL_SIGN_IN, type Result } from '../../lib/sw/control';
import type { WriteSession } from './write-session';

/** A versioned item as the API gives it: what an `If-Match` names, and its value. */
export type Item<T> = { readonly version: number; readonly value: T };

/** A field of an item's value, named so two values can be compared field by field (`Fields`). */
export type FieldKey = string;

/** Reads one field of a value for comparison. Recording leaves are named by stream and key, grants by camera ID. */
export type Fields<T> = (value: T, key: FieldKey) => unknown;

/**
 * What an edit started from: the authoritative version and value, what the person saw (`seen`, the value
 * with this writer's own writes still out applied; the value itself when absent), the writes of this writer that were
 * out then (`mine`), and for a row with a source the versions of the items it inherits from (`deps`, by a name the
 * section chooses). Never moved by a change that arrives while the edit is open.
 */
export type Baseline<T> = {
  readonly version: number;
  readonly value: T;
  readonly seen?: T;
  readonly mine?: readonly number[];
  readonly deps?: Readonly<Record<string, number>>;
};

/** One change to an item: the fields it touches, any it depends on, and how it applies to a value. */
export type Change<T> = {
  /** An explicit retry is only sent while its page remains open. */
  readonly retry?: boolean;
  /** This change sets values the confirming read cannot check. */
  readonly unverifiable?: boolean;
  readonly fields: readonly FieldKey[];
  /** Fields the change does not write but whose value it assumed; compared like touched fields. */
  readonly depends?: readonly FieldKey[];
  readonly apply: (value: T) => T;
  /**
   * A form's save, or a change that replaces a write-only value (a secret, a receiver): never sent again on its own
   * after a 412, and never built on an item changed elsewhere; the person reviews it. A change of more than one
   * field is reviewed the same way.
   */
  readonly review?: boolean;
  /**
   * One row's value written to several fields (a Recording row's leaf on both streams, the Record pop-up's two
   * modes): compared field by field like a single-field row, so a change elsewhere to any
   * other field is sent once more after a 412 and a change to one of these is the row's conflict line, never a review.
   */
  readonly row?: boolean;
  /**
   * The write-only fields this change replaces (a password, a receiver's secret). Such a change is reviewed like a
   * form, and its outcomes carry these fields hidden (`ReplaceAdapter.hide`) and named in `replaced`, never their
   * values. The writer needs `hide` to save one.
   */
  readonly replaces?: readonly FieldKey[];
  /**
   * A change the person confirmed with figures (a shorter retention, 4.2). The figures hold only for the versions of
   * the items the row inherits from that produced them (`deps`; the baseline's when absent): before the PUT and before
   * a resend, any difference, an item added to or taken out of the map included, reads the figures again with `check`.
   * Different figures ask again; a failed read asks to check again, and nothing is sent.
   */
  readonly confirmed?: {
    readonly impact: unknown;
    readonly check: (signal: AbortSignal) => Promise<Result<unknown>>;
    readonly deps?: Readonly<Record<string, number>>;
  };
};

/** How long a write waits for its answer before it is unclear. */
export const UNCLEAR_MS = 10_000;
/** How long a write may take before its row says it is saving (no spinner unless it takes more than a second). */
export const SLOW_MS = 1_000;

/** What happened to a write. The words for each are in `lines.ts`. */
export type Outcome<T> =
  /** Saved: `item` is what the server returned, which may differ from what was sent. */
  | { readonly kind: 'saved'; readonly item: Item<T> }
  /** Deleted by this writer. */
  | { readonly kind: 'deleted' }
  /**
   * Not made: a field it touches (`moved`) was changed elsewhere. `current` is the server's item, null when it
   * couldn't be read.
   */
  | { readonly kind: 'conflict'; readonly current: Item<T> | null; readonly wanted: T; readonly moved: readonly FieldKey[] }
  /**
   * Not made: changed on another device while it was being edited, and this change is reviewed field by field.
   * `wanted` has the write-only fields the change replaces hidden; `replaced` names them.
   */
  | { readonly kind: 'review'; readonly current: Item<T>; readonly wanted: T; readonly replaced: readonly FieldKey[] }
  /**
   * Not sent: the items it inherits from changed and the confirmed figures are different now. `impact` is the new
   * figures and `deps` the versions they came from (a new confirmation records them); `impact` is null, with no
   * `deps`, when they couldn't be read: "Couldn't check what this changes.".
   */
  | { readonly kind: 'reconfirm'; readonly impact: unknown; readonly deps?: Readonly<Record<string, number>> }
  /** The item is gone: deleted or retired on another device. */
  | { readonly kind: 'gone' }
  /** Refused (422, 409, 400, or 403 for want of a full sign-in) with the server's code and message, and its reason when it gave one. */
  | { readonly kind: 'refused'; readonly status: number; readonly code: string; readonly message: string; readonly reason?: string }
  /** 403: the session is checked again; what it allows decides what the page shows. */
  | { readonly kind: 'forbidden' }
  /**
   * No answer: what the server has now when the item could be read (`observed`), `gone` when it is not there, null
   * when it couldn't be read yet (it is read again when the event socket is back; `Progress` says what it found).
   */
  | { readonly kind: 'unclear'; readonly observed: Item<T> | 'gone' | null }
  /** Not sent: the server isn't answering, and nothing is queued. */
  | { readonly kind: 'offline' }
  /** The page closed or the sign-in ended. The calling page has no outcome to display. */
  | { readonly kind: 'stopped' };

/**
 * What a row hears while a write is out, as it happens: `saving` once it has taken `SLOW_MS`, `unclear` as soon as
 * it times out or fails unclearly (before the follow-up read), and `read` when a later read (after the event socket
 * came back) found what the server has.
 */
export type Progress<T> =
  | { readonly kind: 'saving' }
  | { readonly kind: 'unclear' }
  | { readonly kind: 'read'; readonly observed: Item<T> | 'gone' };

/** Whether `a` and `b` hold the same JSON value; key order in objects does not matter. */
export function sameValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((item, i) => sameValue(item, b[i]));
  const ak = Object.keys(a as object).filter((k) => (a as Record<string, unknown>)[k] !== undefined);
  const bk = Object.keys(b as object).filter((k) => (b as Record<string, unknown>)[k] !== undefined);
  return ak.length === bk.length &&
    ak.every((k) => sameValue((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

/** The fields among `keys` whose values differ between `a` and `b`. */
function changedFields<T>(fields: Fields<T>, a: T, b: T, keys: readonly FieldKey[]): FieldKey[] {
  return keys.filter((key) => !sameValue(fields(a, key), fields(b, key)));
}

/** Whether two maps of versions name the same items at the same versions. */
function sameDeps(a: Readonly<Record<string, number>>, b: Readonly<Record<string, number>>): boolean {
  const names = Object.keys(a);
  return names.length === Object.keys(b).length && names.every((name) => b[name] === a[name]);
}

/**
 * A cancellation boundary for a sign-in, page, or sheet. Ending it aborts requests using its signal.
 */
export class Lifetime {
  readonly #abort = new AbortController();
  readonly #ends = new Set<() => void>();

  get alive(): boolean {
    return !this.#abort.signal.aborted;
  }

  /** Aborted when the lifetime ends. */
  get signal(): AbortSignal {
    return this.#abort.signal;
  }

  end(): void {
    if (!this.alive) return;
    this.#abort.abort();
    for (const run of [...this.#ends]) run();
    this.#ends.clear();
  }

  /** Runs `run` when the lifetime ends (at once if it has). */
  onEnd(run: () => void): () => void {
    if (!this.alive) {
      run();
      return () => {};
    }
    this.#ends.add(run);
    return () => { this.#ends.delete(run); };
  }
}

/** A lifetime that never ends, for writers made outside Settings (and tests). */
const FOREVER = new Lifetime();

type Failure = Exclude<Result<unknown>, { ok: true }>;
const TIMED_OUT: Failure = { ok: false, kind: 'network', message: 'No answer in time.' };

/** A failure whose outcome is unknown: no answer, a dropped connection, or a 5xx (or an unreadable reply) after sending. */
export function unclearFailure(result: Failure): boolean {
  if (result.kind === 'network') return true;
  const status = result.kind === 'api' ? result.status : result.status;
  return status === undefined || status >= 500;
}

/**
 * Races `request` against `ms`: no answer by then counts as a dropped connection, and so does `stop` aborting first.
 * The late answer is ignored. Nothing is sent when `stop` has aborted already.
 */
export async function answered<R>(request: (signal: AbortSignal) => Promise<Result<R>>, ms = UNCLEAR_MS, stop?: AbortSignal): Promise<Result<R>> {
  if (stop?.aborted) return TIMED_OUT as Result<R>;
  const abort = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stopped: (() => void) | undefined;
  const late = new Promise<Result<R>>((done) => {
    const give = () => {
      abort.abort();
      done(TIMED_OUT as Result<R>);
    };
    timer = setTimeout(give, ms);
    if (stop) {
      if (stop.aborted) give();
      stopped = give;
      stop.addEventListener('abort', give);
    }
  });
  try {
    return await Promise.race([request(abort.signal).catch(() => TIMED_OUT as Result<R>), late]);
  } finally {
    clearTimeout(timer);
    if (stopped) stop?.removeEventListener('abort', stopped);
  }
}

function refusal(result: Failure): Outcome<never> | null {
  if (result.kind !== 'api') return null;
  // Needing a full sign-in is no loss of access: the page and what was typed in it stay, under the sheet that asks for one.
  const signInFully = result.error.reason === FULL_SIGN_IN;
  if (result.status === 403 && !signInFully) return { kind: 'forbidden' };
  if (signInFully || result.status === 409 || result.status === 422 || result.status === 400) {
    return { kind: 'refused', status: result.status, code: result.error.code, message: result.error.message, ...reasonOf(result) };
  }
  return null;
}

/** Whether the server answered that this person may not: a 403, but not one that asks for a full sign-in. */
export const isForbidden = (result: Failure): boolean => refusal(result)?.kind === 'forbidden';

/** The server's reason for a refusal, when it gave one (capability refusal_reasons.v1): kept only as a string. */
function reasonOf(result: Failure): { readonly reason?: string } {
  const reason = result.kind === 'api' ? result.error.reason : undefined;
  return typeof reason === 'string' ? { reason } : {};
}

/** Where an item is edited and how to identify an unsaved change. */
export type WriteTarget = {
  readonly key: string;
  readonly href: string;
  readonly setting: string;
  readonly name?: string;
  /** Exact paths using this item. Defaults to the notice link. */
  readonly pages?: readonly string[];
};

export type WriteNotice = WriteTarget & { readonly unclear?: boolean };

export class ItemQueue {
  pending: Promise<unknown> | null = null;
  settled: number | 'deleted' | undefined;

  run<R>(run: () => Promise<R>): Promise<R> {
    const result = this.pending ? this.pending.then(run) : run();
    const pending = result.catch(() => undefined);
    this.pending = pending;
    void pending.then(() => {
      if (this.pending === pending) this.pending = null;
    });
    return result;
  }

}

/** What every writer and action is told: whether it may send now, what a 403 does, and its lifetime. */
export type EngineContext = {
  /** False while the event socket is down: nothing is sent and nothing is queued. */
  readonly connected: () => boolean;
  /** False while this person may not change the server's settings (not an admin, or access being checked): nothing is sent. */
  readonly allowed?: () => boolean;
  /** A 403: refresh the session and decide from it, so one refused operation is not taken as demotion. */
  readonly forbidden?: () => void;
  /** The page or sheet a writer or action belongs to. Forever when absent. */
  readonly lifetime?: () => Lifetime;
  /** The authorized sign-in, shared across Settings pages. Falls back to the page lifetime when absent. */
  readonly writeSession?: () => WriteSession;
  /** Runs `run` each time the event socket is back after being down; returns how to stop. */
  readonly reconnected?: (run: () => void) => () => void;
  /** How long a write waits for its answer; `UNCLEAR_MS` by default. */
  readonly timeoutMs?: number;
};

/** Why nothing may be sent now, or null when it may. */
function blocked(context: EngineContext, life: Lifetime): { readonly kind: 'stopped' } | { readonly kind: 'offline' } | null {
  if (!life.alive || context.allowed?.() === false) return { kind: 'stopped' };
  if (!context.connected()) return { kind: 'offline' };
  return null;
}

/** Calls `progress` with `saving` after `SLOW_MS`, until the outcome or `unclear` is known, while `life` lasts. */
function reporter<T>(progress: ((step: Progress<T>) => void) | undefined, life: Lifetime) {
  let open = true;
  const timer = progress ? setTimeout(() => { if (open && life.alive) progress({ kind: 'saving' }); }, SLOW_MS) : undefined;
  return {
    unclear() {
      if (!open || !life.alive) return;
      open = false;
      clearTimeout(timer);
      progress?.({ kind: 'unclear' });
    },
    done() {
      open = false;
      clearTimeout(timer);
    },
  };
}
type Reporter = ReturnType<typeof reporter>;

/** Replace and delete for one item (4.6 rows Replace and Delete). */
export type ReplaceAdapter<T> = {
  readonly target?: WriteTarget;
  /** Translates adapter versions that differ from the mirror's (camera order hashes). */
  readonly mirrorVersion?: (version: number) => number;
  /** GET the item. A 404 means it is gone. `signal` aborts it when the writer's lifetime ends. */
  readonly read: (signal?: AbortSignal) => Promise<Result<Item<T>>>;
  /** PUT the whole value with `If-Match` of `version`. */
  readonly write: (value: T, version: number, signal: AbortSignal) => Promise<Result<Item<T>>>;
  /** DELETE with `If-Match` of `version`, for items that can be deleted. */
  readonly remove?: (version: number, signal: AbortSignal) => Promise<Result<unknown>>;
  /** Reads a field for comparison. */
  readonly fields: Fields<T>;
  /** The mirror's copy of the item, when the mirror carries it: a 412 uses it when it is newer than what was sent. */
  readonly mirrored?: () => Item<T> | null;
  /** The versions of the items rows inherit from now, by the names baselines record them under (`Baseline.deps`). */
  readonly deps?: () => Readonly<Record<string, number>>;
  /**
   * `value` with the write-only fields `keys` put back as the server shows them (set or not, never a value): what an
   * outcome and the writer's history carry. Needed with `secrets`, and to save a change that `replaces` a field.
   */
  readonly hide?: (value: T, keys: readonly FieldKey[]) => T;
  /**
   * The item's write-only fields (a receiver's secrets, a password), always hidden from what outcomes and the history
   * keep, whatever change was saved; a change touching one is reviewed like a form and names it in `replaced`.
   */
  readonly secrets?: readonly FieldKey[];
};

/**
 * One of this writer's own writes, as the history keeps it: the fields it touched, the version it was sent against and
 * the item the server returned. Never the change itself, so nothing typed into a write-only field is kept after the
 * write settles.
 */
type Own<T> = { readonly seq: number; readonly fields: readonly FieldKey[]; sent?: number; returned?: Item<T> };
/** A write out (sent or queued): its history entry, and the change while it is needed to send and to show it. */
type Out<T> = { readonly own: Own<T>; readonly change: Change<T> };
/** How many settled writes are remembered for baselines this writer didn't begin; an open edit's are kept as long as it is. */
const KEEP_OWN = 32;
/** How many times the figures are read again when the items they follow keep moving during the read. */
const FIGURE_READS = 3;

/** An unclear outcome whose item is read again when the event socket is back (`ItemWriter.unsettled`). */
type Due<T> = {
  readonly progress?: (step: Progress<T>) => void;
  /** A read for it is out. */
  reading: boolean;
  /** The event socket came back while that read was out: read again if it fails. */
  again: boolean;
};

/** What `ItemWriter.exclusive` hands its section: the item to read, observe and begin an edit from, never to write. */
export type ItemView<T> = {
  readonly item: Item<T> | null;
  readonly shown: Item<T> | null;
  readonly observe: (item: Item<T>) => void;
  readonly begin: (deps?: Readonly<Record<string, number>>) => Baseline<T>;
  readonly readAgain: () => Promise<Item<T> | 'gone' | null>;
};

/**
 * One item's writes, in order, one in flight at a time. A page makes one per item it edits and keeps
 * it while the page is open; `observe` tells it the item the page sees now (from the mirror or a read). It belongs to
 * the lifetime its context gives when it is made.
 */
export class ItemWriter<T> {
  private readonly queue: ItemQueue;
  private readonly session?: WriteSession;
  private readonly requestLife: Lifetime;
  /** The authoritative item: from `observe`, a read or a write the server answered. Null when unknown or gone. */
  private known: Item<T> | null;
  /** Writes out (sent or queued), in order: what the person set, shown until each settles. */
  private out: Out<T>[] = [];
  /** This writer's recent writes, for baselines begun while they were out. */
  private own: Own<T>[] = [];
  private seq = 0;
  /**
   * The edits begun here that are still open (their baselines still held), with the count of writes made before each
   * began: their history is kept for as long as they are open.
   */
  private readonly open = new Set<WeakRef<Baseline<T>>>();
  private readonly began = new WeakMap<Baseline<T>, number>();
  private readonly life: Lifetime;
  /** An unclear outcome whose read failed: read again when the event socket is back. */
  private due: Due<T> | null = null;
  private stopListening: (() => void) | null = null;

  constructor(private readonly adapter: ReplaceAdapter<T>, private readonly context: EngineContext, known: Item<T> | null = null) {
    if (adapter.secrets?.length && !adapter.hide) throw new Error('An item with write-only fields needs the adapter’s hide.');
    this.known = known;
    this.session = context.writeSession?.();
    this.queue = (adapter.target && this.session?.queue(adapter.target)) ?? new ItemQueue();
    this.life = context.lifetime?.() ?? FOREVER;
    this.requestLife = this.session?.life ?? this.life;
    this.life.onEnd(() => {
      this.out = [];
      this.settleDue();
    });
  }

  /** The item as the row shows it: the authoritative item with the person's writes still out applied to it. */
  get shown(): Item<T> | null {
    if (!this.known) return null;
    if (!this.out.length) return this.known;
    return { version: this.known.version, value: this.out.reduce((value, out) => out.change.apply(value), this.known.value) };
  }

  /** The authoritative item: what the server last said. */
  get item(): Item<T> | null {
    return this.known;
  }

  /** Whether a write is in flight or queued. */
  get busy(): boolean {
    return this.out.length > 0;
  }

  /** The item read again or changed in the mirror: a newer version replaces what is known. Never moves a baseline. */
  observe(item: Item<T>): void {
    if (!this.life.alive || !this.requestLife.alive) return;
    this.advance(item);
  }

  private advance(item: Item<T> | 'gone'): void {
    if (item === 'gone') {
      this.known = null;
      this.queue.settled = 'deleted';
    } else if (!this.known || item.version > this.known.version) this.known = item;
  }

  /**
   * Starts an edit: the authoritative item, what the person sees now, and the versions of the items a row
   * inherits from. The history the edit refers to is kept for as long as the page holds the baseline.
   */
  begin(deps?: Readonly<Record<string, number>>): Baseline<T> {
    const known = this.known;
    const shown = this.shown;
    if (!known || !shown) throw new Error('An edit began before the item was known.');
    const baseline: Baseline<T> = {
      version: known.version,
      value: known.value,
      seen: shown.value,
      mine: this.out.map((out) => out.own.seq),
      ...(deps ? { deps } : {}),
    };
    this.began.set(baseline, this.seq);
    this.open.add(new WeakRef(baseline));
    return baseline;
  }

  /**
   * Saves `change` made from `baseline`, after any write already queued for this item. `progress` hears `saving` and
   * `unclear` as they happen, and a later read's result.
   */
  save(baseline: Baseline<T>, change: Change<T>, progress?: (step: Progress<T>) => void, setting?: string): Promise<Outcome<T>> {
    if (change.replaces?.length && !this.adapter.hide) throw new Error('A change that replaces a write-only value needs the adapter’s hide.');
    const stop = this.blocked();
    if (stop) return Promise.resolve(stop);
    const own: Own<T> = { seq: ++this.seq, fields: [...change.fields] };
    const out: Out<T> = { own, change };
    this.out.push(out);
    this.own.push(own);
    this.prune();
    const report = reporter(progress, this.life);
    const target = this.noticeTarget(setting);
    const run = this.queue.run(async () => {
      const outcome = await this.send(baseline, change, own, report, progress);
      if (outcome.kind === 'unclear' && outcome.observed && outcome.observed !== 'gone' &&
        !change.unverifiable && !this.replaced(change).length &&
        !changedFields(this.adapter.fields, outcome.observed.value, change.apply(baseline.seen ?? baseline.value), change.fields).length) {
        this.recordVersion(outcome.observed.version);
        return this.finish(outcome, undefined);
      }
      return this.finish(outcome, !change.retry || own.sent !== undefined ? target : undefined);
    });
    return run.finally(() => {
      report.done();
      this.out = this.out.filter((each) => each !== out);
    });
  }

  /**
   * Runs `run` in this item's queue: after the writes already queued, and before any queued after it. A retention
   * change's estimate, confirmation and apply run this way, so one item has one confirmation open at a time and its
   * apply follows the item's other saves.
   *
   * Safe by construction, for any caller:
   * - Its place in the queue ends with this writer's lifetime: a section still queued then never starts (it resolves
   *   `stopped`), and what is queued behind a section never waits past the end, even for one that never finishes.
   * - `run` is handed an `ItemView`: the item to read, observe and begin an edit from, with no `save`, `remove` or
   *   `exclusive`, so it can't queue work behind itself and wait for it forever. It must not use the writer itself.
   */
  exclusive<R>(run: (item: ItemView<T>) => Promise<R>): Promise<R | { readonly kind: 'stopped' }> {
    const writer = this;
    const view: ItemView<T> = {
      get item() { return writer.item; },
      get shown() { return writer.shown; },
      observe: (item) => this.observe(item),
      begin: (deps) => this.begin(deps),
      readAgain: () => this.readAgain(),
    };
    return this.queue.run(async () => {
      const stopped = { kind: 'stopped' } as const;
      if (!this.life.alive) return stopped;
      let off = () => {};
      const ended = new Promise<typeof stopped>((done) => { off = this.life.onEnd(() => done(stopped)); });
      try {
        return await Promise.race([run(view), ended]);
      } finally {
        off();
      }
    });
  }

  /**
   * Deletes the item from `baseline` (4.6 Delete): `deleted` when this writer deleted it, `gone` when it was deleted
   * elsewhere. A 412 without `current_version` is always read, to tell gone from changed.
   */
  remove(baseline: Baseline<T>, progress?: (step: Progress<T>) => void): Promise<Outcome<T>> {
    const remove = this.adapter.remove;
    if (!remove) throw new Error('This item can’t be deleted.');
    const stop = this.blocked();
    if (stop) return Promise.resolve(stop);
    const report = reporter(progress, this.life);
    const target = this.noticeTarget();
    const run = this.queue.run(async () => {
      const outcome = await this.sendRemove(remove, baseline, report, progress);
      const confirmed = outcome.kind === 'gone' || (outcome.kind === 'unclear' && outcome.observed === 'gone');
      return this.finish(outcome, confirmed ? undefined : target);
    });
    return run.finally(() => report.done());
  }

  private async sendRemove(remove: NonNullable<ReplaceAdapter<T>['remove']>, baseline: Baseline<T>, report: Reporter,
    progress: ((step: Progress<T>) => void) | undefined): Promise<Outcome<T>> {
    const stop = this.blocked();
    if (stop) return stop;
    const currentItem = this.known;
    const sent = currentItem?.version ?? baseline.version;
    if (!this.explained(baseline.version, sent)) {
      return { kind: 'conflict', current: currentItem, wanted: this.public(baseline.value), moved: [] };
    }
    const result = await answered((signal) => remove(sent, signal), this.context.timeoutMs, this.requestLife.signal);
    if (!this.requestLife.alive) return { kind: 'stopped' };
    if (result.ok) {
      this.advance('gone');
      this.settleDue();
      return { kind: 'deleted' };
    }
    if (result.kind === 'api' && result.status === 404) {
      this.advance('gone');
      return { kind: 'gone' };
    }
    if (result.kind === 'api' && result.status === 412) {
      const version = result.error.current_version;
      // Without current_version the mirror's copy can't tell gone from changed: always read.
      const current = version === null || version === undefined ? await this.read(this.requestLife, true) : await this.current(version, sent);
      if (!this.requestLife.alive) return { kind: 'stopped' };
      if (current === 'gone') {
        this.advance('gone');
        return { kind: 'gone' };
      }
      if (current) this.advance(current);
      return { kind: 'conflict', current, wanted: this.public(baseline.value), moved: [] };
    }
    return this.failed(result, report, progress);
  }

  private blocked(accepted = false) {
    if (!this.requestLife.alive) return { kind: 'stopped' as const };
    if (!accepted || !this.session) return blocked(this.context, this.life);
    if (!this.session.allowed()) return { kind: 'forbidden' as const };
    return this.context.connected() ? null : { kind: 'offline' as const };
  }

  private recordVersion(version: number): void {
    this.queue.settled = this.adapter.mirrorVersion?.(version) ?? version;
  }

  private noticeTarget(setting?: string): WriteTarget | undefined {
    const target = this.adapter.target;
    if (!target) return undefined;
    const itemName = (this.known?.value as { name?: unknown } | null)?.name;
    const name = target.name ?? (typeof itemName === 'string' ? itemName : undefined);
    return name || setting ? { ...target, setting: setting ?? target.setting, ...(name ? { name } : {}) } : target;
  }

  private finish(outcome: Outcome<T>, target: WriteTarget | undefined): Outcome<T> {
    const open = this.life.alive && this.requestLife.alive;
    if (!open && target && this.session?.life.alive &&
      ['refused', 'conflict', 'review', 'unclear', 'gone', 'forbidden', 'offline'].includes(outcome.kind)) {
      this.session.unsaved(outcome.kind === 'unclear' ? { ...target, unclear: true } : target);
    }
    return open ? outcome : { kind: 'stopped' };
  }

  /** Drops history no open edit refers to, beyond the last `KEEP_OWN` writes. */
  private prune() {
    let floor = this.seq - KEEP_OWN + 1;
    for (const ref of this.open) {
      const baseline = ref.deref();
      if (!baseline) {
        this.open.delete(ref);
        continue;
      }
      floor = Math.min(floor, (this.began.get(baseline) ?? this.seq) + 1, ...(baseline.mine ?? []));
    }
    if (this.own[0] && this.own[0].seq < floor) this.own = this.own.filter((own) => own.seq >= floor);
  }

  private keys(change: Change<T>): FieldKey[] {
    return [...change.fields, ...(change.depends ?? [])];
  }

  /** What the person saw for `key`: the value their own write still out at `begin` returned, or what was shown. */
  private expected(baseline: Baseline<T>, key: FieldKey): unknown {
    const mine = baseline.mine ?? [];
    const latest = this.own.filter((own) => mine.includes(own.seq) && own.fields.includes(key)).at(-1);
    if (latest?.returned) return this.adapter.fields(latest.returned.value, key);
    return this.adapter.fields(baseline.seen ?? baseline.value, key);
  }

  /** The fields the change touches or depends on that are no longer as the person saw them in `current`. */
  private moved(baseline: Baseline<T>, change: Change<T>, current: Item<T>): FieldKey[] {
    return this.keys(change).filter((key) => !sameValue(this.adapter.fields(current.value, key), this.expected(baseline, key)));
  }

  /**
   * Whether `to` came from `from` through this writer's own writes alone: nothing changed elsewhere in between. A write
   * the server answered without a new version (it changed nothing) is no step.
   */
  private explained(from: number, to: number): boolean {
    let version = from;
    for (let steps = 0; version !== to && steps <= this.own.length; steps++) {
      const next = this.own.find((own) => own.sent === version && own.returned && own.returned.version !== version)?.returned?.version;
      if (next === undefined) return false;
      version = next;
    }
    return version === to;
  }

  /** The write-only fields the change replaces: those it names, and the adapter's it touches. */
  private replaced(change: Change<T>): FieldKey[] {
    const secrets = this.adapter.secrets ?? [];
    return [...new Set([...(change.replaces ?? []), ...change.fields.filter((key) => secrets.includes(key))])];
  }

  /** `value` as outcomes and the history may keep it: every write-only field hidden. */
  private public(value: T, change?: Change<T>): T {
    const keys = [...new Set([...(this.adapter.secrets ?? []), ...(change ? this.replaced(change) : [])])];
    return keys.length && this.adapter.hide ? this.adapter.hide(value, keys) : value;
  }

  /** What the person wanted, as an outcome may carry it: the write-only fields hidden. */
  private wanted(baseline: Baseline<T>, change: Change<T>): T {
    return this.public(change.apply(baseline.seen ?? baseline.value), change);
  }

  private review(baseline: Baseline<T>, change: Change<T>, current: Item<T>): Outcome<T> {
    return { kind: 'review', current, wanted: this.wanted(baseline, change), replaced: this.replaced(change) };
  }

  /**
   * Before sending a confirmed change: its figures hold only for the versions that produced them (`figures.deps`).
   * When the versions now differ, the figures are read again, and again while the versions move during the read;
   * different figures ask again, and a failed read asks to check again.
   */
  private async reconfirm(change: Change<T>, figures: { deps: Readonly<Record<string, number>> }): Promise<Outcome<T> | null> {
    const confirmed = change.confirmed;
    const versions = this.adapter.deps;
    if (!confirmed || !versions) return null;
    for (let reads = 0; ; reads++) {
      const now = versions();
      if (sameDeps(figures.deps, now)) return null;
      if (reads >= FIGURE_READS) return { kind: 'reconfirm', impact: null };
      if (this.blocked()?.kind === 'stopped') return { kind: 'stopped' };
      const read = await answered((signal) => confirmed.check(signal), this.context.timeoutMs, this.life.signal);
      if (!this.life.alive) return { kind: 'stopped' };
      if (!read.ok) return { kind: 'reconfirm', impact: null };
      // The versions moved while the figures were read: they are for versions that are gone, so read them again.
      if (!sameDeps(now, versions())) continue;
      if (!sameValue(read.value, confirmed.impact)) return { kind: 'reconfirm', impact: read.value, deps: now };
      figures.deps = now;
    }
  }

  private async send(baseline: Baseline<T>, change: Change<T>, own: Own<T>, report: Reporter,
    progress: ((step: Progress<T>) => void) | undefined): Promise<Outcome<T>> {
    const review = change.review === true || (change.fields.length !== 1 && change.row !== true) || this.replaced(change).length > 0;
    const figures = { deps: change.confirmed?.deps ?? baseline.deps ?? {} };
    let retryConflict: Outcome<T> | undefined;
    for (let attempt = 0; ; attempt++) {
      if (!this.life.alive && retryConflict) return retryConflict;
      const accepted = attempt === 0 && !change.retry;
      const stop = this.blocked(accepted);
      if (stop) return stop;
      const current = this.known;
      if (!current) return { kind: 'gone' };
      const moved = this.moved(baseline, change, current);
      // A reviewed change is built only on what the person saw, or on what this writer's own writes made of it; once
      // the item is known to have changed elsewhere it is reviewed, whatever fields moved.
      if (review && (moved.length || !this.explained(baseline.version, current.version))) return this.review(baseline, change, current);
      if (moved.length) return { kind: 'conflict', current, wanted: this.wanted(baseline, change), moved };
      if (change.confirmed && this.adapter.deps) {
        const again: Outcome<T> | null = !this.life.alive && !sameDeps(figures.deps, this.adapter.deps())
          ? { kind: 'reconfirm', impact: null } : await this.reconfirm(change, figures);
        if (!this.life.alive && retryConflict) return retryConflict;
        if (again) {
          if (!this.life.alive && accepted) return { kind: 'conflict', current: this.known, wanted: this.wanted(baseline, change), moved: [] };
          return again;
        }
        const stopped = this.blocked(accepted);
        if (stopped) return stopped;
      }
      // Built from the authoritative item, with its version.
      const value = change.apply(current.value);
      own.sent = current.version;
      const result = await answered((signal) => this.adapter.write(value, current.version, signal), this.context.timeoutMs, this.requestLife.signal);
      if (!this.requestLife.alive) return { kind: 'stopped' };
      if (result.ok) {
        own.returned = { version: result.value.version, value: this.public(result.value.value) };
        this.advance(result.value);
        this.recordVersion(result.value.version);
        // A newer save settles an earlier unclear outcome: its late read is never shown over this.
        this.settleDue();
        return { kind: 'saved', item: result.value };
      }
      if (result.kind === 'api' && result.status === 404) {
        this.advance('gone');
        return { kind: 'gone' };
      }
      if (result.kind !== 'api' || result.status !== 412) return this.failed(result, report, progress);
      // A 412 settles the attempt. Compare with the current item only while the page can still retry or show a review.
      if (!this.life.alive) return { kind: 'conflict', current: null, wanted: this.wanted(baseline, change), moved: [] };
      const halt = this.blocked();
      if (halt) return halt;
      const now = await this.current(result.error.current_version ?? null, current.version);
      if (!this.requestLife.alive) return { kind: 'stopped' };
      if (now === 'gone') {
        this.advance('gone');
        return { kind: 'gone' };
      }
      if (!now) return { kind: 'conflict', current: null, wanted: this.wanted(baseline, change), moved: [] };
      this.advance(now);
      const newest = this.known ?? now;
      if (review) return this.review(baseline, change, newest);
      const changed = this.moved(baseline, change, newest);
      const conflict = { kind: 'conflict', current: newest, wanted: this.wanted(baseline, change), moved: changed } as const;
      if (changed.length || attempt > 0 || !this.life.alive) return conflict;
      retryConflict = conflict;
      // Untouched fields changed: sent once more on the current item (the loop takes it), with nothing shown.
    }
  }

  /** The current item after a 412: the mirror's when it is newer than what was sent, otherwise a read. */
  private async current(currentVersion: number | null, sentVersion: number): Promise<Item<T> | 'gone' | null> {
    const mirrored = this.adapter.mirrored?.();
    if (mirrored && mirrored.version > sentVersion && (currentVersion === null || mirrored.version >= currentVersion)) return mirrored;
    return this.read(this.requestLife, true);
  }

  /**
   * A sent write can read back while the sign-in lasts and the socket is up. A page read still needs page access.
   */
  private async read(life = this.life, sent = false, stop?: AbortSignal): Promise<Item<T> | 'gone' | null> {
    if (!life.alive || !this.context.connected() || (!sent && this.context.allowed?.() === false)) return null;
    const read = await answered((signal) => this.adapter.read(signal), this.context.timeoutMs, stop ? AbortSignal.any([life.signal, stop]) : life.signal);
    if (!life.alive || stop?.aborted) return null;
    if (read.ok) return read.value;
    if (read.kind === 'api' && read.status === 404) return 'gone';
    return null;
  }

  private async failed(result: Failure, report: Reporter, progress: ((step: Progress<T>) => void) | undefined): Promise<Outcome<T>> {
    const refused = refusal(result);
    if (refused?.kind === 'forbidden' && this.life.alive) this.context.forbidden?.();
    if (refused) return refused;
    if (unclearFailure(result)) {
      // Said at once; the read that follows tells what the server has. It is due again from before that read, so a
      // socket back while the read is out is noticed.
      report.unclear();
      const due = this.life.alive ? this.dueAgain(progress) : null;
      const observed = due ? await this.readDue(due, this.requestLife, true) : await this.refresh(this.requestLife, true);
      if (!this.requestLife.alive) return { kind: 'stopped' };
      return { kind: 'unclear', observed };
    }
    return { kind: 'refused', status: result.kind === 'api' ? result.status : 0, code: result.kind === 'api' ? result.error.code : 'unknown',
      message: result.kind === 'api' ? result.error.message : result.message, ...reasonOf(result) };
  }

  /** An unclear item is due to be read again when the event socket is back, while this writer's lifetime lasts. */
  private dueAgain(progress: ((step: Progress<T>) => void) | undefined): Due<T> {
    const due: Due<T> = { progress, reading: false, again: false };
    this.due = due;
    if (!this.stopListening && this.context.reconnected) this.stopListening = this.context.reconnected(() => { void this.reconcile(); });
    return due;
  }

  /** Nothing is due any more: stop listening for the socket. */
  private settleDue() {
    this.due = null;
    this.stopListening?.();
    this.stopListening = null;
  }

  /**
   * Reads the item `due` is for. What it finds settles it, unless a newer save or another unclear outcome took over
   * meanwhile (then it is ignored). When it fails and the socket came back while it was out, it is read again.
   */
  private async readDue(due: Due<T>, life = this.life, sent = false): Promise<Item<T> | 'gone' | null> {
    due.reading = true;
    due.again = false;
    const observed = await this.refresh(life, sent);
    due.reading = false;
    if (!life.alive || (this.life.alive && this.due !== due)) return null;
    if (observed !== null) {
      this.settleDue();
      return observed;
    }
    if (due.again && this.life.alive) queueMicrotask(() => { void this.reconcile(); });
    return null;
  }

  /** Reads an item that is due again; it stays due when the read fails. */
  async reconcile(): Promise<void> {
    const due = this.due;
    if (!due || !this.life.alive) return;
    if (due.reading) {
      due.again = true;
      return;
    }
    const observed = await this.readDue(due);
    if (observed !== null && this.life.alive) due.progress?.({ kind: 'read', observed });
  }

  /** Whether an unclear outcome is still waiting to be read. */
  get unsettled(): boolean {
    return this.due !== null;
  }

  /** Reads the item to show what the server has now after an unclear outcome; null when it couldn't be read. Once `stop` aborts, its answer counts for nothing. */
  readAgain(stop?: AbortSignal): Promise<Item<T> | 'gone' | null> {
    return this.refresh(this.life, false, stop);
  }

  private async refresh(life: Lifetime, sent = false, stop?: AbortSignal): Promise<Item<T> | 'gone' | null> {
    const read = await this.read(life, sent, stop);
    if (read) this.advance(read);
    return read;
  }
}

/**
 * An action sent whose outcome isn't known yet. It holds the action's Idempotency-Key and the
 * lifetime that sent it, and hands neither out: asking again passes it back (`ActionOptions.resume`), which works only
 * in that same lifetime, so a new sign-in never sends an old key.
 */
export class Invocation {
  private constructor() {}
  /** @internal */
  static made(key: string, life: Lifetime): Invocation {
    const invocation = new Invocation();
    held.set(invocation, { key, life });
    return invocation;
  }
}
const held = new WeakMap<Invocation, { readonly key: string; readonly life: Lifetime }>();

/** What a create, an action or a revoke ended with. */
export type ActionOutcome<R> =
  | { readonly kind: 'done'; readonly value: R }
  /** Create: the ID exists already; `item` is what the server has under it. Revoke: already gone. */
  | { readonly kind: 'exists'; readonly value: R }
  | { readonly kind: 'gone' }
  /** A secret-issuing action repeated after its first answer was lost: issued already, and its secret isn't shown again. */
  | { readonly kind: 'already-issued' }
  /** The first send is still running on the server: ask again with `invocation` (never a new one) to learn how it ended. */
  | { readonly kind: 'pending'; readonly invocation: Invocation }
  | { readonly kind: 'refused'; readonly status: number; readonly code: string; readonly message: string; readonly reason?: string }
  | { readonly kind: 'forbidden' }
  /**
   * No answer even after what the contract allows: `observed` is what the server has, when it could be read. An action
   * carries its `invocation`: asking again with it replays the first outcome, but not before `retryAfterMs` when the
   * last answer carried Retry-After.
   */
  | { readonly kind: 'unclear'; readonly observed: R | 'gone' | null; readonly invocation?: Invocation; readonly retryAfterMs?: number }
  | { readonly kind: 'offline' }
  /** Not sent, or its answer ignored: the page closed, or this person's sign-in or access changed. */
  | { readonly kind: 'stopped' };

/** An answer that settles an action (done, refused, forbidden), or the failure to look at further. */
function settle<R>(forbidden: (() => void) | undefined, result: Result<R>): { readonly outcome: ActionOutcome<R> } | { readonly failure: Failure } {
  if (result.ok) return { outcome: { kind: 'done', value: result.value } };
  const refused = refusal(result);
  if (refused?.kind === 'forbidden') forbidden?.();
  if (refused) return { outcome: refused as ActionOutcome<R> };
  return { failure: result };
}

/** "Try later" (429, 408, 503): the server didn't take the request now. On a replay it settles nothing. */
function tryLater(failure: Failure): boolean {
  const status = failure.kind === 'network' ? undefined : failure.status;
  return status === 429 || status === 408 || status === 503;
}

function refusedFrom<R>(failure: Failure): ActionOutcome<R> {
  const status = failure.kind === 'network' ? 0 : failure.status ?? 0;
  return { kind: 'refused', status,
    code: failure.kind === 'api' ? failure.error.code : 'unknown', message: failure.kind === 'api' ? failure.error.message : failure.message,
    ...reasonOf(failure) };
}

/**
 * Create: `If-None-Match: *` with a new client-chosen ID. Sending the same PUT again is safe, and 412 means the ID
 * exists, so it is read; an unclear outcome shows what the server has under that ID (`gone`: nothing there).
 */
export async function create<T>(context: EngineContext, adapter: {
  readonly target?: WriteTarget;
  readonly put: (signal: AbortSignal) => Promise<Result<Item<T>>>;
  readonly read: (signal?: AbortSignal) => Promise<Result<Item<T>>>;
  /** Compares the observable fields with the values the person submitted. */
  readonly confirms?: (value: T) => boolean;
}): Promise<ActionOutcome<Item<T>>> {
  const page = context.lifetime?.() ?? FOREVER;
  const session = context.writeSession?.();
  const life = session?.life ?? page;
  const queue = adapter.target && session?.queue(adapter.target);
  const run = async (): Promise<ActionOutcome<Item<T>>> => {
    const outcome = await sendCreate(context, adapter, page, life);
    if (!life.alive) return { kind: 'stopped' };
    const observed = outcome.kind === 'done' || outcome.kind === 'exists' ? outcome.value
      : outcome.kind === 'unclear' ? outcome.observed : null;
    const confirmed = observed && observed !== 'gone' && (outcome.kind === 'done' || adapter.confirms?.(observed.value)) ? observed : null;
    if (queue && confirmed) queue.settled = confirmed.version;
    if (page.alive) return outcome;
    if (adapter.target && session && !confirmed &&
      ['refused', 'forbidden', 'exists', 'unclear'].includes(outcome.kind)) {
      session.unsaved(outcome.kind === 'exists' || outcome.kind === 'unclear' ? { ...adapter.target, unclear: true } : adapter.target);
    }
    return { kind: 'stopped' };
  };
  return queue ? queue.run(run) : run();
}

async function sendCreate<T>(context: EngineContext, adapter: {
  readonly put: (signal: AbortSignal) => Promise<Result<Item<T>>>;
  readonly read: (signal?: AbortSignal) => Promise<Result<Item<T>>>;
}, page: Lifetime, life: Lifetime): Promise<ActionOutcome<Item<T>>> {
  if (!life.alive) return { kind: 'stopped' };
  const stop = blocked(context, page);
  if (stop) return stop;
  const result = await answered(adapter.put, context.timeoutMs, life.signal);
  if (!life.alive) return { kind: 'stopped' };
  const exists = !result.ok && result.kind === 'api' && result.status === 412;
  if (!exists) {
    const settled = settle(page.alive ? context.forbidden : undefined, result);
    if ('outcome' in settled) return settled.outcome;
    if (!unclearFailure(settled.failure)) return refusedFrom(settled.failure);
  }
  if (!context.connected()) return { kind: 'unclear', observed: null };
  const read = await answered(adapter.read, context.timeoutMs, life.signal);
  if (!life.alive) return { kind: 'stopped' };
  if (read.ok) return exists ? { kind: 'exists', value: read.value } : { kind: 'unclear', observed: read.value };
  if (exists) return { kind: 'unclear', observed: null };
  return { kind: 'unclear', observed: read.kind === 'api' && read.status === 404 ? 'gone' : null };
}

type ActionOptions = {
  /**
   * An invocation whose outcome isn't known yet (from `unclear` or `pending`): asking again about the same action, with
   * its key. Refused (`stopped`, nothing sent) outside the lifetime that sent it. A new action leaves it out.
   */
  readonly resume?: Invocation;
  /** How many times it is sent again after an unclear outcome (once by default). */
  readonly repeats?: number;
  /** An answer to a repeat that means the first send is still running, where the API defines one: pending, not refused. */
  readonly stillRunning?: (failure: Failure) => boolean;
  /**
   * An answer to a repeat that settles nothing for this action (a bare 409 `conflict` to a
   * secret-issuing POST): the invocation stays unresolved (unclear), never refused or pending.
   */
  readonly unresolved?: (failure: Failure) => boolean;
  /**
   * True once the attempt this action belongs to was dismissed (its sheet cancelled): nothing more is sent for it, its
   * same-key replay included. A send already out still says how it ended; one that had no answer is unclear, with its
   * invocation.
   */
  readonly halt?: () => boolean;
};

/**
 * Action: sent with an Idempotency-Key, and repeated after an unclear outcome only with the same key, which
 * replays the first outcome. The key stays with its invocation until its outcome is known: an unclear or pending
 * outcome returns the invocation, and asking again passes it back (`options.resume`) in the same lifetime. Only a new,
 * separately confirmed action gets a new key.
 */
export async function action<R>(context: EngineContext, run: (key: string, signal: AbortSignal) => Promise<Result<R>>,
  options: ActionOptions = {}): Promise<ActionOutcome<R>> {
  const life = context.lifetime?.() ?? FOREVER;
  let invocation: Invocation;
  let key: string;
  if (options.resume) {
    // Only the lifetime that sent it may ask again: the API keys deduplication to the signed-in principal.
    const first = held.get(options.resume);
    if (!first || first.life !== life || !life.alive) return { kind: 'stopped' };
    invocation = options.resume;
    key = first.key;
  } else {
    key = actionKey();
    invocation = Invocation.made(key, life);
  }
  for (let attempt = 0; ; attempt++) {
    const stop = blocked(context, life);
    if (stop) return attempt > 0 && life.alive ? { kind: 'unclear', observed: null, invocation } : stop;
    if (options.halt?.()) return attempt > 0 || options.resume ? { kind: 'unclear', observed: null, invocation } : { kind: 'stopped' };
    const result = await answered((signal) => run(key, signal), context.timeoutMs, life.signal);
    if (!life.alive) return { kind: 'stopped' };
    const replay = attempt > 0 || options.resume !== undefined;
    const wait = result.ok || result.kind === 'network' || result.retryAfter === undefined ? {} : { retryAfterMs: result.retryAfter * 1000 };
    if (!result.ok && replay && options.stillRunning?.(result)) return { kind: 'pending', invocation };
    // A replay told to try later learns nothing: the first send may have been committed, so the invocation stays
    // unresolved with its key, never refused. Only a new action, confirmed again, gets a new key.
    if (!result.ok && replay && (tryLater(result) || options.unresolved?.(result))) return { kind: 'unclear', observed: null, invocation, ...wait };
    const settled = settle(context.forbidden, result);
    if ('outcome' in settled) return settled.outcome;
    if (!unclearFailure(settled.failure)) return refusedFrom(settled.failure);
    // An unclear answer carrying Retry-After is never sent again before it: the caller waits, then asks again with
    // the invocation.
    if ('retryAfterMs' in wait || attempt >= (options.repeats ?? 1)) return { kind: 'unclear', observed: null, invocation, ...wait };
  }
}

/**
 * Secret-issuing action: the key is used once. A repeat after a lost answer gets 409 `already_issued`: then what
 * was issued is shown without its secret (the section lists it), so it can be revoked and issued again.
 */
export async function issue<R>(context: EngineContext, run: (key: string, signal: AbortSignal) => Promise<Result<R>>,
  options: Omit<ActionOptions, 'repeats'> = {}): Promise<ActionOutcome<R>> {
  const outcome = await action(context, run, { ...options, repeats: 1 });
  if (outcome.kind === 'refused' && outcome.code === 'already_issued') return { kind: 'already-issued' };
  return outcome;
}

/** Revoke or sign out: no precondition, safe to repeat, and 404 means it is gone already. */
export async function revoke(context: EngineContext, run: (signal: AbortSignal) => Promise<Result<unknown>>): Promise<ActionOutcome<null>> {
  const life = context.lifetime?.() ?? FOREVER;
  for (let attempt = 0; ; attempt++) {
    const stop = blocked(context, life);
    if (stop) return attempt > 0 ? { kind: 'unclear', observed: null } : stop;
    const result = await answered(run, context.timeoutMs, life.signal);
    if (!life.alive) return { kind: 'stopped' };
    if (!result.ok && result.kind === 'api' && result.status === 404) return { kind: 'gone' };
    const settled = settle(context.forbidden, result);
    if ('outcome' in settled) return settled.outcome.kind === 'done' ? { kind: 'done', value: null } : settled.outcome as ActionOutcome<null>;
    if (!unclearFailure(settled.failure)) return refusedFrom(settled.failure);
    if (attempt >= 1) return { kind: 'unclear', observed: null };
  }
}

/**
 * A form's draft: kept in memory only, built from what the person saw when it opened. Save sends the whole item
 * with `If-Match` (`change`, always reviewed on a 412); a change elsewhere while it is open is listed field by field
 * (`review`), public fields only: secrets are never part of a review. When its sheet closes, `close` drops what
 * was typed into write-only fields.
 */
export class FormDraft<T> {
  draft: T;

  constructor(
    public baseline: Baseline<T>,
    private readonly fieldList: readonly FieldKey[],
    private readonly fields: Fields<T>,
    private readonly set: (value: T, key: FieldKey, field: unknown) => T,
    private readonly secrets: readonly FieldKey[] = [],
  ) {
    this.draft = baseline.seen ?? baseline.value;
  }

  private get start(): T {
    return this.baseline.seen ?? this.baseline.value;
  }

  /** Sets one field of the draft. */
  edit(key: FieldKey, field: unknown): void {
    this.draft = this.set(this.draft, key, field);
  }

  /** The fields the person changed from what the form opened with. */
  get edited(): FieldKey[] {
    return changedFields(this.fields, this.start, this.draft, this.fieldList);
  }

  /** Whether anything was typed: Cancel and Esc ask first only then. */
  get dirty(): boolean {
    return this.edited.length > 0;
  }

  /**
   * The change Save sends: the edited fields, applied to the value it is sent against, reviewed on any 412. Edited
   * write-only fields are named in `replaces`, so no outcome carries them.
   */
  change(): Change<T> {
    const edited = this.edited;
    const values = edited.map((key) => [key, this.fields(this.draft, key)] as const);
    const replaces = edited.filter((key) => this.secrets.includes(key));
    return {
      fields: edited,
      review: true,
      ...(replaces.length ? { replaces } : {}),
      apply: (value) => values.reduce((next, [key, field]) => this.set(next, key, field), value),
    };
  }

  /** The sheet closed: every write-only field goes back to what the form opened with, so nothing typed into one is kept. */
  close(): void {
    for (const key of this.secrets) this.draft = this.set(this.draft, key, this.fields(this.start, key));
  }

  /** The public fields changed on another device since the form opened: "Changed on another device while you were editing." */
  changedElsewhere(current: Item<T>): FieldKey[] {
    return changedFields(this.fields, this.start, current.value, this.fieldList.filter((key) => !this.secrets.includes(key)));
  }

  /** Review Changes: each field changed elsewhere, as theirs and yours. */
  review(current: Item<T>): { readonly key: FieldKey; readonly theirs: unknown; readonly yours: unknown }[] {
    return this.changedElsewhere(current).map((key) => ({ key, theirs: this.fields(current.value, key), yours: this.fields(this.draft, key) }));
  }

  /**
   * Takes the review's choices: the baseline becomes `current`, and each field keeps theirs or yours. Every choice is
   * applied, including "yours" for a field changed only on the server (it goes back to what this form had). A field
   * the person edited that the review didn't ask about keeps the person's value.
   */
  resolve(current: Item<T>, choices: Readonly<Record<FieldKey, 'theirs' | 'yours'>>): void {
    const keys = new Set([...this.edited, ...Object.keys(choices)]);
    let draft = current.value;
    for (const key of this.fieldList) {
      if (!keys.has(key) || (choices[key] ?? 'yours') === 'theirs') continue;
      draft = this.set(draft, key, this.fields(this.draft, key));
    }
    this.baseline = { version: current.version, value: current.value };
    this.draft = draft;
  }
}
