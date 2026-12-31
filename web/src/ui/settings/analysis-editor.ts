// The rows of Detection and a camera's Events group save at once: each row's change goes
// through one `ItemWriter` for its item, and the row keeps the line its last write left. A change of
// one field that meets a change made elsewhere says so with Change to; a change of two fields (Stills,
// Use default on the Stills row) goes to review: its line offers Review Changes, and the review keeps the values
// the server has now and the person's until they take it or keep what is there.
//
// An edit starts when the row's control is focused or its pop-up opens (`start`): its baseline is taken then and held
// while the mirror moves. On a camera it also records what the row showed of the defaults, at their version; if that
// moved before the change is sent, the row says so with Change to, and nothing is sent. A reset
// that adopts defaults (a Stills row's Use default) reads them from the server before every send, whatever the
// mirror's version; moved ones are reviewed and nothing is sent. A change of two fields whose
// inherited values moved is reviewed too, and Use Yours reads the defaults the review showed again before it sends,
// so ones that moved while it was open ask again.
import { sameValue, type Baseline, type Change, type Item, type ItemWriter, type Outcome } from './engine';
import { rowTitle } from './detection';
import type { Result } from '../../lib/sw/control';
import { CHANGED_WHILE_EDITING, FIGURES_UNCHECKED, outcomeLine, reasonWords, SAVING, titleCase, unclearText, UNCONFIRMED, type RowLine } from './lines';

/** The server's reasons in Detection's own words. */
const DETECTION_REFUSALS: Readonly<Record<string, string>> = {
  invalid_value: 'The server didn’t accept this value.',
};

/** A value's words; `full` names what the plain words leave out (a cadence kept while Stills are off). */
type Say<T> = (value: T, full?: boolean) => string;

/**
 * What a row's change follows of the defaults: what the row showed of them (`shown`), how to read them again, and the
 * row's words for a value with given defaults. With `deps` (an edit begun on a row) they are read
 * again only when the defaults' version moved; without (a reset that adopts them) before every send.
 */
export type Figures<T> = {
  readonly shown: unknown;
  readonly read: (signal: AbortSignal) => Promise<Result<unknown>>;
  readonly say: (figures: unknown) => Say<T>;
  readonly deps?: Readonly<Record<string, number>>;
};

type Row<T> = { readonly change: Change<T>; readonly say: Say<T>; readonly adopt?: Figures<T> };

/**
 * A change that went to review: the item the server has now (kept even while the mirror catches up), what the person
 * asked for on it, and the change to make again from it.
 */
export type PendingReview<T> = {
  readonly row: string;
  readonly current: Item<T>;
  readonly wanted: T;
  readonly change: Change<T>;
  readonly say: Say<T>;
  /** What the review showed of the defaults: read again before Use Yours sends. */
  readonly figures?: Figures<T>;
};

/** The defaults a review showed, read again before every send: `figures` without the version gate. */
const always = <T>(figures: Figures<T>, shown: unknown = figures.shown): Figures<T> => ({ shown, read: figures.read, say: figures.say });

/** A review's two values in words: in full when the plain words read the same. */
export function reviewWords<T>(review: PendingReview<T>): [now: string, yours: string] {
  const plain = review.say(review.current.value) === review.say(review.wanted);
  return [review.say(review.current.value, plain), review.say(review.wanted, plain)];
}

/** An edit begun: the baseline from when it started, and on a camera what it follows of the defaults. */
export type Draft<T> = {
  readonly baseline: Baseline<T>;
  readonly figures?: Figures<T> & { readonly deps: Readonly<Record<string, number>> };
};

/**
 * The line an outcome leaves under its row (a review's offers Review Changes). A refusal with a reason the page knows
 * says the reason in words, and otherwise the row's own words.
 */
export function analysisLine<T>(outcome: Outcome<T>, say: (value: T) => string, shown: T): RowLine | null {
  if (outcome.kind === 'refused') {
    const words = reasonWords(outcome.reason);
    if (words) return { tone: 'bad', text: words };
  }
  return outcomeLine(outcome, { say, shown, words: DETECTION_REFUSALS });
}

export class AnalysisEditor<T> {
  #lines = new Map<string, RowLine>();
  readonly #last = new Map<string, Row<T>>();
  readonly #reviews = new Map<string, PendingReview<T>>();
  readonly #drafts = new Map<string, Draft<T>>();

  /**
   * `canWrite` says whether a write may go out now (4.5, 4.9: socket up, access current, page open); `changed` is told
   * whenever what the rows show or their lines change; `reviewing` is asked to show a row's review (its line's
   * Review Changes).
   */
  constructor(readonly writer: ItemWriter<T>, private readonly canWrite: () => boolean,
    private readonly changed: (lines: ReadonlyMap<string, RowLine>) => void,
    private readonly reviewing: (review: PendingReview<T>) => void = () => {},
    private readonly signal: () => AbortSignal = () => new AbortController().signal) {}

  get lines(): ReadonlyMap<string, RowLine> {
    return this.#lines;
  }

