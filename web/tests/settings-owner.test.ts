// Work ends with its owner: a page's or sheet's writers and actions stop when it goes, as well as
// when the sign-in's lifetime ends. One case: a held grant PUT, a second checkbox queued, the page left, the
// first released, and the second never sent.
import { describe, expect, it } from 'vitest';
import userItem from '../../crates/sw-api/fixtures/user.json';
import type { Invitation, User } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { issue, ItemWriter, Lifetime, revoke, type EngineContext, type Item } from '../src/ui/settings/engine';
import { Owner } from '../src/ui/settings/owner';
import { rightChange, userFields } from '../src/ui/settings/people';

const A = '00000000-0000-4000-8000-000000000002';
const B = '00000000-0000-4000-8000-000000000003';
const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });

function held<T>() {
  let release!: (value: T) => void;
  const promise = new Promise<T>((done) => { release = done; });
  return { promise, release };
}

describe('work ends with its owner', () => {
  it('a held grant PUT, a second queued, the page left: the first’s answer is ignored and the second is never sent', async () => {
    let item: Item<User> = { version: 1, value: structuredClone(userItem.value) as User };
    const sent: number[] = [];
    const first = held<Result<Item<User>>>();
    const screen = new Lifetime();
    const owner = new Owner({ connected: () => true, lifetime: () => screen });
    const writer = new ItemWriter<User>({
      read: async () => ok(item),
      write: (value, version) => {
        sent.push(version);
        if (sent.length === 1) return first.promise;
        item = { version: version + 1, value };
        return Promise.resolve(ok(item));
      },
      fields: userFields,
    }, owner.engine, item);
    const one = writer.save(writer.begin(), rightChange(A, 'live', false));
    const two = writer.save(writer.begin(), rightChange(B, 'live', true));
    await new Promise((done) => setTimeout(done, 0));
    expect(sent).toEqual([1]);
    owner.end();
    // The server made the first change; its late answer changes nothing here.
    item = { version: 2, value: item.value };
    first.release(ok(item));
    expect((await one).kind).toBe('stopped');
    expect((await two).kind).toBe('stopped');
    expect(sent).toEqual([1]);
    expect(screen.alive).toBe(true);
    expect(owner.canWrite()).toBe(false);
  });

  it('a pairing whose sheet closed while its answer was out is never asked again', async () => {
    const owner = new Owner({ connected: () => true });
    const keys: string[] = [];
    const out = held<Result<Invitation>>();
    const pending = issue(owner.engine, (key) => {
      keys.push(key);
      return out.promise;
    });
    owner.end();
    out.release({ ok: false, kind: 'network', message: 'Dropped.' });
    expect((await pending).kind).toBe('stopped');
    expect(keys).toHaveLength(1);
  });

  it('ends with the sign-in’s lifetime too, and a new sign-in gives the owner a new one', () => {
    let screen = new Lifetime();
    const owner = new Owner({ connected: () => true, lifetime: () => screen });
    const first = owner.lifetime();
    expect(first.alive).toBe(true);
    screen.end();
    expect(first.alive).toBe(false);
    expect(owner.lifetime().alive).toBe(false);
    screen = new Lifetime();
    expect(owner.lifetime().alive).toBe(true);
    owner.end();
    expect(owner.lifetime().alive).toBe(false);
  });
});

describe('a confirmation’s work', () => {
  it('a revoke whose answer is lost after Cancel isn’t sent again, keeps its outcome, and a later confirmation is untouched', async () => {
    const screen = new Lifetime();
    const owner = new Owner({ connected: () => true, lifetime: () => screen });
    const first = owner.confirmation();
    const answer = held<Result<unknown>>();
    let sends = 0;
    const revoking = revoke(first.engine, () => { sends++; return answer.promise; });
    first.end();
    const second = owner.confirmation();
    answer.release({ ok: false, kind: 'network', message: 'Lost.' });
    // Sent already: its outcome is unclear (not stopped), and its automatic repeat isn't sent.
    expect(await revoking).toEqual({ kind: 'unclear', observed: null });
    expect(sends).toBe(1);
    expect(second.alive).toBe(true);
    // Nothing is sent for an ended confirmation.
    expect(await revoke(first.engine, async () => { sends++; return ok(null); })).toEqual({ kind: 'stopped' });
    expect(sends).toBe(1);
  });

  it('ends with its owner and with the sign-in, aborting its reads', () => {
    const screen = new Lifetime();
    const owner = new Owner({ connected: () => true, lifetime: () => screen });
    const confirmation = owner.confirmation();
    const signal = confirmation.signal;
    owner.end();
    expect(confirmation.alive).toBe(false);
    expect(signal.aborted).toBe(true);
    const again = new Owner({ connected: () => true, lifetime: () => screen }).confirmation();
    screen.end();
    expect(again.alive).toBe(false);
  });
});
