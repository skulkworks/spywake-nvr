// The rows that change the server's Viewing item, one field each: Settings → Viewing's, and
// Settings → Server's Time format. One `ViewingRows` belongs to a page: its writer (`ItemWriter`), the item as the rows
// show it, each row's line, and what it doesn't know yet. The pages only draw `view` and call `change` and `act`.
//
// A 412 whose read again fails says so, and the row's control waits, disabled, until a read
// answers or the mirror brings a newer item; then the line names the server's value.
import { onDestroy } from 'svelte';
import { derived, get, writable, type Readable } from 'svelte/store';
import type { Viewing } from '../../lib/sw/api';
import { useSession } from '../session-context';
import { useSettings } from './context';
import { isForbidden, ItemWriter, type EngineContext, type Item, type Lifetime } from './engine';
import { UNCONFIRMED, type RowLine } from './lines';
import { useOwner } from './owner';
import {
  fieldChange, fieldValue, rereadRecovered, UNREAD, viewingAdapter, viewingLine, type Refusal, type ViewingClient, type ViewingField,
} from './viewing-writes';

/** The wait before the first read of a row left unread, and after the first read that fails; twice as long after each. */
const FIRST_WAIT_MS = 2_000;
const LONGEST_WAIT_MS = 30_000;

type Line = { readonly line: RowLine; readonly wanted: string };
/**
 * A row whose write met a 412 and couldn't read the item again: that 412's versions, and the
 * row's latest choice, which recovery offers.
 */
type Unread = { readonly refusal: Refusal; readonly wanted: string };

/**
 * What is known of reading /viewing, which outlives the page: a check of access closes it and opens it again, and a
 * read the server refused must not then be asked again, or each answer would start the next check. Each page has its own:
 * the next page is made before the last one goes.
 */
type ReadMemory = {
  /** The server refused the read (403) or has no such item (404): asked again only after a reconnection, a newer item, or the page being opened again. */
  refused: boolean;
  /** The newest version the mirror has brought: the same item published again, as an access check does, is not newer. */
  newest: number | null;
};

type Reading = { readonly stop: AbortController; timer?: ReturnType<typeof setTimeout> };

/** What the page draws. */
type ViewingRowsView = {
  /** The item as the rows show it: the writer's, with the person's writes still out applied. */
  readonly shown: Item<Viewing> | null;
  readonly lines: Readonly<Partial<Record<ViewingField, Line>>>;
  readonly unread: Readonly<Partial<Record<ViewingField, Unread>>>;
};

type ViewingRowsOptions = {
  readonly client: ViewingClient;
  readonly engine: EngineContext;
  readonly mirrored: Readable<Item<Viewing> | null>;
  /** Whether /viewing may be read: this person is an admin with access current, and the socket is up. */
  readonly readable: Readable<boolean>;
  readonly canWrite: () => boolean;
  /** The page the changes are made on, where it isn't Viewing. */
  readonly page?: { readonly href: string; readonly setting: string };
  /** Kept while access is checked; this page's own when left out. */
  readonly memory?: ReadMemory;
};

const without = <T extends object>(from: T, field: keyof T): T => {
  const { [field]: _gone, ...rest } = from;
  return rest as T;
};
const fieldsOf = <T>(rows: Partial<Record<ViewingField, T>>) => Object.entries(rows) as [ViewingField, T][];

export class ViewingRows {
  readonly view: Readable<ViewingRowsView>;
  readonly #view = writable<ViewingRowsView>({ shown: null, lines: {}, unread: {} });
  #lines: ViewingRowsView['lines'] = {};
  #unread: ViewingRowsView['unread'] = {};

  #writer: ItemWriter<Viewing> | null = null;
  #writerLife: Lifetime | null = null;
  /** The mirror's item the writer has been told of. */
  #observed: Item<Viewing> | null = null;

