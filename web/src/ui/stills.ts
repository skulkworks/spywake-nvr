import { paintText, textFor, type TextInsets } from '../lib/sw/text-overlays';
import type { TextConfig, TextFrame } from '../lib/sw/text-overlay-format';
// Stills between events: the preview pictures the server keeps of every camera all the time (a 320 px WebP every
// 10 s, every 2 s while there is activity), shown where the
// camera recorded no video. The card over a gap on the track shows the still nearest its time, and the picture on
// screen paused in a gap shows the still nearest the playhead ("Stills in a gap").
//
// Three parts, all plain TypeScript with the fetches, the decoder and the clock passed in:
// - `StillStore`, one per camera screen: the times of the camera's stills, asked for in aligned windows of
//   STILL_WINDOW_US (`GET /cameras/{id}/pictures`, at most a few hundred times each), so a time is matched to a still
//   without asking the server, and the stills' images by their exact time (`GET /cameras/{id}/picture` at that time,
//   which the server lets the browser keep for a week), the newest MAX_STILL_BLOBS kept here as compressed bytes.
// - `StillAsker`: one picture at a time for the card: at most one request in flight, positions that come meanwhile
//   coalesced to the newest, which is asked when the one in flight is answered; answers come in the order asked, so
//   nothing older is drawn after a newer answer.
// - `GapStill`: the picture on screen paused in a gap: the still nearest the playhead inside the lane's exact gap, the
//   playhead moved onto it, and the step keys moving from still to still.
//
// Every request carries an abort signal: a request given up (its answer waited for too long, its place on screen gone)
// is cancelled, not left running. Nothing is asked again on its own: each answer is kept by what
// was asked (a window of times, a still's exact time) with how long it holds. A refusal (403, 404; 401 is the session's,
// whose client signs out) holds for the life of the screen; an answer that may change (a window that reached now, a
// network error, 408, 429 or 5xx) holds for STILL_EXPIRY_MS. The card, a seek or a step that needs an answer no longer
// held asks again; one still held is used as it is.
import { snapshotFileName } from './camera-save';
import type { PlaybackView } from './camera-playback';
import type { Clock } from './grid-pictures';
import { formatTime } from './timeline/timezone';

/** A still is "near" a time within this, the server's own default tolerance: stills are 10 s apart, at most 2 s with activity. */
export const STILL_TOLERANCE_US = 15_000_000;
/** The times of stills are asked for in windows this long, aligned to it: at most 300 times at 2 s apart. */
export const STILL_WINDOW_US = 600_000_000;
/** The most times one `/pictures` request asks for (the server's limit); a window that brings this many asks again after the last. */
export const STILL_TIMES_LIMIT = 500;
/** A window holding at most this many pages; a camera that stored more in ten minutes is cut there. */
export const STILL_TIMES_PAGES = 4;
/**
 * How long an answer that may change is kept: a window that reached now when it was asked (stills keep arriving in
 * it), and an answer the server could not give for now (a network error, 408, 429, 5xx). Nothing asks again before.
 */
export const STILL_EXPIRY_MS = 20_000;
/** A request still unanswered after this is cancelled and counts as answered with no still for now. */
export const STILL_ANSWER_WAIT_MS = 3_000;
/**
 * A step to the next still has this long, from asking for the list of stills to decoding the still's image; past it,
 * one step of the recorded picture instead.
 */
export const STILL_STEP_WAIT_MS = 1_000;
/** Compressed stills kept, newest used last out: about 10 KB each. */
export const MAX_STILL_BLOBS = 96;
/** Stills the server would not give, kept by their time (a refusal for good, anything else for STILL_EXPIRY_MS). */
const MAX_STILL_REFUSALS = 256;
/** Windows of times kept per camera: two days of ten-minute windows, a few KB each. */
export const MAX_STILL_WINDOWS = 288;

/** Ask for the still nearest `atUs` that lies in [loUs, hiUs). */
export type StillAsk = { readonly atUs: number; readonly loUs: number; readonly hiUs: number };

/** A decoded still, as the canvas draws it. */
export type StillBitmap = { readonly width: number; readonly height: number; close(): void };

/** `status` is the HTTP status, or 0 when the server was not reached (or the request was cancelled). */
export type TimesReply = { readonly ok: true; readonly times: readonly number[] } | { readonly ok: false; readonly status: number };
export type StillReply = { readonly ok: true; readonly blob: Blob; readonly pictureUs: number } | { readonly ok: false; readonly status: number };
/** Lists the times of stored stills in [startUs, endUs), ascending, at most `limit`. */
export type TimesFetcher = (startUs: number, endUs: number, limit: number, signal: AbortSignal) => Promise<TimesReply>;
/** The still at `atUs` exactly (tolerance 0), with its time from `X-Picture-Us`. */
export type StillFetcher = (atUs: number, signal: AbortSignal) => Promise<StillReply>;
export type StillDecoder = (blob: Blob) => Promise<StillBitmap>;

/**
 * What a status means here: `final`, no still, kept for the life of the screen (401, which the session's client has
 * already taken as signed out, 403, 404 and any other refusal); `transient`, no still for now, kept for STILL_EXPIRY_MS
 * (not reached, 408, 429, 5xx).
 */
export const stillFailure = (status: number): 'final' | 'transient' =>
  status === 0 || status === 408 || status === 429 || status >= 500 ? 'transient' : 'final';

/** What the known times say about an ask: a still's time, none, or not known until a window of times is loaded. */
export type StillFound =
  | { readonly kind: 'still'; readonly timeUs: number }
  | { readonly kind: 'none' }
  | { readonly kind: 'unknown'; readonly windowUs: number };

/** A still asked for by its time: decoded, none to be had (now), or the request was cancelled. */
export type StillGot =
  | { readonly kind: 'still'; readonly pictureUs: number; readonly bitmap: StillBitmap; readonly blob: Blob }
  | { readonly kind: 'none' }
  | { readonly kind: 'aborted' };

/** The window of times holding `timeUs`: its start. */
export const stillWindowOf = (timeUs: number): number => Math.floor(timeUs / STILL_WINDOW_US) * STILL_WINDOW_US;

/**
 * The ask for a still near `atUs` inside a gap: within STILL_TOLERANCE_US either side, and inside the gap, so a still
 * of a time that has video is never shown as one of a time that has none. Without a gap it is not bounded.
 */
export function stillAsk(atUs: number, gap: { readonly startUs: number; readonly endUs: number } | null): StillAsk {
  const lo = atUs - STILL_TOLERANCE_US;
  const hi = atUs + STILL_TOLERANCE_US + 1;
  return gap ? { atUs, loUs: Math.max(lo, gap.startUs), hiUs: Math.min(hi, gap.endUs) } : { atUs, loUs: lo, hiUs: hi };
}

/** The time in `times` (ascending) nearest `atUs` inside [loUs, hiUs), the earlier on ties (as the server picks); null for none. */
export function nearestStill(times: readonly number[], ask: StillAsk): number | null {
  let best: number | null = null;
  for (const t of times) {
    if (t < ask.loUs || t >= ask.hiUs) continue;
    if (best === null || Math.abs(t - ask.atUs) < Math.abs(best - ask.atUs)) best = t;
  }
  return best;
}

