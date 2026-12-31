// A page or sheet's lifetime inside its Settings section. Closing it stops its reads, progress and retries.
// Accepted saves and requests already sent use the sign-in lifetime from the engine context.
import { onDestroy } from 'svelte';
import { useSettings } from './context';
import { Lifetime, type EngineContext } from './engine';

export class Scope {
  readonly #life = new Lifetime();

  constructor(parent: Lifetime) {
    const off = parent.onEnd(() => this.#life.end());
    this.#life.onEnd(off);
  }

  get alive(): boolean {
    return this.#life.alive;
  }

  /** Aborted when the scope ends: for reads made outside the engine. */
  get signal(): AbortSignal {
    return this.#life.signal;
  }

  get lifetime(): Lifetime {
    return this.#life;
  }

  end(): void {
    this.#life.end();
  }

  /** Runs `run` when the scope ends (at once if it has). */
  onEnd(run: () => void): () => void {
    return this.#life.onEnd(run);
  }

  /** A scope inside this one: a sheet a page opened. */
  child(): Scope {
    return new Scope(this.#life);
  }

  /** The engine context for writers and actions that belong to this scope. */
  context(engine: EngineContext): EngineContext {
    return {
      ...engine,
      allowed: () => this.alive && engine.allowed?.() !== false,
      lifetime: () => this.#life,
      forbidden: () => {
        if (this.alive) engine.forbidden?.();
      },
    };
  }
}

/**
 * A page's scope, inside the lifetime its Settings context gives now. Made again when that lifetime has ended and a new
 * one began while the page stayed (a sign-in again behind the page); `end` ends it for good when the page goes.
 */
export type PageScope = { readonly current: () => Scope; readonly end: () => void };
export function pageScope(engine: EngineContext): PageScope {
  let parent: Lifetime | null = null;
  let scope: Scope | null = null;
  let ended = false;
  return {
    current: () => {
      const now = engine.lifetime?.() ?? null;
      if (!scope || (now !== parent && !ended)) {
        scope?.end();
        parent = now;
        scope = new Scope(now ?? new Lifetime());
        if (ended) scope.end();
      }
      return scope;
    },
    end: () => {
      ended = true;
      scope?.end();
    },
  };
}

/** The scope of the page being made, ended when it is destroyed. */
export function usePage(): PageScope {
  const page = pageScope(useSettings().engine);
  onDestroy(() => page.end());
  return page;
}
