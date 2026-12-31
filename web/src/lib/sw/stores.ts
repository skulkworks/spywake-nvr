import { derived, writable } from 'svelte/store';
import { Mirror, resources } from './mirror';
import type { MirrorState } from './mirror';
import type { Control } from './control';

export function mirrorStores(client: Control, signedOut: () => void) {
  const state = writable<MirrorState>({ cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' });
  const mirror = new Mirror(client, state.set, signedOut);
  const kind = <K extends string>(name: K) => derived(state, (current) => resources(current, name));
  return {
    start: () => mirror.start(), stop: () => mirror.stop(), retryNow: () => mirror.retryNow(), state,
    catalog: kind('catalog'), health: kind('health'),
  };
}