/** The time in `times` (ascending) just before (`backward`) or after (`forward`) `fromUs`, inside [loUs, hiUs); null for none. */
export function neighbourStill(times: readonly number[], fromUs: number, direction: 'backward' | 'forward', loUs: number, hiUs: number): number | null {
  let best: number | null = null;
  for (const t of times) {
    if (t < loUs || t >= hiUs) continue;
    if (direction === 'forward' ? t > fromUs && (best === null || t < best) : t < fromUs && (best === null || t > best)) best = t;
  }
  return best;
}

/** One request for a window's times, shared by whoever asks meanwhile, cancelled when the last of them leaves. */
type Load = { readonly promise: Promise<void>; readonly controller: AbortController; users: number };

type Window = {
  times: readonly number[] | null;
  load: Load | null;
  /** Until when (clock milliseconds) the times hold: Infinity when they do not change. */
  expiresAt: number;
};

export type StillStoreStats = {
  /** Windows of times asked for, by their start, in order (a window of several pages counts once). */
  readonly windows: readonly number[];
  /** Stills fetched, by their time, in order. */
  readonly fetched: readonly number[];
  /** Stills found in the kept bytes without a request. */
  readonly hits: number;
  /** HTTP requests sent and not yet settled (answered, failed or cancelled): a window's, shared by several, counts once. */
  readonly outstanding: number;
};

/**
 * One camera's stills: their times, by window, and their images, by exact time, each answer kept with how long it
 * holds. Every request for a window is shared by whoever asks meanwhile, and cancelled when none of them wants it any
 * more; nothing is asked again while its answer holds.
 */
export class StillStore {
  private readonly windows = new Map<number, Window>();
  private readonly blobs = new Map<number, Blob>();
  /** Stills the server did not give, by their time: until when that holds. */
  private readonly refusals = new Map<number, number>();
  private readonly askedWindows: number[] = [];
  private readonly fetchedStills: number[] = [];
  private hitCount = 0;
  private outstanding = 0;
  private disposed = false;

  constructor(private readonly options: {
    times: TimesFetcher; still: StillFetcher; decode: StillDecoder; clock: Clock; serverNowUs: () => number;
  }) {}

  get stats(): StillStoreStats {
    return { windows: [...this.askedWindows], fetched: [...this.fetchedStills], hits: this.hitCount, outstanding: this.outstanding };
  }

  /** What the windows loaded say about `ask`: the nearest still, none, or the first window still to load. */
  resolve(ask: StillAsk): StillFound {
    if (ask.hiUs <= ask.loUs) return { kind: 'none' };
    const gathered = this.timesIn(ask.loUs, ask.hiUs);
    if (!Array.isArray(gathered)) return gathered;
    const found = nearestStill(gathered, ask);
    return found === null ? { kind: 'none' } : { kind: 'still', timeUs: found };
  }

  /**
   * The still just before or after `fromUs` inside [loUs, hiUs): window by window from `fromUs`'s, on past windows with
   * none, as far as the bound (the gap's edge); the first window on the way whose times are not held is `unknown`.
   */
  neighbour(fromUs: number, direction: 'backward' | 'forward', loUs: number, hiUs: number): StillFound {
    const lo = direction === 'backward' ? loUs : Math.max(loUs, fromUs + 1);
    const hi = direction === 'forward' ? hiUs : Math.min(hiUs, fromUs);
    if (hi <= lo) return { kind: 'none' };
    const stride = direction === 'forward' ? STILL_WINDOW_US : -STILL_WINDOW_US;
    for (let start = stillWindowOf(direction === 'forward' ? lo : hi - 1); start < hi && start + STILL_WINDOW_US > lo; start += stride) {
      const gathered = this.timesIn(Math.max(lo, start), Math.min(hi, start + STILL_WINDOW_US));
      if (!Array.isArray(gathered)) return gathered;
      const found = neighbourStill(gathered, fromUs, direction, lo, hi);
      if (found !== null) return { kind: 'still', timeUs: found };
    }
    return { kind: 'none' };
  }

  /**
   * Asks for the window of times starting at `startUs`, unless its times are held. A request under way is shared;
   * `signal` says when this asker no longer wants it, and the request is cancelled once nobody does (with no signal
   * the asker wants it to the end). Resolves when the window is answered or this asker leaves.
   */
  loadWindow(startUs: number, signal?: AbortSignal): Promise<void> {
    if (this.disposed || signal?.aborted) return Promise.resolve();
    const entry = this.windows.get(startUs) ?? { times: null, load: null, expiresAt: 0 };
    if (!entry.load && this.holds(entry)) return Promise.resolve();
    const load = entry.load ?? this.startLoad(startUs, entry);
    load.users++;
    if (!signal) return load.promise;
    return new Promise<void>((done) => {
      const leave = () => {
        load.users--;
        if (load.users === 0 && entry.load === load) {
          entry.load = null;
          load.controller.abort();
        }
        done();
      };
      signal.addEventListener('abort', leave, { once: true });
      void load.promise.then(() => {
        signal.removeEventListener('abort', leave);
        done();
      });
    });
  }

  /**
   * The still at `timeUs` exactly, decoded: from the bytes kept, none when the server's last answer for it still holds
   * (nothing asked), or a request, cancelled when `signal` aborts.
   */
  async still(timeUs: number, signal: AbortSignal): Promise<StillGot> {
    let blob = this.blobs.get(timeUs);
    if (blob) {
      if (__SW_TEST_HOOKS__) this.hitCount++;
      this.blobs.delete(timeUs);
      this.blobs.set(timeUs, blob);
    } else {
      if (signal.aborted || this.disposed) return { kind: 'aborted' };
      const refused = this.refusals.get(timeUs);
      if (refused !== undefined && this.options.clock.now() < refused) return { kind: 'none' };
      if (__SW_TEST_HOOKS__) this.fetchedStills.push(timeUs);
      let reply: StillReply;
      if (__SW_TEST_HOOKS__) this.outstanding++;
      try {
        reply = await this.options.still(timeUs, signal);
      } catch {
        reply = { ok: false, status: 0 };
      } finally {
        if (__SW_TEST_HOOKS__) this.outstanding--;
      }
      if (signal.aborted || this.disposed) return { kind: 'aborted' };
      // An exact hit or nothing: a still of another time is not this one.
      if (!reply.ok || reply.pictureUs !== timeUs) {
        this.refuse(timeUs, !reply.ok && stillFailure(reply.status) === 'transient' ? this.options.clock.now() + STILL_EXPIRY_MS : Infinity);
        return { kind: 'none' };
      }
      this.refusals.delete(timeUs);
      blob = reply.blob;
      this.blobs.set(timeUs, blob);
      while (this.blobs.size > MAX_STILL_BLOBS) this.blobs.delete(this.blobs.keys().next().value as number);
    }
    try {
      const bitmap = await this.options.decode(blob);
      if (signal.aborted || this.disposed) {
        bitmap.close();
        return { kind: 'aborted' };
      }
      return { kind: 'still', pictureUs: timeUs, bitmap, blob };
    } catch {
      return { kind: 'none' };
    }
  }

  /** Cancels every request for times and forgets what it kept. */
  dispose(): void {
    this.disposed = true;
    for (const entry of this.windows.values()) entry.load?.controller.abort();
    this.windows.clear();
    this.blobs.clear();
    this.refusals.clear();
  }

