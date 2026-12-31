// Settings writes and their notices follow the authorized sign-in across Settings visits.
import { get, writable } from 'svelte/store';
import type { SessionStore } from '../session';
import { ItemQueue, Lifetime, type WriteNotice, type WriteTarget } from './engine';

type MirrorVersions = {
  caughtUp(key: string, version: number | 'deleted'): boolean;
  subscribe(check: () => void): () => void;
};

/** The authorized sign-in's item queues and notices about writes whose pages closed. */
export class WriteSession {
  readonly life = new Lifetime();
  readonly #items = new Map<string, { queue: ItemQueue; paths: Set<string> }>();

  constructor(readonly unsaved: (notice: WriteNotice) => void, readonly allowed = () => true,
    private readonly mirror?: MirrorVersions) {
    this.life.onEnd(() => this.#items.clear());
  }

  queue(target: WriteTarget): ItemQueue {
    let item = this.#items.get(target.key);
    if (!item) {
      item = { queue: new ItemQueue(), paths: new Set() };
      if (this.life.alive) this.#items.set(target.key, item);
    }
    for (const path of target.pages ?? [target.href]) item.paths.add(path);
    return item.queue;
  }

  /** Give the queue and mirror up to five seconds before opening a page that uses the item. */
  pendingAt(path: string, keys: readonly string[] = []): Promise<void> | null {
    const items = [...this.#items].filter(([key, { paths }]) => paths.has(path) || keys.includes(key));
    const waiting = () => items.some(([key, { queue }]) => {
      if (queue.pending) return true;
      if (queue.settled !== undefined && this.mirror?.caughtUp(key, queue.settled) === false) return true;
      queue.settled = undefined;
      return false;
    });
    if (!waiting()) return null;
    let done!: () => void;
    const result = new Promise<void>((resolve) => { done = resolve; });
    const watched = new Set<Promise<unknown>>();
    let active = true;
    const check = () => {
      if (!active) return;
      if (!waiting()) return done();
      for (const [, { queue }] of items) {
        const pending = queue.pending;
        if (pending && !watched.has(pending)) {
          watched.add(pending);
          void pending.then(check);
        }
      }
    };
    const timer = setTimeout(() => {
      for (const [, { queue }] of items) {
        if (!queue.pending) queue.settled = undefined;
      }
      done();
    }, 5_000);
    const end = this.life.onEnd(done);
    const off = this.mirror?.subscribe(check);
    check();
    return result.finally(() => {
      active = false;
      clearTimeout(timer);
      end();
      off?.();
    });
  }
}

function followSession(session: SessionStore) {
  const empty: readonly WriteNotice[] = [];
  const notices = writable(empty);
  let generation: number | null = null;
  const allowed = () => session.signInGeneration() === generation && generation !== null &&
    get(session.access) === 'current' && get(session.recorder)?.session.role === 'admin';
  const start = () => new WriteSession((notice) => notices.update((items) => [...items, { ...notice }]), allowed, {
    caughtUp(key, version) {
      const mirror = get(session.entries);
      if (!mirror?.cursor) return false;
      const [kind, id] = key.split('/');
      const items = mirror.kinds.get(kind.replaceAll('-', '_'));
      const entry = id ? items?.get(id) : items?.values().next().value;
      if (version === 'deleted') return !entry;
      if (!entry) return false;
      return kind === 'camera-order' ? entry.version === version : entry.version >= version;
    },
    subscribe: (check) => session.entries.subscribe(check),
  });
  let writes = start();

  function current(): WriteSession {
    const now = session.signInGeneration();
    const access = get(session.access);
    const role = get(session.recorder)?.session.role;
    const changed = now !== generation;
    generation = now;
    if (changed) {
      writes.life.end();
      writes = start();
      notices.set(empty);
    }
    if (now === null || access === 'check-failed' || (access === 'current' && role !== 'admin')) {
      writes.life.end();
      notices.set(empty);
    } else if (access === 'current' && !writes.life.alive) {
      writes = start();
    }
    return writes;
  }

  session.onSignedOut(() => {
    writes.life.end();
    notices.set(empty);
  });
  session.subscribe(current);
  session.recorder.subscribe(current);
  session.access.subscribe(current);
  return {
    current,
    notices: { subscribe: notices.subscribe },
    dismiss: (seen: readonly WriteNotice[]) => notices.update((items) => items.filter((item) => !seen.includes(item))),
  };
}

const sessions = new WeakMap<SessionStore, ReturnType<typeof followSession>>();

export function settingsWrites(session: SessionStore): ReturnType<typeof followSession> {
  let state = sessions.get(session);
  if (!state) {
    state = followSession(session);
    sessions.set(session, state);
  }
  return state;
}
