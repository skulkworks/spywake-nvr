// What a Settings page reaches through `useSettings()`: the engine context its writers need (whether the server
// answers, and what a 403 does), the event socket's state for the banner, Retry Now, and whether this is a phone. The
// Settings screen provides it; pages make their `ItemWriter`s and call the adapters of `engine.ts` with it.
import { getContext, setContext } from 'svelte';
import type { Readable } from 'svelte/store';
import type { Connection } from '../session';
import type { EngineContext } from './engine';

type SettingsContext = {
  /** For `ItemWriter` and the adapters of `engine.ts`: nothing is sent while the server isn't answering, and a 403 checks access. */
  readonly engine: EngineContext;
  /**
   * Whether a write may go out now: the socket is up, this person is an admin with access current, and the page is
   * open. A section's write handlers check it as well as disabling their buttons.
   */
  readonly canWrite: () => boolean;
  /** Whether the event socket is down, and when it tries again: server pages show the banner from it. */
  readonly connection: Readable<Connection>;
  /** Retry Now. */
  readonly retry: () => void;
  /** Below 700 px: a section is its own page, with "‹ Settings" back to the list. */
  readonly phone: Readable<boolean>;
};

const KEY = Symbol('sw-settings');

export function provideSettings(context: SettingsContext): SettingsContext {
  return setContext(KEY, context);
}

export function useSettings(): SettingsContext {
  const context = getContext<SettingsContext | undefined>(KEY);
  if (!context) throw new Error('useSettings() needs the Settings screen above it.');
  return context;
}