  private refuse(timeUs: number, until: number): void {
    this.refusals.delete(timeUs);
    this.refusals.set(timeUs, until);
    while (this.refusals.size > MAX_STILL_REFUSALS) this.refusals.delete(this.refusals.keys().next().value as number);
  }

  private startLoad(startUs: number, entry: Window): Load {
    const controller = new AbortController();
    if (__SW_TEST_HOOKS__) this.askedWindows.push(startUs);
    const endUs = startUs + STILL_WINDOW_US;
    const askedAtUs = this.options.serverNowUs();
    const load: Load = {
      controller,
      users: 0,
      promise: this.pages(startUs, endUs, controller.signal).then((got) => {
        if (entry.load === load) entry.load = null;
        // Cancelled (nobody wanted it, or the store went): what was known before stays as it was.
        if (got.kind === 'aborted' || this.disposed) return;
        const now = this.options.clock.now();
        if (got.kind === 'times') {
          entry.times = got.times;
          entry.expiresAt = endUs > askedAtUs ? now + STILL_EXPIRY_MS : Infinity;
        } else if (got.kind === 'final') {
          // A refusal (403, 404) is an answer: none, for good.
          entry.times = [];
          entry.expiresAt = Infinity;
        } else {
          // Not listed for now: the times it had, if any, else none, until the answer expires.
          entry.times = entry.times ?? [];
          entry.expiresAt = now + STILL_EXPIRY_MS;
        }
        this.windows.delete(startUs);
        this.windows.set(startUs, entry);
        this.evictWindows();
      }),
    };
    entry.load = load;
    this.windows.set(startUs, entry);
    return load;
  }

  /** The times held in [loUs, hiUs), or the first window there whose times are not held. */
  private timesIn(loUs: number, hiUs: number): number[] | { kind: 'unknown'; windowUs: number } {
    const out: number[] = [];
    for (let start = stillWindowOf(loUs); start < hiUs; start += STILL_WINDOW_US) {
      const entry = this.windows.get(start);
      if (!entry || !this.holds(entry)) return { kind: 'unknown', windowUs: start };
      for (const t of entry.times!) if (t >= loUs && t < hiUs) out.push(t);
    }
    return out;
  }

  private holds(entry: Window): boolean {
    return entry.times !== null && this.options.clock.now() < entry.expiresAt;
  }

  private async pages(startUs: number, endUs: number, signal: AbortSignal):
    Promise<{ kind: 'times'; times: readonly number[] } | { kind: 'final' | 'transient' | 'aborted' }> {
    const all: number[] = [];
    let from = startUs;
    for (let page = 0; page < STILL_TIMES_PAGES && from < endUs; page++) {
      if (signal.aborted || this.disposed) return { kind: 'aborted' };
      let reply: TimesReply;
      if (__SW_TEST_HOOKS__) this.outstanding++;
      try {
        reply = await this.options.times(from, endUs, STILL_TIMES_LIMIT, signal);
      } catch {
        reply = { ok: false, status: 0 };
      } finally {
        if (__SW_TEST_HOOKS__) this.outstanding--;
      }
      if (signal.aborted || this.disposed) return { kind: 'aborted' };
      if (!reply.ok) {
        const failure = stillFailure(reply.status);
        // A later page refused keeps the pages before it; one not given for now makes the whole window expire.
        if (page > 0 && failure === 'final') return { kind: 'times', times: all };
        return { kind: failure };
      }
      for (const t of reply.times) if (t >= from && t < endUs) all.push(t);
      if (reply.times.length < STILL_TIMES_LIMIT) break;
      from = reply.times[reply.times.length - 1] + 1;
    }
    return { kind: 'times', times: all };
  }

  private evictWindows(): void {
    while (this.windows.size > MAX_STILL_WINDOWS) {
      const oldest = [...this.windows].find(([, w]) => !w.load);
      if (!oldest) return;
      this.windows.delete(oldest[0]);
    }
  }
}

/** What one asker shows: the still answering the last ask answered, or null with none there. */
export type StillView = {
  /** The time the answer is for (the ask's `atUs`), or null before the first answer. */
  readonly forUs: number | null;
  /** The still's own time, or null when there is none near `forUs`. */
  readonly pictureUs: number | null;
  readonly bitmap: StillBitmap | null;
};

/** Counted for tests (only in the test build; 0 in the shipped one): asks sent on to the store (a window or a still), answers given, asks coalesced. */
export type StillReadout = { asked: number; answered: number; coalesced: number; forUs: number | null; pictureUs: number | null };

const NO_STILL: StillView = { forUs: null, pictureUs: null, bitmap: null };
const sameAsk = (a: StillAsk | null, b: StillAsk | null) =>
  a !== null && b !== null && a.atUs === b.atUs && a.loUs === b.loUs && a.hiUs === b.hiUs;

/**
 * The card's still. `ask` sets the time wanted; null: the card is down or over footage, so what it asked for is
 * cancelled (what is shown stays). With nothing in flight the ask is resolved at once from the times held: no still
 * near it answers at once, a known still is fetched (or taken from the bytes kept), an unknown window is loaded and the
 * ask resolved again. With a request in flight the ask waits, replacing any ask waiting before it; when the flight
 * lands its answer is shown (labelled with its own time, it is honest even while the finger has moved on) and the
 * newest ask goes next. A flight unanswered after STILL_ANSWER_WAIT_MS is cancelled before the next starts. An ask
 * answered is not asked again while it stays the one wanted; asked again later (the card back on it), the store
 * answers from what it holds, or asks the server once that has expired. The bitmap shown is closed when another takes
 * its place.
 */
export class StillAsker {
  private state: StillView = NO_STILL;
  private wanted: StillAsk | null = null;
  /** The ask last answered, while the card has stayed on it. */
  private answered: StillAsk | null = null;
  private flying: { ask: StillAsk; controller: AbortController } | null = null;
  private cancelWait?: () => void;
  private asked = 0;
  private answeredCount = 0;
  private coalesced = 0;
  private disposed = false;

  constructor(private readonly store: StillStore, private readonly clock: Clock, private readonly changed: (view: StillView) => void) {}

  get view(): StillView { return this.state; }
  get timers(): number { return this.cancelWait ? 1 : 0; }
  readout(): StillReadout {
    return { asked: this.asked, answered: this.answeredCount, coalesced: this.coalesced, forUs: this.state.forUs, pictureUs: this.state.pictureUs };
  }

  ask(ask: StillAsk | null): void {
    if (this.disposed) return;
    if (ask === null) {
      this.wanted = null;
      this.answered = null;
      this.dropFlight();
      return;
    }
    if (sameAsk(ask, this.wanted)) return;
    if (__SW_TEST_HOOKS__ && this.flying && this.wanted && !sameAsk(this.wanted, this.flying.ask)) this.coalesced++;
    this.wanted = ask;
    this.pump();
  }

  /** Nothing is shown any more: the bitmap is closed, and the next ask starts afresh. A flight under way is cancelled. */
  clear(): void {
    this.wanted = null;
    this.answered = null;
    this.dropFlight();
    this.show(NO_STILL);
  }

  dispose(): void {
    this.clear();
    this.disposed = true;
  }