  /**
   * The saves out, in the order the engine sends them (one at a time): a 412 belongs to the first, the one sending, and
   * stays with it.
   */
  readonly #attempts: { refusal: Refusal | null }[] = [];
  /**
   * The lowest version the server can have now, from the 412s its writes got: an item older than it is never what the
   * server has, so no unread row recovers from it, on whichever row the 412 came. Per writer.
   */
  #floor = 0;
  /** Each row's choices in order: an outcome speaks for its row only while no later choice there is out. */
  readonly #choices: Partial<Record<ViewingField, { seq: number; wanted: string }>> = {};

  /** The reading under way, or due. Only this one's answers count: one replaced or stopped is ignored. */
  #reading: Reading | null = null;
  readonly #memory: ReadMemory;
  #closed = false;
  readonly #stops: (() => void)[] = [];

  constructor(private readonly options: ViewingRowsOptions) {
    this.#memory = options.memory ?? { refused: false, newest: null };
    this.view = { subscribe: this.#view.subscribe };
    let was = false;
    let started = false;
    const { mirrored, readable } = options;
    const update = () => { if (started) this.#update(); };
    this.#stops.push(mirrored.subscribe(update), readable.subscribe((now) => {
      if (was && !now) this.#stopReading();
      was = now;
      update();
    }));
    started = true;
    this.#update();
  }

  /** The page went: nothing more is read or shown. */
  end(): void {
    this.#closed = true;
    this.#stopReading();
    for (const stop of this.#stops) stop();
  }

  /** The socket is back after being down: a refused read may be asked once more. */
  reconnected(): void {
    this.#memory.refused = false;
    if (!this.#closed) this.#update();
  }

  /** One writer for the page's lifetime; a new sign-in or a check of access makes a new one. */
  #writerNow(): ItemWriter<Viewing> {
    const { engine, client, mirrored, page } = this.options;
    const life = engine.lifetime?.() ?? null;
    if (this.#writer && this.#writerLife === life) return this.#writer;
    this.#writerLife = life;
    this.#observed = get(mirrored);
    this.#floor = 0;
    const writer = new ItemWriter(viewingAdapter(client, {
      mirrored: () => get(mirrored),
      refused: (refusal) => this.#refused(refusal),
      unanswered: (failure) => {
        if (this.#closed || failure.kind !== 'api' || (failure.status !== 403 && failure.status !== 404)) return;
        this.#memory.refused = true;
        // As a refused write does: read the session again, and decide from it.
        if (isForbidden(failure)) engine.forbidden?.();
      },
      page,
    }), engine, this.#observed);
    this.#writer = writer;
    return writer;
  }

  /** Something the rows follow changed: tells the writer, ends what is known now, and reads what isn't. */
  #update(): void {
    if (this.#closed) return;
    const writer = this.#writerNow();
    const item = get(this.options.mirrored);
    if (item && item !== this.#observed) {
      this.#observed = item;
      writer.observe(item);
    }
    if (item && (this.#memory.newest === null || item.version > this.#memory.newest)) {
      if (this.#memory.newest !== null) this.#memory.refused = false;
      this.#memory.newest = item.version;
    }
    for (const [field, { refusal }] of fieldsOf(this.#unread)) if (rereadRecovered(refusal, writer.item)) this.#recovered(field);
    // A line that offers what the server has by now has nothing to offer.
    const { shown } = writer;
    for (const [field, { line, wanted }] of fieldsOf(this.#lines)) {
      if (line.action && shown && fieldValue(field, shown.value) === wanted) this.#lines = without(this.#lines, field);
    }
    this.#publish();
    this.#read();
  }

  #publish(): void {
    if (!this.#closed) this.#view.set({ shown: this.#writerNow().shown, lines: this.#lines, unread: this.#unread });
  }

  #setLine(field: ViewingField, line: RowLine | null, wanted: string): void {
    this.#lines = line ? { ...this.#lines, [field]: { line, wanted } } : without(this.#lines, field);
  }

  // --- Reading what isn't known: the item, and what an unread row has now ---

  /** Ends the reading: a read of it still out is aborted, and whatever it answers changes nothing. */
  #stopReading(): void {
    this.#reading?.stop.abort();
    clearTimeout(this.#reading?.timer);
    this.#reading = null;
  }

  /** Reads /viewing while something isn't known, a little later after each failure, one read at a time. */
  #read(): void {
    const unknown = () => this.#writerNow().item === null;
    const due = () => get(this.options.readable) && !this.#memory.refused && (unknown() || fieldsOf(this.#unread).length > 0);
    if (!due()) return this.#stopReading();
    if (this.#reading) return;
    const reading: Reading = { stop: new AbortController() };
    this.#reading = reading;
    let wait = FIRST_WAIT_MS;
    const later = () => {
      reading.timer = setTimeout(() => { void again(); }, wait);
      wait = Math.min(wait * 2, LONGEST_WAIT_MS);
    };
    const again = async () => {
      const read = await this.#writerNow().readAgain(reading.stop.signal);
      if (this.#reading !== reading) return;
      // Asked after every 412 there has been, so it is what the server has now, whatever its version.
      if (read && read !== 'gone') for (const [field] of fieldsOf(this.#unread)) this.#recovered(field);
      this.#publish();
      if (due()) later();
      else this.#stopReading();
    };
    // A row left unread has just had a read fail.
    if (unknown()) void again();
    else later();
  }

  /** A 412 as it arrives: kept with its save, and every unread row's bar raised at once, before any read finishes. */
  #refused(refusal: Refusal): void {
    if (this.#attempts[0]) this.#attempts[0].refusal = refusal;
    this.#floor = Math.max(this.#floor, refusal.current ?? refusal.sent + 1);
    this.#unread = Object.fromEntries(fieldsOf(this.#unread).map(([field, unread]) => [field, { ...unread, refusal: this.#raised(unread.refusal) }]));
    // A read asked before this 412 may bring an older item: it no longer counts. The save's outcome starts another.
    this.#stopReading();
  }

  /** A refusal's bar raised to `#floor`: recovery needs an item newer than what was sent and at least the floor. */
  #raised(refusal: Refusal): Refusal {
    return { sent: refusal.sent, current: Math.max(refusal.current ?? refusal.sent + 1, this.#floor) };
  }

  /** The row's setting is known again: the line names it, and the row takes changes. */
  #recovered(field: ViewingField): void {
    const was = this.#unread[field];
    if (!was) return;
    this.#unread = without(this.#unread, field);
    const current = this.#writerNow().item;
    const same = !current || fieldValue(field, current.value) === was.wanted;
    this.#setLine(field, same ? null
      : viewingLine(field, { kind: 'conflict', current, wanted: { ...current.value, [field]: was.wanted }, moved: [] }, current.value), was.wanted);
  }

  // --- Changing a row ---

  /** A row's unread state as it is now (read afresh after an await, which a narrowed `#unread[field]` wouldn't be). */
  #unreadOf(field: ViewingField): Unread | undefined {
    return this.#unread[field];
  }

  /** Saves `value` as the row's field at once; `retry` when a line's button asks again. */
  async change(field: ViewingField, value: string, retry = false): Promise<void> {
    if (this.#closed || !this.options.canWrite() || this.#unread[field]) return;
    const writer = this.#writerNow();
    if (!writer.item || !writer.shown || fieldValue(field, writer.shown.value) === value) return;
    const seq = (this.#choices[field]?.seq ?? 0) + 1;
    this.#choices[field] = { seq, wanted: value };
    const latest = () => this.#choices[field]?.seq === seq;
    const baseline = writer.begin();
    this.#setLine(field, null, value);
    const attempt: { refusal: Refusal | null } = { refusal: null };
    this.#attempts.push(attempt);
    const saving = writer.save(baseline, { ...fieldChange(field, value as never), retry }, (step) => {
      if (this.#closed || !latest() || this.#unread[field]) return;
      if (step.kind === 'unclear') this.#setLine(field, { tone: 'bad', text: UNCONFIRMED }, value);
      if (step.kind === 'read') this.#setLine(field, viewingLine(field, { kind: 'unclear', observed: step.observed }, baseline.value), value);
      this.#publish();
    });
    this.#publish();
    const outcome = await saving.finally(() => {
      const at = this.#attempts.indexOf(attempt);
      if (at >= 0) this.#attempts.splice(at, 1);
    });
    if (this.#closed) return;
    if (outcome.kind !== 'stopped') {
      const wanted = this.#choices[field]?.wanted ?? value;
      // Unread: a 412 whose read failed, or one that came while the event socket was down (nothing is read then).
      // Nothing is offered until the server's value is known, and then it is the row's latest choice.
      const left = (outcome.kind === 'conflict' && outcome.current === null) || (outcome.kind === 'offline' && attempt.refusal)
        ? this.#raised(attempt.refusal ?? { sent: baseline.version, current: null }) : null;
      // A row left unread stays so until the server says what it has: this save made or the item gone, or a conflict
      // with an item newer than the refusal. A conflict on the writer's older item (the field isn't as the person saw
      // it) says nothing new.
      const before = this.#unreadOf(field)?.refusal;
      const known = outcome.kind === 'saved' || outcome.kind === 'gone'
        || ((outcome.kind === 'conflict' || outcome.kind === 'review') && !!before && rereadRecovered(before, outcome.current));
      const refusal = left ?? (known ? undefined : before);
      if (refusal) {
        this.#unread = { ...this.#unread, [field]: { refusal, wanted } };
        this.#setLine(field, { tone: 'slow', text: UNREAD }, wanted);
      } else {
        this.#unread = without(this.#unread, field);
        // A later choice on this row still out speaks for the row. What the server has may already be this choice, saved
        // on another device: nothing to send, so no line and no button that would do nothing.
        if (latest()) {
          const current = outcome.kind === 'conflict' || outcome.kind === 'review' ? outcome.current : null;
          this.#setLine(field, current && fieldValue(field, current.value) === value ? null
            : viewingLine(field, outcome, writer.shown?.value ?? baseline.value), value);
        }
      }
    }
    this.#update();
  }

  /** A line's button. */
  act(field: ViewingField, kind: NonNullable<RowLine['action']>['kind']): void {
    const wanted = this.#lines[field]?.wanted;
    if ((kind === 'change-to' || kind === 'try-again') && wanted) void this.change(field, wanted, true);
  }
}

/** Each page's memory for the sign-in it was made in. */
const memories = new WeakMap<object, { readonly generation: number | null; readonly pages: Map<string, ReadMemory> }>();

/** The rows of the page being made, with the session's Viewing item; they end with it. */
export function useViewingRows(page?: ViewingRowsOptions['page']): ViewingRows {
  const session = useSession();
  const settings = useSettings();
  const owner = useOwner();
  const { recorder, access, connection } = session;
  const generation = session.signInGeneration();
  let kept = memories.get(session);
  if (!kept || kept.generation !== generation) memories.set(session, kept = { generation, pages: new Map() });
  const name = page?.href ?? '';
  const memory = kept.pages.get(name) ?? { refused: false, newest: null };
  kept.pages.set(name, memory);
  const rows = new ViewingRows({
    client: session.client,
    engine: owner.engine,
    mirrored: session.viewing,
    readable: derived([recorder, access, connection], ([$recorder, $access, $connection]) => $recorder?.session.role === 'admin' && $access === 'current' && !$connection.down),
    canWrite: () => settings.canWrite() && owner.canWrite(),
    page,
    memory,
  });
  const stop = settings.engine.reconnected?.(() => rows.reconnected());
  onDestroy(() => {
    stop?.();
    rows.end();
    // Left by the person, not closed while access is checked: opening it again asks again.
    if (get(access) === 'current') memory.refused = false;
  });
  return rows;
}
