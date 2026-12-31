// What every incident loader in this folder shares: at most two requests out, retry with backoff, a stop on 401 and 404, keys the server refused, the unavailable state while analysis.v1 is absent, one notification per change, and dispose. Plain TypeScript with no Svelte, DOM or global timers: the clock and the random source are passed in, as in the timeline's CameraCoverage.
import { describe, type Result } from '../../lib/sw/control';

/** Milliseconds now, and `after(ms, run)` returning a function that cancels it (as `Clock` in the timeline's coverage loader). */
export type Clock = {
  now(): number;
  after(ms: number, run: () => void): () => void;
};

type StopReason = 'unauthenticated' | 'not_found';

/**
 * - `unavailable`: the server does not advertise analysis.v1 (or stopped advertising it); nothing is asked for and the mirror's analysis kinds are not read.
 * - `loading`: a request is out.
 * - `loaded`: nothing is out or waiting; what was asked for is here, apart from the keys the server refused.
 * - `failed`: a request waits to be tried again after a network or server failure (`message` says why), and either nothing is out or the server's `Retry-After` holds one. `heldUntil` is when that hold ends (on the loader's clock) while one is still running: nothing is asked for before then, Retry now included; null when none is. A hold outlasts other requests' outcomes (a 404 stop, a reload) and its countdown shows while other requests are out.
 * - `stopped`: the server answered 401 (signed out) or 404 (a camera is gone or may not be played back); nothing more is asked for. A 401 stop lasts until the loader is disposed; a 404 stop ends with another query or a mirror reset, and `unavailable` is reported ahead of it.
 */
type EventsStatus =
  | { readonly kind: 'unavailable' }
  | { readonly kind: 'loading' }
  | { readonly kind: 'loaded' }
  | { readonly kind: 'failed'; readonly message: string; readonly heldUntil: number | null }
  | { readonly kind: 'stopped'; readonly reason: StopReason };

/** At most this many requests out at once from one loader. */
export const MAX_IN_FLIGHT = 2;
/** Retry delays double from 250 ms to a cap of 10 s with half of each as jitter, as `Backoff` in web/src/lib/sw/retry.ts. */
const BACKOFF_BASE_MS = 250;
const BACKOFF_CAP_MS = 10_000;

const UNAVAILABLE: EventsStatus = { kind: 'unavailable' };
const LOADING: EventsStatus = { kind: 'loading' };
const LOADED: EventsStatus = { kind: 'loaded' };
const NO_KEYS: ReadonlySet<string> = new Set();

type Flight = { readonly controller: AbortController };

/** What a reply handler returns: nothing when it took the value, or `'retry'` when the value is not usable yet and the request should be tried again later. */
export type Taken = void | 'retry';

export abstract class EventsLoader {
  protected readonly clock: Clock;
  private readonly random: () => number;
  private readonly listeners = new Set<() => void>();
  private readonly flights = new Map<string, Flight>();
  private readonly retries = new Map<string, () => void>();
  /** When each waiting key is tried again, and the end of the server's `Retry-After` for those that had one. */
  private readonly retryDue = new Map<string, number>();
  private readonly serverHolds = new Map<string, number>();
  private paused = false;
  private refusedKeys: ReadonlySet<string> = NO_KEYS;
  private failures = 0;
  private failure = '';
  private currentStatus: EventsStatus;
  private stoppedFor: StopReason | null = null;
  private changed = false;
  private depth = 0;
  protected disposed = false;
  protected available: boolean;

  protected constructor(clock: Clock, random: (() => number) | undefined, available: boolean) {
    this.clock = clock;
    this.random = random ?? Math.random;
    this.available = available;
    this.currentStatus = available ? LOADED : UNAVAILABLE;
  }

  get status(): EventsStatus {
    return this.currentStatus;
  }

