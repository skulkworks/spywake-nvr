// Work that belongs to one page or sheet as well as to the sign-in. The Settings screen's lifetime
// ends with the sign-in, access or the screen; an owner's ends sooner, when its page or sheet goes (navigating away,
// closing the sheet). Then queued work is dropped, an unanswered POST isn't sent again, and a late answer is ignored
// for display; a write that already reached the server stays as the server has it.
import { onDestroy } from 'svelte';
import { useSettings } from './context';
import type { EngineContext, Lifetime } from './engine';
import { pageScope, Scope } from './scope';

export class Owner {
  #closed = false;
  readonly #page;
  /** The engine context for this owner's writers and actions: the screen's, with this owner's lifetime. */
  readonly engine: EngineContext;

  constructor(screen: EngineContext, private readonly screenWritable: () => boolean = () => true) {
    this.#page = pageScope(screen);
    this.engine = { ...screen, lifetime: () => this.lifetime() };
  }

  /** The lifetime work made now belongs to: it ends when the screen's lifetime ends or this owner does. */
  lifetime(): Lifetime {
    return this.#page.current().lifetime;
  }

  /** Whether this owner may write now: the screen allows it and the owner is still open. */
  canWrite(): boolean {
    return !this.#closed && this.screenWritable() && this.lifetime().alive;
  }

  get closed(): boolean {
    return this.#closed;
  }

  /** The page or sheet went: its work stops. */
  end(): void {
    this.#closed = true;
    this.#page.end();
  }

  /** A new confirmation's work, inside this owner. */
  confirmation(): Confirmation {
    return new Confirmation(this);
  }
}

/**
 * One confirmation's work: Remove Person, Sign Out or Revoke. Its scope ends when the
 * confirmation is cancelled or closed, or with its owner (the page or sheet, and so the sign-in and access). Nothing
 * is sent once it has ended, each page of a read included, and an answer arriving after it acts on nothing in it. A
 * write already sent keeps going on the owner's lifetime, so its outcome still reaches the row it came from; its
 * automatic repeat would be a new request, and that isn't sent.
 */
export class Confirmation extends Scope {
  /** For an action: the owner's lifetime, allowed to send only while this confirmation lasts. */
  readonly engine: EngineContext;

  constructor(owner: Owner) {
    super(owner.lifetime());
    this.engine = { ...owner.engine, allowed: () => this.alive && owner.engine.allowed?.() !== false };
  }
}

/** An owner for the component being made, ended when it is destroyed. */
export function useOwner(): Owner {
  const settings = useSettings();
  const owner = new Owner(settings.engine, settings.canWrite);
  onDestroy(() => owner.end());
  return owner;
}