  /** `loaded`: the window just loaded for this ask; still unknown after it, it counts as none for now. */
  private pump(loaded?: number): void {
    const ask = this.wanted;
    if (this.disposed || this.flying || !ask || sameAsk(ask, this.answered)) return;
    const found = this.store.resolve(ask);
    if (found.kind === 'none' || (found.kind === 'unknown' && found.windowUs === loaded)) {
      this.answer(ask, null, null);
      return;
    }
    if (found.kind === 'still' && found.timeUs === this.state.pictureUs && this.state.bitmap) {
      // The still already shown: no request, no decode.
      this.answer(ask, found.timeUs, this.state.bitmap);
      return;
    }
    const controller = new AbortController();
    const flight = { ask, controller };
    this.flying = flight;
    if (__SW_TEST_HOOKS__) this.asked++;
    this.cancelWait = this.clock.after(STILL_ANSWER_WAIT_MS, () => {
      this.cancelWait = undefined;
      if (this.flying !== flight) return;
      // Cancelled before anything else is asked, then answered: no still for now.
      this.flying = null;
      controller.abort();
      this.answer(ask, null, null);
    });
    const land = () => {
      if (this.flying !== flight || this.disposed) return false;
      this.flying = null;
      this.cancelWait?.();
      this.cancelWait = undefined;
      return true;
    };
    if (found.kind === 'unknown') {
      void this.store.loadWindow(found.windowUs, controller.signal).then(() => {
        if (land()) this.pump(found.windowUs);
      });
      return;
    }
    void this.store.still(found.timeUs, controller.signal).then((got) => {
      if (!land()) {
        if (got.kind === 'still') got.bitmap.close();
        return;
      }
      if (got.kind === 'still') this.answer(ask, got.pictureUs, got.bitmap);
      else this.answer(ask, null, null);
    });
  }

  private answer(ask: StillAsk, pictureUs: number | null, bitmap: StillBitmap | null): void {
    if (__SW_TEST_HOOKS__) this.answeredCount++;
    this.answered = ask;
    this.show({ forUs: ask.atUs, pictureUs, bitmap });
    this.pump();
  }

  private dropFlight(): void {
    const flight = this.flying;
    this.flying = null;
    this.cancelWait?.();
    this.cancelWait = undefined;
    flight?.controller.abort();
  }

  private show(next: StillView): void {
    const before = this.state;
    if (before.forUs === next.forUs && before.pictureUs === next.pictureUs && before.bitmap === next.bitmap) return;
    this.state = next;
    if (before.bitmap && before.bitmap !== next.bitmap) before.bitmap.close();
    this.changed(next);
  }
}

/**
 * The gap the picture on screen is paused in: `id` names the seek or the stop that put the playhead there (a new one
 * for each), `atUs` is the playhead, and [startUs, endUs) is the lane's exact gap, from the server's Gap notice.
 */
export type PausedGap = { readonly id: number; readonly atUs: number; readonly startUs: number; readonly endUs: number };

/**
 * What the playback's state means for the still on screen: a stop paused in a gap; a picture on its way after one (a
 * seek under way, or paused on a recorded picture, which a step's picture replaces), with the time of the recorded
 * picture there now; or neither (live, playing, no recorded picture).
 */
export type StillStop =
  | { readonly kind: 'stop'; readonly gap: PausedGap }
  | { readonly kind: 'handoff'; readonly pictureUs: number | null; readonly seeking: boolean }
  | { readonly kind: 'none' };

const NO_STOP: StillStop = { kind: 'none' };

/** The `StillStop` of a playback view; `live`: the timeline is live. */
export function stillStopOf(view: Pick<PlaybackView, 'kind' | 'gap' | 'pictureUs' | 'recordedShown'> & Partial<Pick<PlaybackView, 'heldUs'>>, live: boolean): StillStop {
  // The live picture that was paused on stays, also where nothing is recorded.
  if (live || view.heldUs != null) return NO_STOP;
  const g = view.gap;
  if (view.kind === 'gap' && g && !g.playing && g.id !== undefined && g.startUs !== undefined && g.endUs !== undefined) {
    return { kind: 'stop', gap: { id: g.id, atUs: g.atUs, startUs: g.startUs, endUs: g.endUs } };
  }
  if (view.kind === 'seeking' || (view.kind === 'paused' && view.recordedShown)) {
    return { kind: 'handoff', pictureUs: view.pictureUs, seeking: view.kind === 'seeking' };
  }
  return NO_STOP;
}

/**
 * What the picture on screen shows in a gap: a still, with its time and its stored bytes (what Snapshot saves), or
 * nothing (the gap message alone).
 */
export type GapStillView = { readonly pictureUs: number; readonly bitmap: StillBitmap; readonly blob: Blob } | null;

/**
 * Counted for tests (only in the test build; 0 in the shipped one): `asked` the stills looked for (the stop's nearest, a step's), `answered` those resolved;
 * `stepping` the step under way (from its still, or to it once known); `stopAtUs` where the playhead came to the gap
 * (the seek's time), before it moved onto a still; `handoff`, the still stays after its stop until another picture draws.
 */
export type GapStillReadout = {
  asked: number; answered: number; pictureUs: number | null; stepping: number | null; steppedLane: number;
  stopAtUs: number | null; handoff: boolean;
};

type Direction = 'backward' | 'forward';
/** Work for one stop: cancelled through its controller, ended by its timer. */
type Work = { readonly controller: AbortController; readonly gapId: number; cancelTimer: () => void };
type Step = Work & { readonly direction: Direction; readonly fromUs: number; targetUs: number | null };

/**
 * The picture on screen paused in a gap: the still nearest the playhead inside the lane's exact gap, shown in
 * place of the dimmed held picture, with the playhead moved onto the still's time (`moveTo`), so the clock gives the
 * time of the picture on screen.
 *
 * Everything belongs to the stop: a still that lands after another seek, a step of the recorded picture, live or Play
 * is dropped, never drawn, and never moves the playhead. A still shown stays until the picture taking its place draws:
 * the next stop's still, or the recorded picture a seek or a step brings (`follow` with a handoff). It
 * goes at once for live, Play, or a stop with no still near.
 *
 * A step goes to the still before or after the one shown, inside the gap, and resolves to exactly one thing within
 * STILL_STEP_WAIT_MS, from the list of stills to the image decoded: that still drawn, or one step of the recorded
 * picture (`stepLane`) when there is no still that way, its image cannot be had, or the time is up. `step` says `none`
 * when it knows at once that there is no still that way: the screen steps the recorded picture itself.
 */
export class GapStill {
  private gap: PausedGap | null = null;
  private stopAtUs: number | null = null;
  private shown: GapStillView = null;
  private settling: Work | null = null;
  private stepping: Step | null = null;
  /** The stop ended by a seek or a step: the recorded picture's time then, and whether a seek was on its way. */
  private leaving: { pictureUs: number | null; seeking: boolean } | null = null;
  private asked = 0;
  private answered = 0;
  private steppedLane = 0;
  private disposed = false;

  constructor(private readonly store: StillStore, private readonly clock: Clock, private readonly changed: (view: GapStillView) => void,
    private readonly moveTo: (timeUs: number) => void, private readonly stepLane: (direction: Direction) => void) {}

