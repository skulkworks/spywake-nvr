// The search of Add Cameras: start a discovery job and read it until it ends, apart from the sheet that shows it,
// so its timing can be tested with a fake clock.
import type { Item_for_Discovery } from './lib/sw/api';
import { describe } from './lib/sw/control';
import type { Control, Result } from './lib/sw/control';

/**
 * When the job may be read (Settings: the connection is up and access isn't being checked). Given, the poll waits for
 * `ready` before each read. A read answered across an outage (`outages` moved, or not `eligible`
 * now) is no answer, whatever it says: the job is kept, and once the connection is back it is read once at once, then
 * as before; a read the network lost is tried again the same way.
 */
export type Gate = { readonly ready: () => Promise<void>; readonly eligible: () => boolean; readonly outages: () => number };

/**
 * How long the server keeps a job: it expires five minutes after it starts (docs/api.md). The search counts that on this
 * device's clock from just before its start request, which is never later than the server's expiry; the job's
 * `expires_us` is on the server's clock, and a server whose clock differs from this one's would end every search at once
 * or never.
 */
export const DISCOVERY_LIFETIME_MS = 5 * 60_000;

/** How long a throttled start waits when its 429 gave no usable Retry-After. */
export const START_WAIT_FALLBACK_S = 10;

let heldUntil = 0;

/**
 * Until when (device clock, milliseconds) the server asked a start to wait. Kept here, outside the sheet, so closing
 * Add Cameras and opening it again shows the same countdown instead of offering Find at once.
 */
export const startHold = {
  until: () => heldUntil,
  hold: (until: number) => { heldUntil = until; },
};

/** What the sheet says when the job expired before it could be read to its end. */
export const EXPIRED_MESSAGE = 'The search ran out of time. Try again.';

/**
 * How a search ended: the job finished (complete or failed), the start was throttled, the job expired while the server
 * kept asking to wait, an error, or the sheet went.
 */
export type SearchEnd =
  | { readonly kind: 'finished'; readonly job: Item_for_Discovery }
  | { readonly kind: 'expired' }
  | { readonly kind: 'held'; readonly seconds: number }
  | { readonly kind: 'error'; readonly message: string }
  | { readonly kind: 'stopped' };

export type SearchOptions = {
  readonly client: Pick<Control, 'discover' | 'discovery'>;
  readonly gate?: Gate;
  /** True once the sheet is gone: nothing more is read. */
  readonly stopped: () => boolean;
  /** Each answer of the job, as it is read. */
  readonly onjob: (job: Item_for_Discovery) => void;
  /** The device clock, in milliseconds, and a wait on it: both replaced by a fake clock in tests. */
  readonly now?: () => number;
  readonly sleep?: (ms: number) => Promise<void>;
};

const wait = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));

/** A 429 answer: the server asked to wait, for Retry-After seconds when it said. */
export function throttled(result: Exclude<Result<unknown>, { ok: true }>): result is Exclude<Result<unknown>, { ok: true } | { kind: 'network' }> {
  return result.kind !== 'network' && result.status === 429;
}

/** Start a scan and read its job until it ends. */
export async function search({ client, gate, stopped, onjob, now = Date.now, sleep = wait }: SearchOptions): Promise<SearchEnd> {
  const deadline = now() + DISCOVERY_LIFETIME_MS;
  const started = await client.discover({ methods: ['onvif'] });
  if (stopped()) return { kind: 'stopped' };
  if (!started.ok && throttled(started)) {
    // A missing, unreadable or zero Retry-After still waits, for START_WAIT_FALLBACK_S.
    const seconds = started.retryAfter !== undefined && started.retryAfter > 0 ? started.retryAfter : START_WAIT_FALLBACK_S;
    return { kind: 'held', seconds };
  }
  if (!started.ok) return { kind: 'error', message: describe(started) };
  let current = started.value;
  onjob(current);
  let pause = true;
  while (current.value.state !== 'complete' && current.value.state !== 'failed') {
    if (pause) await sleep(250);
    if (stopped()) return { kind: 'stopped' };
    await gate?.ready();
    if (stopped()) return { kind: 'stopped' };
    // A job past its expiry is gone: however often the server asked to wait, reading it again finds nothing.
    if (now() >= deadline) return { kind: 'expired' };
    const before = gate?.outages() ?? 0;
    const result = await client.discovery(current.id);
    if (stopped()) return { kind: 'stopped' };
    pause = true;
    if (gate && (gate.outages() !== before || !gate.eligible() || (!result.ok && result.kind === 'network'))) {
      // Across an outage, or lost: not the job's result. It is read again once the connection is back.
      pause = !(gate.outages() !== before || !gate.eligible());
      continue;
    }
    // Gone already: the server let the job expire.
    if (!result.ok && result.kind === 'api' && result.status === 410) return { kind: 'expired' };
    if (!result.ok && throttled(result)) {
      // Throttled: the same job is read again once the server's wait is over, and the search goes on, up to the
      // job's expiry.
      await sleep(Math.min((result.retryAfter ?? 1) * 1000, Math.max(0, deadline - now())));
      pause = false;
      continue;
    }
    if (!result.ok) return { kind: 'error', message: describe(result) };
    current = result.value;
    onjob(current);
  }
  return { kind: 'finished', job: current };
}
