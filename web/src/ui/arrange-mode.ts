// Arrange in the top bar: whether the grid can be arranged now (signed in, with tiles drawn) and whether it is being
// arranged, so the top bar shows the button and presses it. The grid screen owns the mode; the button asks it to
// start, or to end keeping the changes (as Done does).
import { writable } from 'svelte/store';

export type ArrangeMode = { readonly available: boolean; readonly active: boolean };

export const arrangeMode = writable<ArrangeMode>({ available: false, active: false });

let toggle: (() => void) | null = null;

/** The grid screen takes the button's press; returns what to call when it goes. */
export function onArrangeButton(handler: () => void): () => void {
  toggle = handler;
  return () => { if (toggle === handler) toggle = null; };
}

/** The top bar's Arrange button was pressed. */
export function pressArrange(): void {
  toggle?.();
}

// A layout the browser refused to store (its storage full or blocked) is drawn from memory for the rest of the page
// load, for that installation and user, whatever reads storage again meanwhile (a session refresh, another tab).
const refused = new Map<string, string | null>();

/** Done's layout (its stored text, or null for Fit all) could not be stored under `key`. */
export function rememberRefused(key: string, text: string | null): void {
  refused.set(key, text);
}

/** A later store under `key` succeeded: storage holds the layout again. */
export function forgetRefused(key: string): void {
  refused.delete(key);
}

/** The layout kept in memory for `key` (its text, or null for Fit all), or undefined when storage holds it. */
export function refusedLayout(key: string): string | null | undefined {
  return refused.has(key) ? refused.get(key) : undefined;
}