  get view(): GapStillView { return this.shown; }
  get timers(): number { return (this.settling ? 1 : 0) + (this.stepping ? 1 : 0); }
  readout(): GapStillReadout {
    return {
      asked: this.asked, answered: this.answered, pictureUs: this.shown?.pictureUs ?? null,
      stepping: this.stepping ? this.stepping.targetUs ?? this.stepping.fromUs : null, steppedLane: this.steppedLane,
      stopAtUs: this.stopAtUs, handoff: this.leaving !== null,
    };
  }

  /** The playback's state changed (`stillStopOf`): called as it changes, so nothing of an ended stop lands after it. */
  follow(stop: StillStop): void {
    if (this.disposed) return;
    if (stop.kind === 'stop') {
      if (this.gap && stop.gap.id === this.gap.id) {
        // The same stop: the playhead moved onto the still shown (or a step's).
        this.gap = stop.gap;
        return;
      }
      this.stopWork()();
      this.leaving = null;
      this.gap = stop.gap;
      this.stopAtUs = stop.gap.atUs;
      this.settle();
      return;
    }
    if (stop.kind === 'handoff') {
      if (this.gap) {
        // A seek or a step ended the stop: what was on its way is cancelled, and the still shown stays until the
        // picture taking its place is drawn.
        this.stopWork()();
        this.gap = null;
        this.stopAtUs = null;
        this.leaving = this.shown ? { pictureUs: stop.pictureUs, seeking: stop.seeking } : null;
        return;
      }
      const leaving = this.leaving;
      if (leaving && (stop.pictureUs !== leaving.pictureUs || (leaving.seeking && !stop.seeking))) {
        this.leaving = null;
        this.publish(null);
      }
      return;
    }
    this.stopWork()();
    this.gap = null;
    this.stopAtUs = null;
    this.leaving = null;
    this.publish(null);
  }

  /** One still back or forward. `none`: no still that way in this gap (the screen steps the recorded picture instead). */
  step(direction: Direction): 'moved' | 'none' {
    const gap = this.gap;
    if (!gap || this.disposed) return 'none';
    const current = this.stepping;
    // A press the same way while the step still looks for its still goes with it.
    if (current && current.targetUs === null && current.direction === direction) return 'moved';
    const fromUs = current?.targetUs ?? this.shown?.pictureUs ?? gap.atUs;
    const found = this.store.neighbour(fromUs, direction, gap.startUs, gap.endUs);
    if (found.kind === 'none') return 'none';
    // The new step's request goes before anything on its way is cancelled, so a window both want is asked once.
    const stopBefore = this.stopWork();
    const step: Step = { controller: new AbortController(), gapId: gap.id, direction, fromUs, targetUs: null, cancelTimer: () => {} };
    this.stepping = step;
    if (__SW_TEST_HOOKS__) this.asked++;
    step.cancelTimer = this.clock.after(STILL_STEP_WAIT_MS, () => {
      if (this.stepping !== step) return;
      // Out of time, wherever it was: cancelled, and one step of the recorded picture. The still shown stays.
      this.stepping = null;
      step.controller.abort();
      if (__SW_TEST_HOOKS__) this.answered++;
      this.laneStep(direction);
    });
    if (found.kind === 'still') this.fetchStep(step, found.timeUs);
    else this.lookFor(step, found.windowUs);
    stopBefore();
    return 'moved';
  }

  dispose(): void {
    this.stopWork()();
    this.gap = null;
    this.leaving = null;
    this.publish(null);
    this.disposed = true;
  }

  /** The still nearest the playhead, unless it is the one shown. `loaded`: the window just loaded for it. */
  private settle(loaded?: number): void {
    const gap = this.gap;
    if (!gap || this.disposed || this.settling || this.stepping) return;
    const found = this.store.resolve(stillAsk(gap.atUs, gap));
    if (found.kind === 'unknown' && found.windowUs !== loaded) {
      const work = this.startSettling(gap);
      void this.store.loadWindow(found.windowUs, work.controller.signal).then(() => {
        if (this.endSettling(work)) this.settle(found.windowUs);
      });
      return;
    }
    if (found.kind !== 'still') {
      if (__SW_TEST_HOOKS__) this.answered++;
      this.publish(null);
      return;
    }
    if (found.timeUs === this.shown?.pictureUs) {
      // The still already on screen (a seek near it): the playhead onto it, nothing asked.
      if (__SW_TEST_HOOKS__) this.answered++;
      if (found.timeUs !== gap.atUs) this.moveTo(found.timeUs);
      return;
    }
    const work = this.startSettling(gap);
    void this.store.still(found.timeUs, work.controller.signal).then((got) => {
      if (!this.endSettling(work)) {
        if (got.kind === 'still') got.bitmap.close();
        return;
      }
      if (__SW_TEST_HOOKS__) this.answered++;
      if (!this.showStill(got)) this.publish(null);
    });
  }

  /** The stop's own work, answered as none if it takes longer than STILL_ANSWER_WAIT_MS (cancelled first). */
  private startSettling(gap: PausedGap): Work {
    const work: Work = { controller: new AbortController(), gapId: gap.id, cancelTimer: () => {} };
    this.settling = work;
    if (__SW_TEST_HOOKS__) this.asked++;
    work.cancelTimer = this.clock.after(STILL_ANSWER_WAIT_MS, () => {
      if (this.settling !== work) return;
      this.settling = null;
      work.controller.abort();
      if (__SW_TEST_HOOKS__) this.answered++;
      this.publish(null);
    });
    return work;
  }

  /** The stop's work landed: true when it is still the one wanted (not cancelled, the same stop), which it then ends. */
  private endSettling(work: Work): boolean {
    if (this.settling !== work || this.disposed || this.gap?.id !== work.gapId) return false;
    this.settling = null;
    work.cancelTimer();
    return true;
  }

  /** A step looking for its still: on through windows with none to the gap's edge. */
  private lookFor(step: Step, windowUs: number): void {
    void this.store.loadWindow(windowUs, step.controller.signal).then(() => {
      const gap = this.gap;
      if (!this.current(step) || !gap) return;
      const found = this.store.neighbour(step.fromUs, step.direction, gap.startUs, gap.endUs);
      if (found.kind === 'unknown' && found.windowUs !== windowUs) this.lookFor(step, found.windowUs);
      else if (found.kind === 'still') this.fetchStep(step, found.timeUs);
      else this.endStep(step, null);
    });
  }

  private fetchStep(step: Step, timeUs: number): void {
    step.targetUs = timeUs;
    void this.store.still(timeUs, step.controller.signal).then((got) => {
      if (this.current(step)) this.endStep(step, got);
      else if (got.kind === 'still') got.bitmap.close();
    });
  }

  private current(step: Step): boolean {
    return this.stepping === step && !this.disposed && this.gap?.id === step.gapId;
  }

  /** The step's one outcome: its still drawn, or one step of the recorded picture. */
  private endStep(step: Step, got: StillGot | null): void {
    this.stepping = null;
    step.cancelTimer();
    if (__SW_TEST_HOOKS__) this.answered++;
    if (got && this.showStill(got)) return;
    this.laneStep(step.direction);
  }

  /** Shows a still of this gap, the playhead moved onto it; false (its bitmap let go) for anything else. */
  private showStill(got: StillGot): boolean {
    const gap = this.gap;
    if (got.kind !== 'still') return false;
    if (!gap || got.pictureUs < gap.startUs || got.pictureUs >= gap.endUs) {
      got.bitmap.close();
      return false;
    }
    this.publish({ pictureUs: got.pictureUs, bitmap: got.bitmap, blob: got.blob });
    if (got.pictureUs !== gap.atUs) this.moveTo(got.pictureUs);
    return true;
  }

