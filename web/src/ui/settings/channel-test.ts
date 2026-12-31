// Send Test: one invocation at a time per channel. A test whose outcome isn't known
// keeps its invocation (and so its Idempotency-Key) until its outcome is known; Check Again asks with it. Once the
// server's receipt is too old to ask about (`testKeyUsable`), the test stays unresolved: it can't be checked from
// here, and another test is a new one that needs its own confirmation.
import type { ChannelTestResult } from '../../lib/sw/api';
import type { Control } from '../../lib/sw/control';
import { action, type ActionOutcome, type EngineContext, type Invocation } from './engine';

/** A test whose outcome isn't known: its invocation, when it was first sent, and whether it can still be asked about. */
export type UnresolvedTest = { readonly invocation: Invocation; readonly startedMs: number; readonly expired?: boolean };

type TestRun = {
  readonly outcome: ActionOutcome<ChannelTestResult>;
  /** What is still unknown after this run: kept until its outcome is known, never let go by a failure to learn it. */
  readonly unresolved: UnresolvedTest | null;
  /** A new test that the server said, to every send, it isn't sending now (503 `unavailable`): never taken. */
  readonly neverTaken: boolean;
};

/**
 * Sends a new test (`first` null) or asks again about `first`, with its invocation. A new test is let go as never taken
 * only when every send of it answered 503 `unavailable`: a send that timed out, or was still waiting when the engine
 * stopped waiting, may have been taken, so the test stays unresolved.
 */
export async function runTest(engine: EngineContext, client: Pick<Control, 'testNotificationChannel'>, id: string,
  first: UnresolvedTest | null, nowMs: () => number = Date.now): Promise<TestRun> {
  const startedMs = first?.startedMs ?? nowMs();
  let sent = 0;
  let unavailable = 0;
  const outcome = await action(engine, async (key, signal) => {
    sent += 1;
    const result = await client.testNotificationChannel(id, key, signal);
    if (!result.ok && result.kind === 'api' && result.status === 503 && result.error.code === 'unavailable') unavailable += 1;
    return result;
  }, {
    resume: first?.invocation,
    stillRunning: (failure) => failure.kind === 'api' && failure.status === 409 && failure.error.code === 'conflict',
  });
  // Read once the action is over: a late answer to a send the engine gave up on changes nothing.
  const neverTaken = first === null && sent > 0 && unavailable === sent;
  const kept = (invocation: Invocation | undefined): UnresolvedTest | null =>
    invocation ? { invocation, startedMs } : null;
  let unresolved: UnresolvedTest | null;
  if (outcome.kind === 'pending') unresolved = kept(outcome.invocation);
  else if (outcome.kind === 'unclear') unresolved = neverTaken ? null : kept(outcome.invocation ?? first?.invocation);
  // Not sent (the page or sign-in went, or offline): what was unknown stays unknown.
  else if (outcome.kind === 'stopped' || outcome.kind === 'offline') unresolved = first;
  else unresolved = null;
  return { outcome, unresolved, neverTaken };
}
