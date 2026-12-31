// Send Test's run (channel-test.ts): which tests stay unresolved, and the narrow never-taken exception.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ApiError, ChannelTestResult } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { runTest } from '../src/ui/settings/channel-test';
import { Lifetime, type EngineContext } from '../src/ui/settings/engine';

const TIMEOUT_MS = 1_000;
const unavailable = (): Result<ChannelTestResult> => ({ ok: false, kind: 'api', code: 'unavailable' as never, status: 503, error: { code: 'unavailable', message: 'Notifications are off.', current_version: null, field: null } as ApiError });
const delivered = (): Result<ChannelTestResult> => ({ ok: true, value: { delivered: true, status: 200, error: null }, headers: new Headers(), status: 200 });

/** One answer per send, in order: a result, `hang` (never answers, even when aborted) or `aborted` (answers a network failure when aborted). */
type Step = Result<ChannelTestResult> | 'hang' | 'aborted';
function client(steps: Step[]) {
  const keys: string[] = [];
  return {
    keys,
    testNotificationChannel: (_id: string, key: string, signal?: AbortSignal): Promise<Result<ChannelTestResult>> => {
      keys.push(key);
      const step = steps.shift() ?? delivered();
      if (step === 'hang') return new Promise(() => {});
      if (step === 'aborted') return new Promise((done) => { signal?.addEventListener('abort', () => done({ ok: false, kind: 'network', message: 'aborted' })); });
      return Promise.resolve(step);
    },
  };
}

function engine(life = new Lifetime()): EngineContext {
  return { connected: () => true, timeoutMs: TIMEOUT_MS, lifetime: () => life };
}

afterEach(() => { vi.useRealTimers(); });

describe('Send Test', () => {
  it('lets a new test go as never taken only when every send answered 503 unavailable', async () => {
    const fake = client([unavailable(), unavailable()]);
    const run = await runTest(engine(), fake, 'c', null);
    expect(run.outcome.kind).toBe('unclear');
    expect(fake.keys).toHaveLength(2);
    expect(run.neverTaken).toBe(true);
    expect(run.unresolved).toBeNull();
  });

  it('keeps a test unresolved when a send was still waiting at the engine’s timeout, even if the next one says 503 unavailable', async () => {
    vi.useFakeTimers();
    const fake = client(['hang', unavailable()]);
    const running = runTest(engine(), fake, 'c', null, () => 5);
    await vi.advanceTimersByTimeAsync(TIMEOUT_MS);
    const run = await running;
    expect(fake.keys).toEqual([fake.keys[0], fake.keys[0]]);
    expect(run.outcome.kind).toBe('unclear');
    expect(run.neverTaken).toBe(false);
    expect(run.unresolved).toMatchObject({ startedMs: 5 });
  });

  it('keeps a test unresolved when a send timed out and was aborted, then a 503 unavailable came', async () => {
    vi.useFakeTimers();
    const fake = client(['aborted', unavailable()]);
    const running = runTest(engine(), fake, 'c', null);
    await vi.advanceTimersByTimeAsync(TIMEOUT_MS);
    const run = await running;
    expect(run.neverTaken).toBe(false);
    expect(run.unresolved).not.toBeNull();
  });

  it('asks again with the same key, and a 503 then settles nothing', async () => {
    const fake = client([{ ok: false, kind: 'network', message: 'lost' }, { ok: false, kind: 'network', message: 'lost' }, unavailable()]);
    const life = new Lifetime();
    const first = await runTest(engine(life), fake, 'c', null, () => 7);
    expect(first.unresolved).toMatchObject({ startedMs: 7 });
    const again = await runTest(engine(life), fake, 'c', first.unresolved, () => 99);
    expect(again.outcome.kind).toBe('unclear');
    expect(again.neverTaken).toBe(false);
    expect(again.unresolved).toEqual(first.unresolved);
    expect(new Set(fake.keys).size).toBe(1);
  });

  it('sends nothing for an invocation from another lifetime, and keeps what was unknown', async () => {
    const fake = client([{ ok: false, kind: 'network', message: 'lost' }, { ok: false, kind: 'network', message: 'lost' }]);
    const first = await runTest(engine(), fake, 'c', null);
    const again = await runTest(engine(new Lifetime()), fake, 'c', first.unresolved);
    expect(again.outcome.kind).toBe('stopped');
    expect(again.unresolved).toBe(first.unresolved);
    expect(fake.keys).toHaveLength(2);
  });
});