  private laneStep(direction: Direction): void {
    this.steppedLane++;
    this.stepLane(direction);
  }

  /** Takes the stop's work and the step away; the returned call cancels them (so a new request can go first). */
  private stopWork(): () => void {
    const works = [this.settling, this.stepping];
    this.settling = null;
    this.stepping = null;
    return () => {
      for (const work of works) {
        if (!work) continue;
        work.cancelTimer();
        work.controller.abort();
      }
    };
  }

  private publish(view: GapStillView): void {
    const before = this.shown;
    if (view === before || (view && before && view.pictureUs === before.pictureUs && view.bitmap === before.bitmap)) return;
    this.shown = view;
    if (before && before.bitmap !== view?.bitmap) before.bitmap.close();
    this.changed(view);
  }
}

/** The calls the fetchers make: the session's client (`Control`), whose 401 the session takes as signed out. */
export type StillsClient = {
  pictureTimes(id: string, params: { start_us: number; end_us: number; limit: number }, signal?: AbortSignal):
    Promise<{ ok: true; value: { times_us: number[] } } | { ok: false; status?: number }>;
  pictureAt(id: string, atUs: number, signal?: AbortSignal): Promise<Response | null>;
};

/** `GET /v0/cameras/{id}/pictures` through the session's client. */
export function timesFetcher(client: StillsClient, cameraId: string): TimesFetcher {
  return async (startUs, endUs, limit, signal) => {
    const result = await client.pictureTimes(cameraId, { start_us: Math.floor(startUs), end_us: Math.floor(endUs), limit }, signal);
    return result.ok ? { ok: true, times: result.value.times_us } : { ok: false, status: result.status ?? 0 };
  };
}

/**
 * A still from its reply, with its time from the header that gives it; an answer without one is not a still (counted as
 * 502). The body of an answer not used is cancelled, not left to download.
 */
async function stillOf(response: Response | null, timeHeader: string): Promise<StillReply> {
  if (!response) return { ok: false, status: 0 };
  const header = response.headers.get(timeHeader) ?? '';
  const at = /^\d+$/.test(header) ? Number(header) : NaN;
  if (!response.ok || !Number.isSafeInteger(at)) {
    void response.body?.cancel().catch(() => {});
    return { ok: false, status: response.ok ? 502 : response.status };
  }
  try {
    return { ok: true, blob: await response.blob(), pictureUs: at };
  } catch {
    return { ok: false, status: 0 };
  }
}

/** `GET /v0/cameras/{id}/picture` at a still's exact time (tolerance 0) through the session's client. */
export function stillFetcher(client: StillsClient, cameraId: string): StillFetcher {
  return async (atUs, signal) => stillOf(await client.pictureAt(cameraId, atUs, signal), 'X-Picture-Us');
}

/** Snapshot of a still: its stored bytes as they are, named with the camera and the still's own time ("… 11-43-10.webp"). */
export function stillFileName(cameraName: string, pictureUs: number, timeZone: string, type: string): string {
  const extension = type === 'image/jpeg' ? 'jpg' : type === 'image/png' ? 'png' : 'webp';
  return snapshotFileName(cameraName, pictureUs, timeZone).replace(/\.png$/, `.${extension}`);
}

/** Snapshot's toast for a still: "Saved a still from 11:43:10 · 320 px". */
export const stillSavedText = (pictureUs: number, width: number, timeZone: string): string =>
  `Saved a still from ${formatTime(pictureUs, timeZone, true)} · ${width} px`;

/** Said in the screen's polite live region when a seek or a step lands on a still: "Still from 11:43:10, no video here". */
export const stillAnnouncement = (pictureUs: number, timeZone: string): string =>
  `Still from ${formatTime(pictureUs, timeZone, true)}, no video here`;

/** The leading words on the gap still chip: names the small preview still when no full-size timed still is drawn. */
export const stillChipLabel = (source: 'preview' | 'timed'): string =>
  source === 'timed' ? 'Still' : 'Small still';

/**
 * The time added to the still chip when the still's timestamp differs from the playhead by a second or more;
 * null when they are within a second or no playhead time is given.
 */
export function stillChipTime(pictureUs: number, playheadUs: number | null, timeZone: string): string | null {
  if (playheadUs === null || Math.abs(pictureUs - playheadUs) < 1_000_000) return null;
  return formatTime(pictureUs, timeZone, true);
}

// --- Full-size timed stills in a gap (capability stills.timed) ------------------------------------------------

/** Maximum compressed full-size timed stills kept in memory per camera screen (LRU, keyed by exact `X-Still-Us`). */
export const MAX_TIMED_STILL_BLOBS = 32;

/** The calls `timedStillListFetcher` and `timedStillFetcher` make on the session's client (`Control`). */
export type TimedStillsClient = {
  timedStills(id: string, params: { from: number; to: number; limit?: number }, signal?: AbortSignal):
    Promise<{ ok: true; value: { items: readonly unknown[] } } | { ok: false; status?: number }>;
  timedStillNearest(id: string, tUs: number, signal?: AbortSignal): Promise<Response | null>;
};

export type TimedStillListReply = { readonly ok: true; readonly hasAny: boolean } | { readonly ok: false; readonly status: number };
export type TimedStillListFetcher = (fromUs: number, toUs: number, signal: AbortSignal) => Promise<TimedStillListReply>;
export type TimedStillFetcher = (tUs: number, signal: AbortSignal) => Promise<StillReply>;

/** `GET /v0/cameras/{id}/stills?from=&to=&limit=1` through the session's client. */
export function timedStillListFetcher(client: Pick<TimedStillsClient, 'timedStills'>, cameraId: string): TimedStillListFetcher {
  return async (fromUs, toUs, signal) => {
    const from = Math.floor(fromUs);
    const to = Math.max(from + 1, Math.floor(toUs));
    const result = await client.timedStills(cameraId, { from, to, limit: 1 }, signal);
    return result.ok ? { ok: true, hasAny: result.value.items.length > 0 } : { ok: false, status: result.status ?? 0 };
  };
}

/** `GET /v0/cameras/{id}/stills/nearest?t=` through the session's client. */
export function timedStillFetcher(client: Pick<TimedStillsClient, 'timedStillNearest'>, cameraId: string): TimedStillFetcher {
  return async (tUs, signal) => stillOf(await client.timedStillNearest(cameraId, tUs, signal), 'X-Still-Us');
}

/** The three drag states the camera screen passes to `timedGapTargetOf`. */
export type TimedScrubState =
  | { readonly kind: 'none' }
  | { readonly kind: 'gap'; readonly timeUs: number; readonly startUs: number; readonly endUs: number }
  | { readonly kind: 'footage' };

/** A gap target passed to `TimedStillController.follow`. */
export type TimedGapEntry = {
  readonly kind: 'gap';
  readonly key: string;
  readonly targetUs: number;
  readonly startUs: number;
  readonly endUs: number;
  readonly fromScrub?: boolean;
};

