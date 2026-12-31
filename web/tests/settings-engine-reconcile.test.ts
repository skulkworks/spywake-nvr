// The save engine's reconciliation reads: the GET that follows an unclear write, or a create's
// follow-up read, starts only while its lifetime lasts and the event socket is up, carries the lifetime's abort
// signal, and is never started again once the lifetime has ended.
import { describe, expect, it } from 'vitest';
import type { Result } from '../src/lib/sw/control';
import { create, ItemWriter, Lifetime, type EngineContext, type Item } from '../src/ui/settings/engine';

type Thing = { name: string };
const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });
const dropped = <T>(): Result<T> => ({ ok: false, kind: 'network', message: 'The server could not be reached.' });

/** One item whose PUT is lost, and whose GETs are recorded and can be held. */
function server() {
  const item: Item<Thing> = { version: 1, value: { name: 'a' } };
  const reads: AbortSignal[] = [];
  let hold: Promise<void> | null = null;
  return {
    reads,
    hold: (until: Promise<void> | null) => { hold = until; },
    read: async (signal?: AbortSignal): Promise<Result<Item<Thing>>> => {
      reads.push(signal ?? new AbortController().signal);
      if (hold) await hold;
      return ok(structuredClone(item));
    },
    /** A PUT whose answer is lost; `then` runs as it is lost (the socket going down at that moment). */
    write: (then?: () => void) => async (): Promise<Result<Item<Thing>>> => {
      then?.();
      return dropped();
    },
  };
}

/** A context whose socket can go down and come back, with the engine's reconnect callbacks. */
function socket(life: Lifetime) {
  let up = true;
  const back = new Set<() => void>();
  const context: EngineContext = {
    connected: () => up,
    lifetime: () => life,
    timeoutMs: 60_000,
    reconnected: (run) => { back.add(run); return () => back.delete(run); },
  };
  return {
    context,
    down: () => { up = false; },
    up: () => { up = true; for (const run of [...back]) run(); },
  };
}

const settle = () => new Promise((done) => setTimeout(done, 0));

describe('reconciliation reads', () => {
  it('starts no GET while the socket is down when an unclear write would read, and reads once it is back', async () => {
    const life = new Lifetime();
    const net = socket(life);
    const fake = server();
    const writer = new ItemWriter<Thing>({ read: fake.read, write: fake.write(net.down), fields: (value, key) => value[key as keyof Thing] }, net.context, { version: 1, value: { name: 'a' } });
    const outcome = await writer.save(writer.begin(), { fields: ['name'], apply: (value) => ({ ...value, name: 'b' }) });
    expect(outcome).toMatchObject({ kind: 'unclear', observed: null });
    expect(fake.reads).toHaveLength(0);
    expect(writer.unsettled).toBe(true);
    net.up();
    await settle();
    expect(fake.reads).toHaveLength(1);
    expect(writer.unsettled).toBe(false);
  });

  it('aborts the follow-up GET when the lifetime ends, and starts no other one after it', async () => {
    const life = new Lifetime();
    const net = socket(life);
    const fake = server();
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }));
    const writer = new ItemWriter<Thing>({ read: fake.read, write: fake.write(), fields: (value, key) => value[key as keyof Thing] }, net.context, { version: 1, value: { name: 'a' } });
    const saving = writer.save(writer.begin(), { fields: ['name'], apply: (value) => ({ ...value, name: 'b' }) });
    await settle();
    expect(fake.reads).toHaveLength(1);
    expect(fake.reads[0].aborted).toBe(false);
    // The page closes, or the sign-in ends.
    life.end();
    expect(fake.reads[0].aborted).toBe(true);
    expect(await saving).toEqual({ kind: 'stopped' });
    release();
    net.down();
    net.up();
    await writer.reconcile();
    await settle();
    expect(fake.reads).toHaveLength(1);
  });

  it('create: no follow-up GET while the socket is down, and the one that starts ends with the lifetime', async () => {
    // The socket goes down as the PUT is lost: unclear, nothing read.
    const life = new Lifetime();
    const net = socket(life);
    const fake = server();
    const offline = await create(net.context, { put: fake.write(net.down), read: fake.read });
    expect(offline).toEqual({ kind: 'unclear', observed: null });
    expect(fake.reads).toHaveLength(0);

    // The PUT is lost with the socket up: the read starts with the lifetime's signal, and the lifetime ending aborts it.
    const second = new Lifetime();
    const next = socket(second);
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }));
    const creating = create(next.context, { put: fake.write(), read: fake.read });
    await settle();
    expect(fake.reads).toHaveLength(1);
    second.end();
    expect(fake.reads[0].aborted).toBe(true);
    expect(await creating).toEqual({ kind: 'stopped' });
    release();
  });
});
