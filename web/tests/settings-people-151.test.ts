// Lost-key candidates without slack before the attempt, reads bound to their confirmation, the
// receipt window, a bare 409 left unresolved, and the grant conflict preview worked out again.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PrincipalToken, User } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { keyCandidates, type KeyAttempt } from '../src/ui/settings/people';
import * as people from '../src/ui/settings/people';

const A = 'cam-a';
const grants = [{ camera_id: A, live: true, playback: false }];
const token = (name: string, created: number): PrincipalToken => ({ user_id: 'u', name, created_us: created, expires_us: null, grants });
const held = (id: string, value: PrincipalToken) => ({ id, version: 1, value });

describe('a lost key’s candidates', () => {
  it('an identical key made five seconds before the attempt, absent from the list read before it (its event held), is never a candidate', () => {
    const since = 1_800_000_000_000_000;
    const attempt: KeyAttempt = { userId: 'u', name: 'Shed hub', expiresUs: null, grants, before: new Set(), sinceUs: since, untilUs: since + 2e6 };
    const earlier = held('k0', token('Shed hub', since - 5e6));
    const made = held('k1', token('Shed hub', since + 1e6));
    expect(keyCandidates([earlier, made], attempt)).toEqual({ kind: 'one', key: made });
    // After the last answer the server's later clock is still allowed for.
    expect(keyCandidates([held('k2', token('Shed hub', since + 2e6 + 9e6))], attempt).kind).toBe('one');
  });
});

describe('a paged read belongs to its confirmation', () => {
  type Page = { items: { id: string; version: number; value: PrincipalToken }[]; next_cursor: string | null };
  const page = (ids: string[], next: string | null): Result<Page> =>
    ({ ok: true, value: { items: ids.map((id) => held(id, token('k', 1))), next_cursor: next }, headers: new Headers(), status: 200 });

  it('held at its first page, then ended: no second page is asked for, and the answer is dropped', async () => {
    const life = new AbortController();
    const asked: (string | undefined)[] = [];
    let release!: () => void;
    const gate = new Promise<void>((done) => { release = done; });
    const signals: AbortSignal[] = [];
    const list = async (query: { cursor?: string }, signal: AbortSignal) => {
      asked.push(query.cursor);
      signals.push(signal);
      if (!query.cursor) await gate;
      return page(['k1'], query.cursor ? null : 'more');
    };
    const reading = people.readTokenIds(list, 'u', { get alive() { return !life.signal.aborted; }, signal: life.signal });
    life.abort();
    release();
    expect(await reading).toBe('stopped');
    expect(asked).toEqual([undefined]);
    expect(signals[0].aborted).toBe(true);
  });

  it('while it lasts, every page is read, with the same page size', async () => {
    const queries: { limit: number; cursor?: string }[] = [];
    const list = async (query: { limit: number; cursor?: string }) => {
      queries.push(query);
      return page([query.cursor ? 'k2' : 'k1'], query.cursor ? null : 'more');
    };
    const life = { alive: true, signal: new AbortController().signal };
    expect(await people.readTokenIds(list, 'u', life)).toEqual(['k1', 'k2']);
    expect(queries).toEqual([{ limit: 200 }, { limit: 200, cursor: 'more' }]);
  });
});

describe('the receipt window', () => {
  afterEach(() => { vi.useRealTimers(); });

  it('Check Again may ask until 23 hours after the first send, by the clock then', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-16T12:00:00Z'));
    const sent = Date.now();
    expect(people.RECEIPT_CHECK_MS).toBe(23 * 3_600_000);
    vi.advanceTimersByTime(23 * 3_600_000 - 1);
    expect(people.receiptOpen(sent, Date.now())).toBe(true);
    vi.advanceTimersByTime(1);
    expect(people.receiptOpen(sent, Date.now())).toBe(false);
  });

  it('a Retry-After carried by the outcome reaches the pairing view', () => {
    const invocation = {} as never;
    expect(people.pairingView({ kind: 'unclear', observed: null, invocation, retryAfterMs: 20_000 })).toEqual({ kind: 'unresolved', invocation, retryAfterMs: 20_000 });
    expect(people.pairingView({ kind: 'unclear', observed: null, invocation })).toEqual({ kind: 'unresolved', invocation, retryAfterMs: null });
  });
});

describe('a bare 409 conflict', () => {
  it('is the only 409 left unresolved', () => {
    const fail = (code: string): Exclude<Result<unknown>, { ok: true }> => ({ ok: false, kind: 'api', code: code as never, error: { code, message: '' }, status: 409 });
    expect(people.bareConflict(fail('conflict'))).toBe(true);
    expect(people.bareConflict(fail('already_issued'))).toBe(false);
    expect(people.bareConflict(fail('idempotency_mismatch'))).toBe(false);
  });
});

describe('the grant conflict preview', () => {
  it('worked out from the person as they are now: Live restored elsewhere makes it “live only”, and a change that already holds has no button', () => {
    const box = { cameraId: A, camera: 'Camera 1', which: 'playback' as const, on: false };
    const user = (live: boolean, playback: boolean): { value: User } => ({ value: { name: 'Sam', role: 'viewer', grants: [{ camera_id: A, live, playback }] } });
    expect(people.grantLineFor(user(false, true), box).text).toContain('If you still turn off Recordings, Camera 1 will have: no access.');
    const restored = people.grantLineFor(user(true, true), box);
    expect(restored.text).toContain('If you still turn off Recordings, Camera 1 will have: live only.');
    expect(restored.action?.label).toBe('Turn off Recordings for Camera 1');
    const held = people.grantLineFor(user(true, false), box);
    expect(held.text).toBe('Changed on another device a moment ago, to live only, as you wanted.');
    expect(held.action).toBeUndefined();
  });
});