/** What the camera screen wants from `TimedStillController`. */
export type TimedGapTarget =
  | TimedGapEntry
  | { readonly kind: 'handoff'; readonly pictureUs: number | null; readonly seeking: boolean }
  | { readonly kind: 'none' };

/**
 * Computes the full-size timed still target from playback state, live flag, and the three drag states
 * (`none`, `gap`, or `footage`). Never fetches while video is playing or live, and clears immediately when
 * dragging over footage instead of following an older paused gap.
 */
export function timedGapTargetOf(
  view: Pick<PlaybackView, 'kind' | 'gap' | 'pictureUs' | 'recordedShown'> & Partial<Pick<PlaybackView, 'heldUs'>>,
  live: boolean,
  scrub: TimedScrubState,
  stepGen = 0,
): TimedGapTarget {
  if (live || view.kind === 'playing' || view.kind === 'following' || (view.kind === 'gap' && view.gap?.playing)) {
    return { kind: 'none' };
  }
  if (scrub.kind === 'footage') return { kind: 'none' };
  if (scrub.kind === 'gap') {
    const t = Math.floor(scrub.timeUs);
    return {
      kind: 'gap', key: `scrub:${t}`, targetUs: t,
      startUs: Math.floor(scrub.startUs), endUs: Math.floor(scrub.endUs), fromScrub: true,
    };
  }
  if (view.heldUs != null) return { kind: 'none' };
  if (
    view.kind === 'gap' && view.gap && !view.gap.playing
    && view.gap.id !== undefined && view.gap.startUs !== undefined && view.gap.endUs !== undefined
  ) {
    return {
      kind: 'gap', key: `gap:${view.gap.id}:${stepGen}`, targetUs: Math.floor(view.gap.atUs),
      startUs: Math.floor(view.gap.startUs), endUs: Math.floor(view.gap.endUs), fromScrub: false,
    };
  }
  if (view.kind === 'seeking' || (view.kind === 'paused' && view.recordedShown)) {
    return { kind: 'handoff', pictureUs: view.pictureUs, seeking: view.kind === 'seeking' };
  }
  return { kind: 'none' };
}

export type TimedStillReadout = {
  readonly lists: number;
  readonly fetched: readonly number[];
  readonly hits: number;
  readonly aborted: number;
  readonly inFlight: number;
  readonly mostInFlight: number;
  readonly pictureUs: number | null;
};

/**
 * Full-size timed still controller for the camera screen in a gap (paused or scrubbing where there is no video).
 * Probes each gap once via `GET /cameras/{id}/stills?from=&to=&limit=1` so empty gaps never issue `nearest` 404s,
 * remembering the answer per gap while on the camera (re-asking only when a gap grows at its live end). Fetches at
 * most one still at a time, serializes decodes (latest target wins), cancels in-flight fetches when the playhead
 * moves away or play starts, and caches compressed blobs (up to `MAX_TIMED_STILL_BLOBS`) by exact `X-Still-Us`.
 */
export class TimedStillController {
  private readonly blobs = new Map<number, Blob>();
  private readonly gapProbes = new Map<number, { endUs: number; hasAny: boolean }>();
  private readonly maxBlobs: number;
  private shown: GapStillView = null;
  private activeTarget: TimedGapEntry | null = null;
  private probing: { readonly startUs: number; readonly endUs: number; readonly controller: AbortController; counted: boolean } | null = null;
  private flying: { readonly key: string; readonly controller: AbortController; counted: boolean } | null = null;
  private decoding = false;
  private pendingDecode: { readonly key: string; readonly pictureUs: number; readonly blob: Blob } | null = null;
  private leaving: { readonly pictureUs: number | null; readonly seeking: boolean } | null = null;
  private listCount = 0;
  private readonly fetchedList: number[] = [];
  private hitCount = 0;
  private abortedCount = 0;
  private inFlight = 0;
  private mostInFlight = 0;
  private disposed = false;

  constructor(private readonly options: {
    list: TimedStillListFetcher;
    fetch: TimedStillFetcher;
    decode: StillDecoder;
    changed: (view: GapStillView) => void;
    maxBlobs?: number;
  }) {
    this.maxBlobs = options.maxBlobs ?? MAX_TIMED_STILL_BLOBS;
  }

  get view(): GapStillView { return this.shown; }

  readout(): TimedStillReadout {
    return {
      lists: this.listCount,
      fetched: [...this.fetchedList],
      hits: this.hitCount,
      aborted: this.abortedCount,
      inFlight: this.inFlight,
      mostInFlight: this.mostInFlight,
      pictureUs: this.shown?.pictureUs ?? null,
    };
  }

  follow(target: TimedGapTarget): void {
    if (this.disposed) return;
    if (target.kind === 'none') {
      this.abortProbe();
      this.abortFlight();
      this.pendingDecode = null;
      this.activeTarget = null;
      this.leaving = null;
      this.publish(null);
      return;
    }
    if (target.kind === 'handoff') {
      if (this.activeTarget !== null) {
        const wasScrub = Boolean(this.activeTarget.fromScrub);
        this.abortProbe();
        this.abortFlight();
        this.pendingDecode = null;
        this.activeTarget = null;
        // A cancelled scrub leaves playback paused on the same footage frame with no seek under way: clear at once.
        if (wasScrub && !target.seeking) {
          this.leaving = null;
          this.publish(null);
          return;
        }
        this.leaving = this.shown ? { pictureUs: target.pictureUs, seeking: target.seeking } : null;
        return;
      }
      const leaving = this.leaving;
      if (leaving && (target.pictureUs !== leaving.pictureUs || (leaving.seeking && !target.seeking))) {
        this.leaving = null;
        this.publish(null);
      }
      return;
    }
    if (this.activeTarget && target.key === this.activeTarget.key && target.endUs <= this.activeTarget.endUs) return;
    this.abortFlight();
    this.pendingDecode = null;
    this.leaving = null;
    this.activeTarget = target;
    const startUs = Math.floor(target.startUs);
    const endUs = Math.max(startUs + 1, Math.floor(target.endUs));
    const known = this.knownGapHasAny(startUs, endUs);
    if (known === false) {
      this.abortProbe();
      this.publish(null);
      return;
    }
    if (known === true) {
      this.abortProbe();
      this.startNearest(target);
      return;
    }
    // Probe once for this gap's span (coalescing moves inside the same gap while the list request is in flight).
    if (this.probing && this.probing.startUs <= startUs && this.probing.endUs >= endUs) return;
    this.abortProbe();
    const probe = { startUs, endUs, controller: new AbortController(), counted: false };
    this.probing = probe;
    void this.runProbe(probe);
  }

  dispose(): void {
    this.abortProbe();
    this.abortFlight();
    this.pendingDecode = null;
    this.activeTarget = null;
    this.leaving = null;
    this.blobs.clear();
    this.gapProbes.clear();
    this.publish(null);
    this.disposed = true;
  }

  private knownGapHasAny(startUs: number, endUs: number): boolean | null {
    const exact = this.gapProbes.get(startUs);
    if (exact) {
      if (exact.hasAny && endUs >= exact.endUs) {
        exact.endUs = endUs;
        return true;
      }
      if (!exact.hasAny && endUs <= exact.endUs) return false;
      if (exact.hasAny && endUs <= exact.endUs) return true;
      // Same startUs, previously empty, and the gap grew at its live end -> ask again.
      return null;
    }
    for (const [entryStart, entry] of this.gapProbes) {
      if (!entry.hasAny && entryStart <= startUs && entry.endUs >= endUs) return false;
      if (entry.hasAny && entryStart >= startUs && entry.endUs <= endUs) return true;
    }
    return null;
  }

