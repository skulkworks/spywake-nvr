// One event looked up by its ID for a screen asked to open it: the camera screen's `ev` (a phone row in the events
// browser, a reload, a shared link, history), and the events browser's player for an event not in its list. The
// newest ask wins: asking for another event, or for none (the person picked something meanwhile), cancels the one
// under way, and its reply is never used. A failure that may pass (no answer, 408, 429, 5xx, a 2xx reply this client
// cannot read) is asked again with backoff, and said as such; an error reply is judged by its status and Retry-After
// even when its body is not JSON. An event that is gone, not this person's to play, or on another camera is missing.
// A 401 ends the session elsewhere, so it leaves the lookup idle. One lookup belongs to one sign-in: the screen makes
// a new one for the next. Plain TypeScript; the clock is passed in.
import type { IncidentItem } from '../lib/sw/api';
import { describe, type Result } from '../lib/sw/control';
import type { Clock } from './events/loader';

export type LookupState =
  | { readonly kind: 'idle' }
  | { readonly kind: 'loading'; readonly id: string }
  | { readonly kind: 'found'; readonly id: string; readonly item: IncidentItem }
  | { readonly kind: 'missing'; readonly id: string }
  | { readonly kind: 'retrying'; readonly id: string; readonly message: string };

export const LOOKUP_IDLE: LookupState = { kind: 'idle' };

type IncidentLookupFetch = (id: string, signal: AbortSignal) => Promise<Result<IncidentItem>>;

/** Retry delays double from 250 ms to a cap of 10 s with half of each as jitter (as the events loaders), or the server's Retry-After when longer. */
const BACKOFF_BASE_MS = 250;
const BACKOFF_CAP_MS = 10_000;

/** What a reply means for the lookup. */
export function lookupOutcome(result: Result<IncidentItem>): 'found' | 'missing' | 'retry' | 'signed-out' {
  if (result.ok) return 'found';
  // No answer, or a reply that cannot be read and has no error status (a 2xx this client cannot read): ask again.
  const status = result.kind === 'network' ? undefined : result.status;
  if (status === undefined) return 'retry';
  if (status === 401) return 'signed-out';
  if (status === 408 || status === 429 || status >= 500) return 'retry';
  return 'missing';
}

/** Whether a lookup is still on its way to an answer (asked, or waiting to ask again). */
export const lookupPending = (state: LookupState): boolean => state.kind === 'loading' || state.kind === 'retrying';

export class EventLookup {
  private readonly fetchIncident: IncidentLookupFetch;
  private readonly clock: Clock;
  private readonly accept: (item: IncidentItem) => boolean;
  private readonly random: () => number;
  private readonly onChange: (state: LookupState) => void;
  private current: LookupState = LOOKUP_IDLE;
  private controller: AbortController | null = null;
  private cancelRetry: (() => void) | null = null;
  private failures = 0;
  private disposed = false;

  constructor(options: {
    readonly fetch: IncidentLookupFetch;
    readonly clock: Clock;
    /** An item that is not acceptable (another camera's) is missing. */
    readonly accept?: (item: IncidentItem) => boolean;
    readonly random?: () => number;
    readonly onChange: (state: LookupState) => void;
  }) {
    this.fetchIncident = options.fetch;
    this.clock = options.clock;
    this.accept = options.accept ?? (() => true);
    this.random = options.random ?? Math.random;
    this.onChange = options.onChange;
  }

  get state(): LookupState {
    return this.current;
  }

  /** The event wanted now, or none. The same event again changes nothing; any other cancels what is under way. */
  want(id: string | null): void {
    if (this.disposed) return;
    if (id !== null && this.current.kind !== 'idle' && this.current.id === id) return;
    this.stop();
    this.failures = 0;
    if (id === null) {
      this.set(LOOKUP_IDLE);
      return;
    }
    this.ask(id);
  }

  /** Cancels what is under way; nothing is told after this. */
  dispose(): void {
    if (this.disposed) return;
    this.stop();
    this.disposed = true;
  }

  private ask(id: string): void {
    const controller = new AbortController();
    this.controller = controller;
    if (this.current.kind !== 'retrying' || this.current.id !== id) this.set({ kind: 'loading', id });
    const landed = (result: Result<IncidentItem>) => {
      if (this.disposed || this.controller !== controller) return;
      this.controller = null;
      const outcome = lookupOutcome(result);
      if (outcome === 'found' && result.ok) {
        this.set(this.accept(result.value) ? { kind: 'found', id, item: result.value } : { kind: 'missing', id });
      } else if (outcome === 'missing') {
        this.set({ kind: 'missing', id });
      } else if (outcome === 'signed-out') {
        this.set(LOOKUP_IDLE);
      } else if (!result.ok) {
        const least = result.kind !== 'network' && result.retryAfter ? result.retryAfter * 1_000 : 0;
        this.retry(id, describe(result), least);
      }
    };
    this.fetchIncident(id, controller.signal).then(landed, () => landed({ ok: false, kind: 'network', message: 'The request failed.' }));
  }

  private retry(id: string, message: string, leastMs: number): void {
    const cap = Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** this.failures);
    this.failures++;
    const delay = Math.max(cap * (0.5 + this.random() * 0.5), leastMs);
    this.set({ kind: 'retrying', id, message });
    const cancel = this.clock.after(delay, () => {
      if (this.cancelRetry !== cancel) return;
      this.cancelRetry = null;
      this.ask(id);
    });
    this.cancelRetry = cancel;
  }

  private stop(): void {
    this.controller?.abort();
    this.controller = null;
    this.cancelRetry?.();
    this.cancelRetry = null;
  }

  private set(state: LookupState): void {
    this.current = state;
    if (!this.disposed) this.onChange(state);
  }
}
