// How a screen reaches the session: `useSession()` during component setup gives the one SessionStore, its control
// client (`session.client`) and its state (`$session`, with `info` and `session` while signed in).
import { getContext, setContext } from 'svelte';
import type { SessionStore } from './session';

const KEY = Symbol('sw-session');

export function provideSession(store: SessionStore): SessionStore {
  return setContext(KEY, store);
}

export function useSession(): SessionStore {
  const store = getContext<SessionStore | undefined>(KEY);
  if (!store) throw new Error('useSession() needs a SessionRoot above it.');
  return store;
}