  private async runProbe(probe: { readonly startUs: number; readonly endUs: number; readonly controller: AbortController; counted: boolean }): Promise<void> {
    if (__SW_TEST_HOOKS__) {
      this.listCount++;
      probe.counted = true;
      this.inFlight++;
      this.mostInFlight = Math.max(this.mostInFlight, this.inFlight);
    }
    let reply: TimedStillListReply;
    try {
      reply = await this.options.list(probe.startUs, probe.endUs, probe.controller.signal);
    } catch {
      reply = { ok: false, status: 0 };
    } finally {
      if (__SW_TEST_HOOKS__ && probe.counted) {
        probe.counted = false;
        this.inFlight--;
      }
    }
    if (this.probing !== probe || this.disposed || probe.controller.signal.aborted) return;
    this.probing = null;
    if (!reply.ok) {
      this.publish(null);
      return;
    }
    this.gapProbes.set(probe.startUs, { endUs: probe.endUs, hasAny: reply.hasAny });
    const target = this.activeTarget;
    if (!target) return;
    if (!reply.hasAny) {
      this.publish(null);
      return;
    }
    this.startNearest(target);
  }

  private startNearest(target: TimedGapEntry): void {
    if (this.shown?.pictureUs === target.targetUs) return;
    const cached = this.blobs.get(target.targetUs);
    if (cached) {
      if (__SW_TEST_HOOKS__) this.hitCount++;
      this.blobs.delete(target.targetUs);
      this.blobs.set(target.targetUs, cached);
      this.enqueueDecode(target.key, target.targetUs, cached);
      return;
    }
    // Keep whatever is currently drawn (previous full-size still, or preview still when null) until the new still lands.
    const controller = new AbortController();
    const flight = { key: target.key, controller, counted: false };
    this.flying = flight;
    void this.load(flight, target.targetUs);
  }

  private async load(flight: { readonly key: string; readonly controller: AbortController; counted: boolean }, targetUs: number): Promise<void> {
    if (__SW_TEST_HOOKS__) {
      this.fetchedList.push(targetUs);
      flight.counted = true;
      this.inFlight++;
      this.mostInFlight = Math.max(this.mostInFlight, this.inFlight);
    }
    let reply: StillReply;
    try {
      reply = await this.options.fetch(targetUs, flight.controller.signal);
    } catch {
      reply = { ok: false, status: 0 };
    } finally {
      if (__SW_TEST_HOOKS__ && flight.counted) {
        flight.counted = false;
        this.inFlight--;
      }
    }
    if (this.flying !== flight || this.disposed || flight.controller.signal.aborted) return;
    this.flying = null;
    if (!reply.ok) {
      this.publish(null);
      return;
    }
    this.blobs.delete(reply.pictureUs);
    this.blobs.set(reply.pictureUs, reply.blob);
    while (this.blobs.size > this.maxBlobs) this.blobs.delete(this.blobs.keys().next().value as number);
    this.enqueueDecode(flight.key, reply.pictureUs, reply.blob);
  }

  private enqueueDecode(key: string, pictureUs: number, blob: Blob): void {
    if (this.disposed || this.activeTarget?.key !== key) return;
    if (this.decoding) {
      this.pendingDecode = { key, pictureUs, blob };
      return;
    }
    void this.runDecode(key, pictureUs, blob);
  }

  private async runDecode(key: string, pictureUs: number, blob: Blob): Promise<void> {
    this.decoding = true;
    try {
      const bitmap = await this.options.decode(blob);
      if (this.disposed || this.activeTarget?.key !== key) {
        bitmap.close();
      } else {
        this.publish({ pictureUs, bitmap, blob });
      }
    } catch {
      if (!this.disposed && this.activeTarget?.key === key) this.publish(null);
    } finally {
      this.decoding = false;
      const next = this.pendingDecode;
      this.pendingDecode = null;
      if (!this.disposed && next && next.key === this.activeTarget?.key) {
        void this.runDecode(next.key, next.pictureUs, next.blob);
      }
    }
  }

  private abortProbe(): void {
    const probe = this.probing;
    if (!probe) return;
    this.probing = null;
    if (__SW_TEST_HOOKS__ && probe.counted) {
      probe.counted = false;
      this.inFlight--;
    }
    probe.controller.abort();
  }

  private abortFlight(): void {
    const flight = this.flying;
    if (!flight) return;
    this.flying = null;
    if (__SW_TEST_HOOKS__) {
      if (flight.counted) {
        flight.counted = false;
        this.inFlight--;
      }
      this.abortedCount++;
    }
    flight.controller.abort();
  }

  private publish(view: GapStillView): void {
    const before = this.shown;
    if (view === before || (view && before && view.pictureUs === before.pictureUs && view.bitmap === before.bitmap)) return;
    this.shown = view;
    if (before && before.bitmap !== view?.bitmap) before.bitmap.close();
    this.options.changed(view);
  }
}

/** Decodes with the browser's own image decoder. */
export const decodeStill: StillDecoder = (blob) => createImageBitmap(blob);

/**
 * Draws `bitmap` over the whole of `canvas` at its size in device pixels, fitted inside with the camera's `aspect`, or the
 * bitmap's own when it isn't known (black around it), showing only the part `view` names (fractions of the picture, from the picture's zoom) when given.
 * The text stays inside `inView`, the part of the canvas in view, when given. A bitmap already closed draws nothing.
 */
export function paintStill(canvas: HTMLCanvasElement, bitmap: StillBitmap | null, view: { x: number; y: number; w: number; h: number } | null, ratio: number, text?: TextConfig, frame: TextFrame = {}, insets?: TextInsets, aspect?: number): void {
  const width = Math.max(1, Math.round(canvas.clientWidth * ratio));
  const height = Math.max(1, Math.round(canvas.clientHeight * ratio));
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.fillStyle = '#000';
  ctx.fillRect(0, 0, width, height);
  if (!bitmap || !(bitmap.width > 0) || !(bitmap.height > 0)) return;
  const part = view ?? { x: 0, y: 0, w: 1, h: 1 };
  const sw = bitmap.width * part.w;
  const sh = bitmap.height * part.h;
  // A still can be as squeezed as a sub stream's picture. Only the size it is drawn at is corrected.
  const shownWidth = aspect ? bitmap.height * aspect * part.w : sw;
  const scale = Math.min(width / shownWidth, height / sh);
  const dw = shownWidth * scale;
  const dh = sh * scale;
  ctx.imageSmoothingQuality = 'high';
  try {
    ctx.drawImage(bitmap as unknown as CanvasImageSource, bitmap.width * part.x, bitmap.height * part.y, sw, sh, (width - dw) / 2, (height - dh) / 2, dw, dh);
    const shown = { x: (1 - dw / width) / 2, y: (1 - dh / height) / 2, w: dw / width, h: dh / height };
    if (text) paintText(ctx, textFor(ctx, { ratio, shown }, text, frame, insets), ratio);
  } catch {
    // Closed meanwhile: the black stays until the next still.
  }
}
