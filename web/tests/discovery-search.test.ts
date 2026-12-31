// The search of Add Cameras: how it waits on a throttling server, with a fake clock.
import { describe, expect, it } from 'vitest';
import type { Item_for_Discovery } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { DISCOVERY_LIFETIME_MS, search } from '../src/discovery-search';

const job = (state: 'running' | 'complete'): Item_for_Discovery => ({
  id: '00000000-0000-4000-8000-000000000001', version: 1, value: { state, expires_us: 0, candidates: [] },
});
const ok = (value: Item_for_Discovery): Result<Item_for_Discovery> => ({ ok: true, value, headers: new Headers(), status: 200 });
const limited = (retryAfter?: number): Result<Item_for_Discovery> => ({
  ok: false, kind: 'api', code: 'rate_limited', status: 429, error: { code: 'rate_limited', message: 'Too many requests.' },
  ...(retryAfter === undefined ? {} : { retryAfter }),
});

/** A clock that moves only when the search sleeps, and a server whose reads answer `reads` in turn. */
function server(start: Result<Item_for_Discovery>, reads: (n: number) => Result<Item_for_Discovery>, limit = 50) {
  let now = 1_000_000;
  const at: number[] = [];
  const client = {
    discover: async () => start,
    discovery: async () => {
      at.push(now);
      // A search that never stops would read for ever: end it here, so the test fails instead.
      if (at.length > limit) throw new Error(`still reading after ${limit} reads`);
      return reads(at.length);
    },
  };
  return {
    at,
    started: now,
    options: {
      client, stopped: () => false, onjob: () => {},
      now: () => now,
      sleep: async (ms: number) => { now += ms; },
    },
  };
}

describe('discovery search', () => {
  it('a poll throttled again and again stops once the job has expired, and reads nothing after', async () => {
    const s = server(ok(job('running')), () => limited(60));
    const end = await search(s.options);
    expect(end).toEqual({ kind: 'expired' });
    // Every read was before the expiry, and one came about every Retry-After until then.
    expect(Math.max(...s.at) - s.started).toBeLessThan(DISCOVERY_LIFETIME_MS);
    expect(s.at.length).toBeGreaterThanOrEqual(4);
    expect(s.at.length).toBeLessThanOrEqual(6);
  });

  it('a throttled poll without Retry-After also stops at the expiry', async () => {
    const s = server(ok(job('running')), () => limited(), 1_000);
    expect(await search(s.options)).toEqual({ kind: 'expired' });
    expect(Math.max(...s.at) - s.started).toBeLessThan(DISCOVERY_LIFETIME_MS);
  });

  it('a throttled poll that is answered before the expiry finishes the search', async () => {
    const s = server(ok(job('running')), (n) => (n < 3 ? limited(60) : ok(job('complete'))));
    expect(await search(s.options)).toEqual({ kind: 'finished', job: job('complete') });
    expect(s.at.length).toBe(3);
  });
});

describe('a throttled start', () => {
  it('waits for Retry-After, or 10 seconds when the server gave none it can use', async () => {
    for (const [retryAfter, seconds] of [[30, 30], [undefined, 10], [0, 10]] as const) {
      const s = server(limited(retryAfter), () => ok(job('complete')));
      expect(await search(s.options), `Retry-After ${retryAfter}`).toEqual({ kind: 'held', seconds });
      expect(s.at).toEqual([]);
    }
  });
});