  private line(row: string, line: RowLine | null) {
    const next = new Map(this.#lines);
    if (line) next.set(row, line);
    else next.delete(row);
    this.#lines = next;
    this.changed(next);
  }

  /** An edit of `row` starts (its control focused, its pop-up opened): what it shows now is what it changes. */
  start(row: string, draft: Draft<T>): void {
    this.#drafts.set(row, draft);
  }

  /** The row's control was left without a change: its edit ends. */
  end(row: string): void {
    this.#drafts.delete(row);
  }

  /**
   * Saves `change` for `row` (its key for lines and Change to / Try Again), from `baseline`, the edit begun on the row,
   * or what is shown now. `adopt`: the defaults the change adopts, read again before it is sent.
   */
  async save(row: string, change: Change<T>, say: Say<T>, baseline?: Baseline<T>, adopt?: Figures<T>): Promise<Outcome<T> | null> {
    const draft = this.#drafts.get(row);
    this.#drafts.delete(row);
    if (!this.canWrite() || !this.writer.item) return null;
    this.#last.set(row, { change, say, ...(adopt ? { adopt } : {}) });
    this.#reviews.delete(row);
    this.line(row, null);
    const from = baseline ?? draft?.baseline ?? this.writer.begin();
    if (adopt) {
      const read = await adopt.read(this.signal());
      if (!this.canWrite()) return null;
      if (!read.ok) {
        this.line(row, { tone: 'slow', text: FIGURES_UNCHECKED, action: { label: 'Check Again', kind: 'check-again' } });
        return { kind: 'reconfirm', impact: null };
      }
      if (!sameValue(read.value, adopt.shown)) return this.moved(row, change, from, adopt, read.value);
    }
    const figures = baseline || adopt ? undefined : draft?.figures;
    const sent = figures ? { ...change, confirmed: { impact: figures.shown, deps: figures.deps, check: figures.read } } : change;
    const pending = this.writer.save(from, sent, (step) => {
      if (step.kind === 'saving') this.line(row, { tone: 'info', text: SAVING });
      else if (step.kind === 'unclear') this.line(row, { tone: 'bad', text: UNCONFIRMED });
      else this.line(row, { tone: 'bad', text: unclearText(step.observed, (item) => say(item.value)) });
    }, row === 'stills-cap' ? 'Keep preview stills up to' : row === 'timed-stills-cap' ? 'Keep full-size stills up to' : rowTitle(row));
    this.changed(this.#lines);
    const outcome = await pending;
    if (outcome.kind === 'review') {
      const follows = adopt ?? figures;
      this.#reviews.set(row, {
        row, current: outcome.current, wanted: outcome.wanted, change,
        say: follows ? follows.say(follows.shown) : say, ...(follows ? { figures: always(follows) } : {}),
      });
    }
    // A change of more than one field whose inherited values moved is reviewed, as any multi-field change that meets
    // a change made elsewhere is; one field says so with Change to.
    if (outcome.kind === 'reconfirm' && outcome.impact !== null && figures && change.fields.length !== 1) {
      return this.moved(row, change, from, figures, outcome.impact);
    }
    if (outcome.kind === 'reconfirm' && outcome.impact !== null && figures) {
      // What the row showed moved (an inherited default changed): a conflict, said as one, with Change to.
      const mine = say(change.apply(from.seen ?? from.value));
      this.line(row, {
        tone: 'slow',
        text: `Changed on another device a moment ago, to ${figures.say(outcome.impact)(from.seen ?? from.value)}, so your change to ${mine} wasn’t made.`,
        action: { label: `Change to ${titleCase(mine)}`, kind: 'change-to' },
      });
      return outcome;
    }
    const shown = this.writer.shown?.value;
    this.line(row, shown === undefined ? null : analysisLine(outcome, say, shown));
    return outcome;
  }

  /**
   * The defaults a change follows moved since they were shown: nothing is sent, and the row offers a review of what it
   * has now and what the change gives, both said with the defaults as read (`figures`).
   */
  private moved(row: string, change: Change<T>, from: Baseline<T>, follows: Figures<T>, figures: unknown): Outcome<T> {
    const current = this.writer.item ?? { version: from.version, value: from.value };
    const wanted = change.apply(current.value);
    this.#reviews.set(row, { row, current, wanted, change, say: follows.say(figures), figures: always(follows, figures) });
    this.line(row, { tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } });
    return { kind: 'review', current, wanted, replaced: [] };
  }

  /** The row's review, while it has one. */
  review(row: string): PendingReview<T> | undefined {
    return this.#reviews.get(row);
  }

  /** The line's button: Review Changes shows the review; Change to and Try Again make the change again. */
  action(row: string): Promise<Outcome<T> | null> {
    const review = this.#reviews.get(row);
    if (!review) return this.again(row);
    this.reviewing(review);
    return Promise.resolve(null);
  }

  /** The person took their change in the review: made again on the item the review showed. */
  take(row: string): Promise<Outcome<T> | null> {
    const review = this.#reviews.get(row);
    if (!review) return Promise.resolve(null);
    // The defaults the review showed are read again first: moved ones ask again, and nothing is sent.
    return this.save(row, { ...review.change, retry: true }, review.say, { version: review.current.version, value: review.current.value }, review.figures);
  }

  /** The person kept what the server has: the review and its line go. */
  keep(row: string): void {
    this.#reviews.delete(row);
    this.line(row, null);
  }

  /** Change to, Try Again: the row's last change, made again from what the server has now. */
  again(row: string): Promise<Outcome<T> | null> {
    const last = this.#last.get(row);
    this.#drafts.delete(row);
    return last ? this.save(row, { ...last.change, retry: true }, last.say, undefined, last.adopt) : Promise.resolve(null);
  }

  /** Forgets a row's line (the row went). */
  clear(row: string): void {
    this.#reviews.delete(row);
    this.#drafts.delete(row);
    if (this.#lines.has(row)) this.line(row, null);
  }
}