  /** Calls `listener` once after every change to what this loader hands out or to its status, never when nothing changed. Returns the unsubscribe function. */
  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Aborts every request, cancels every timer, drops every listener; every later call does nothing. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.abortAll(false);
    this.listeners.clear();
    this.disposing();
  }

  /** Keys the server refused with a 4xx other than 401, 404, 408 and 429: not asked for again until the loader reloads. */
  protected get refused(): ReadonlySet<string> {
    return this.refusedKeys;
  }

  protected get active(): boolean {
    return !this.disposed && this.available && this.stoppedFor === null && !this.paused;
  }

  protected get stopReason(): StopReason | null {
    return this.stoppedFor;
  }

  protected get freeSlots(): number {
    return MAX_IN_FLIGHT - this.flights.size;
  }

  /** Out, waiting to be retried, or refused: not to be asked for now. */
  protected busy(key: string): boolean {
    return this.flights.has(key) || this.retries.has(key) || this.refusedKeys.has(key);
  }

  protected isOut(key: string): boolean {
    return this.flights.has(key);
  }

  /** Runs `body`, then starts what is wanted, then notifies once if anything changed. Nested calls notify once, at the end of the outermost. */
  protected update(body: () => void): void {
    if (this.disposed) return;
    this.depth++;
    try {
      body();
    } finally {
      this.depth--;
    }
    if (this.depth === 0) this.settle();
  }

  /** Says that what this loader hands out changed; `publish()` and the listeners follow at the end of the update. */
  protected markChanged(): void {
    this.changed = true;
  }

  /** Starts the requests that are wanted while `freeSlots` allows; called after every update while active. */
  protected abstract pump(): void;
  /** Rebuilds what this loader hands out, once per notified change. */
  protected abstract publish(): void;
  /** Called once from dispose(). */
  protected disposing(): void {}

  /** Starts a request under `key`. Its reply is ignored once the key is cancelled, the loader stops, becomes unavailable or is disposed. */
  protected request<T>(
    key: string,
    run: (signal: AbortSignal) => Promise<Result<T>>,
    take: (value: T) => Taken,
    notFound?: () => void,
  ): void {
    const flight: Flight = { controller: new AbortController() };
    this.flights.set(key, flight);
    run(flight.controller.signal).then(
      (result) => this.update(() => this.land(key, flight, result, take, notFound)),
      () => this.update(() => this.landRejected(key, flight)),
    );
  }

  /**
   * Aborts the key's request and cancels its retry. With `keepHold` (a reload of the same key), a retry the server's
   * `Retry-After` still holds stays: the key is not asked for again before then.
   */
  protected cancel(key: string, keepHold = false): void {
    const flight = this.flights.get(key);
    if (flight) {
      flight.controller.abort();
      this.flights.delete(key);
    }
    const retry = this.retries.get(key);
    if (retry && !(keepHold && this.holding(key))) {
      retry();
      this.forgetRetry(key);
    }
  }

  /** Whether the server's `Retry-After` for the key is still running. */
  private holding(key: string): boolean {
    return (this.serverHolds.get(key) ?? 0) > this.clock.now();
  }

  /**
   * Asks again at once (a Retry button or Try again): the keys the server refused, a 404 stop (a camera may be visible
   * again) and the keys waiting out a failure are asked for now, and the next failure waits the shortest time again.
   * A key the server asked to wait (`Retry-After`) still waits until that time is over.
   */
  retryNow(): void {
    this.update(() => {
      for (const [key, cancel] of [...this.retries]) {
        if (this.holding(key)) continue;
        cancel();
        this.forgetRetry(key);
      }
      this.clearRefused();
      this.clearNotFound();
      this.resetBackoff();
      this.markChanged();
    });
  }

  /**
   * Off screen: the requests out are aborted and the waiting retries' timers stopped, keeping what
   * was loaded and when each retry is due. Nothing is asked for until `resume()`.
   */
  pause(): void {
    if (this.disposed || this.paused) return;
    this.paused = true;
    for (const flight of this.flights.values()) flight.controller.abort();
    this.flights.clear();
    for (const [key, cancel] of this.retries) {
      cancel();
      this.retries.set(key, () => {});
    }
  }

  /** Back on screen: what was out is asked for again, and each retry waits only what was left of its time. */
  resume(): void {
    if (this.disposed || !this.paused) return;
    this.update(() => {
      this.paused = false;
      const now = this.clock.now();
      for (const key of this.retries.keys()) this.arm(key, Math.max(0, (this.retryDue.get(key) ?? now) - now));
      this.markChanged();
    });
  }

  private forgetRetry(key: string): void {
    this.retries.delete(key);
    this.retryDue.delete(key);
    this.serverHolds.delete(key);
  }

  /** Lets refused keys be asked for again. */
  protected clearRefused(): void {
    if (this.refusedKeys.size === 0) return;
    this.refusedKeys = NO_KEYS;
    this.markChanged();
  }

  /** Forgets the failures behind the current backoff, so the next retry waits the shortest time. */
  protected resetBackoff(): void {
    this.failures = 0;
  }

  /** Ends a 404 stop so a new query can load (a 401 stop stays: the session has ended). */
  protected clearNotFound(): void {
    if (this.stoppedFor === 'not_found') this.stoppedFor = null;
  }

  /** Becomes available or unavailable; the subclass hears of it through `availabilityChanged`. */
  protected setAvailability(available: boolean): void {
    if (this.available === available) return;
    this.available = available;
    if (!available) {
      this.abortAll(false);
      this.failures = 0;
    }
    this.availabilityChanged(available);
  }

  /** Called when availability changes, inside an update. */
  protected abstract availabilityChanged(available: boolean): void;

  /** Aborts every request and cancels every retry; with `keepHolds`, those the server's `Retry-After` still holds stay. */
  private abortAll(keepHolds: boolean): void {
    for (const flight of this.flights.values()) flight.controller.abort();
    this.flights.clear();
    for (const [key, cancel] of [...this.retries]) {
      if (keepHolds && this.holding(key)) continue;
      cancel();
      this.forgetRetry(key);
    }
  }

  /** Stops asking. A hold another request's `Retry-After` started is kept, so Try again does not resend it early. */
  private stop(reason: StopReason): void {
    this.stoppedFor = reason;
    this.abortAll(true);
  }

  private land<T>(key: string, flight: Flight, result: Result<T>, take: (value: T) => Taken, notFound?: () => void): void {
    if (this.flights.get(key) !== flight) return;
    this.flights.delete(key);
    if (result.ok) {
      if (take(result.value) === 'retry') {
        this.retry(key, 'The server has not finished this incident yet.');
      } else {
        this.failures = 0;
      }
      return;
    }
    if (result.kind === 'api') {
      if (result.status === 401) return this.stop('unauthenticated');
      if (result.status === 404) {
        if (notFound) return notFound();
        return this.stop('not_found');
      }
      const retryable = result.status === 408 || result.status === 429 || result.status >= 500;
      if (!retryable && result.status >= 400 && result.status < 500) {
        const next = new Set(this.refusedKeys);
        next.add(key);
        this.refusedKeys = next;
        this.markChanged();
        return;
      }
      return this.retry(key, describe(result), result.retryAfter ? result.retryAfter * 1_000 : 0);
    }
    this.retry(key, describe(result));
  }

  private landRejected(key: string, flight: Flight): void {
    if (this.flights.get(key) !== flight) return;
    this.flights.delete(key);
    this.retry(key, 'The request failed.');
  }

  private retry(key: string, message: string, leastMs = 0): void {
    const cap = Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** this.failures);
    this.failures++;
    const delay = Math.max(cap * (0.5 + this.random() * 0.5), leastMs);
    this.failure = message;
    const now = this.clock.now();
    this.retryDue.set(key, now + delay);
    if (leastMs > 0) this.serverHolds.set(key, now + leastMs);
    else this.serverHolds.delete(key);
    if (this.paused) this.retries.set(key, () => {});
    else this.arm(key, delay);
  }

  private arm(key: string, delay: number): void {
    const cancel = this.clock.after(delay, () => {
      if (this.retries.get(key) !== cancel) return;
      this.update(() => {
        this.forgetRetry(key);
      });
    });
    this.retries.set(key, cancel);
  }

  private settle(): void {
    if (this.disposed) return;
    if (this.active) this.pump();
    const statusChanged = this.syncStatus();
    if (!this.changed && !statusChanged) return;
    this.changed = false;
    this.publish();
    for (const listener of [...this.listeners]) {
      if (this.disposed) return;
      if (this.listeners.has(listener)) listener();
    }
  }

  /** The latest end of a running `Retry-After` among the keys waiting to be retried, or null. */
  private heldUntil(): number | null {
    const now = this.clock.now();
    let heldUntil: number | null = null;
    for (const key of this.retries.keys()) {
      const until = this.serverHolds.get(key) ?? 0;
      if (until > now && (heldUntil === null || until > heldUntil)) heldUntil = until;
    }
    return heldUntil;
  }

  private syncStatus(): boolean {
    let next: EventsStatus;
    // A 401 stop comes first; a missing capability comes ahead of a 404 stop, which availability returning clears.
    if (this.stoppedFor === 'unauthenticated' || (this.stoppedFor && this.available)) {
      next = this.currentStatus.kind === 'stopped' && this.currentStatus.reason === this.stoppedFor
        ? this.currentStatus
        : { kind: 'stopped', reason: this.stoppedFor };
    } else if (!this.available) {
      next = UNAVAILABLE;
    } else if (this.retries.size > 0 && (this.flights.size === 0 || this.heldUntil() !== null)) {
      // A running hold shows its countdown even while other requests are out.
      const heldUntil = this.heldUntil();
      next = this.currentStatus.kind === 'failed' && this.currentStatus.message === this.failure && this.currentStatus.heldUntil === heldUntil
        ? this.currentStatus
        : { kind: 'failed', message: this.failure, heldUntil };
    } else if (this.flights.size > 0) {
      next = LOADING;
    } else {
      next = LOADED;
    }
    if (next === this.currentStatus) return false;
    this.currentStatus = next;
    return true;
  }
}
