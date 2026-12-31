import { describe, expect, it, vi } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import { Control, type Result } from '../src/lib/sw/control';
import { EventLookup, lookupOutcome, lookupPending, type LookupState } from '../src/ui/event-lookup';
import { FakeClock, incident, nextId } from './events-fakes';

type Call = { id: string; signal: AbortSignal; answer: (result: Result<IncidentItem>) => void; fail: () => void };

function setup(accept?: (item: IncidentItem) => boolean) {
  const clock = new FakeClock();
  const calls: Call[] = [];
  const states: LookupState[] = [];
  const lookup = new EventLookup({
    fetch: (id, signal) => new Promise((resolve, reject) => {
      calls.push({ id, signal, answer: resolve, fail: () => reject(new Error('gone')) });
    }),
    clock,
    accept,
    random: () => 0,
    onChange: (state) => states.push(state),
  });
  return { clock, calls, states, lookup };
}

const ok = (item: IncidentItem): Result<IncidentItem> => ({ ok: true, value: item, headers: new Headers(), status: 200 });
const api = (status: number, retryAfter?: number): Result<IncidentItem> => ({
  ok: false, kind: 'api', code: 'unknown', error: { code: 'x', message: 'refused' }, status, retryAfter,
});
const flush = () => new Promise((done) => setTimeout(done, 0));

describe('what a reply means', () => {
  it.each([
    [ok(incident({ id: nextId() })), 'found'],
    [api(404), 'missing'],
    [api(403), 'missing'],
    [api(400), 'missing'],
    [api(401), 'signed-out'],
    [api(408), 'retry'],
    [api(429), 'retry'],
    [api(500), 'retry'],
    [api(503), 'retry'],
    [{ ok: false, kind: 'network', message: 'down' } as Result<IncidentItem>, 'retry'],
    [{ ok: false, kind: 'protocol', message: 'odd' } as Result<IncidentItem>, 'retry'],
  ] as const)('%#: %s', (result, expected) => {
    expect(lookupOutcome(result)).toBe(expected);
  });
});

describe('looking up one event', () => {
  it('finds it, and asks again for nothing while the same event is wanted', async () => {
    const s = setup();
    const item = incident({ id: nextId() });
    s.lookup.want(item.id);
    expect(s.lookup.state).toEqual({ kind: 'loading', id: item.id });
    expect(lookupPending(s.lookup.state)).toBe(true);
    s.lookup.want(item.id);
    expect(s.calls).toHaveLength(1);
    s.calls[0].answer(ok(item));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'found', id: item.id, item });
    s.lookup.want(item.id);
    expect(s.calls).toHaveLength(1);
  });

  it('a newer ask wins: the older one is aborted and its late reply is never used', async () => {
    const s = setup();
    const older = incident({ id: nextId() });
    const newer = incident({ id: nextId() });
    s.lookup.want(older.id);
    s.lookup.want(newer.id);
    expect(s.calls[0].signal.aborted).toBe(true);
    s.calls[1].answer(ok(newer));
    s.calls[0].answer(ok(older));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'found', id: newer.id, item: newer });
    expect(s.states.filter((state) => state.kind === 'found').map((state) => state.kind === 'found' && state.id)).toEqual([newer.id]);
  });

  it('wanting nothing (a pick made meanwhile) cancels the lookup and its retry', async () => {
    const s = setup();
    const item = incident({ id: nextId() });
    s.lookup.want(item.id);
    s.lookup.want(null);
    expect(s.calls[0].signal.aborted).toBe(true);
    s.calls[0].answer(ok(item));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'idle' });

    s.lookup.want(item.id);
    s.calls[1].answer(api(503));
    await flush();
    expect(s.lookup.state.kind).toBe('retrying');
    s.lookup.want(null);
    s.clock.advance(60_000);
    expect(s.calls).toHaveLength(2);
  });

  it('a failure that may pass is said as retrying and asked again with backoff, the server’s Retry-After when longer', async () => {
    const s = setup();
    const item = incident({ id: nextId() });
    s.lookup.want(item.id);
    s.calls[0].answer(api(503));
    await flush();
    expect(s.lookup.state).toMatchObject({ kind: 'retrying', id: item.id });
    expect(lookupPending(s.lookup.state)).toBe(true);
    s.clock.advance(124);
    expect(s.calls).toHaveLength(1);
    s.clock.advance(1);
    expect(s.calls).toHaveLength(2);
    // Still retrying while it asks again, not loading.
    expect(s.lookup.state.kind).toBe('retrying');
    s.calls[1].answer(api(429, 3));
    await flush();
    s.clock.advance(2_999);
    expect(s.calls).toHaveLength(2);
    s.clock.advance(1);
    expect(s.calls).toHaveLength(3);
    s.calls[2].fail();
    await flush();
    expect(s.lookup.state.kind).toBe('retrying');
    s.clock.advance(500);
    s.calls[3].answer(ok(item));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'found', id: item.id, item });
  });

  it('a refused or wrong-camera event is missing, not retried', async () => {
    const s = setup((item) => item.camera_id === 'mine');
    const elsewhere = incident({ id: nextId() });
    s.lookup.want(elsewhere.id);
    s.calls[0].answer(ok(elsewhere));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'missing', id: elsewhere.id });
    const gone = nextId();
    s.lookup.want(gone);
    s.calls[1].answer(api(404));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'missing', id: gone });
    s.clock.advance(60_000);
    expect(s.calls).toHaveLength(2);
  });

  it('a 401 leaves it idle (the session’s end is said elsewhere), and nothing is told after dispose', async () => {
    const s = setup();
    const id = nextId();
    s.lookup.want(id);
    s.calls[0].answer(api(401));
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'idle' });
    s.lookup.want(nextId());
    const told = s.states.length;
    s.lookup.dispose();
    expect(s.calls[1].signal.aborted).toBe(true);
    s.calls[1].answer(ok(incident({ id: nextId() })));
    await flush();
    expect(s.states).toHaveLength(told);
  });
});

describe('error replies that are not JSON, through the real control client', () => {
  function realSetup(reply: () => Response) {
    const clock = new FakeClock();
    const send = vi.fn<typeof fetch>().mockImplementation(async () => reply());
    const control = new Control('https://127.0.0.1', send);
    const lookup = new EventLookup({ fetch: (id, signal) => control.incident(id, signal), clock, random: () => 0, onChange: () => {} });
    return { clock, send, lookup };
  }

  it('an empty 404 is missing and not asked again', async () => {
    const s = realSetup(() => new Response(null, { status: 404 }));
    const id = nextId();
    s.lookup.want(id);
    await flush();
    expect(s.lookup.state).toEqual({ kind: 'missing', id });
    s.clock.advance(60_000);
    expect(s.send).toHaveBeenCalledTimes(1);
  });

  it('a plain-text 503 with Retry-After: 60 waits 60 s before asking again', async () => {
    const s = realSetup(() => new Response('Service Unavailable', { status: 503, headers: { 'Retry-After': '60' } }));
    s.lookup.want(nextId());
    await flush();
    expect(s.lookup.state.kind).toBe('retrying');
    s.clock.advance(59_999);
    expect(s.send).toHaveBeenCalledTimes(1);
    s.clock.advance(1);
    expect(s.send).toHaveBeenCalledTimes(2);
  });
});
