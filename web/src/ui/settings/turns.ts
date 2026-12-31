// One confirmation on screen at a time. A sheet that opens by itself, after an answer came (a
// retention estimate's confirmation), or that a row asks for, first waits its turn: until no Settings sheet is up
// (`openSheets`, which counts every SettingsDialog, Copy's and Use Defaults' included) and no other turn is held. Two
// sheets are never up together, so neither makes the other inert. The turn is held until the sheet closes; turns go in
// the order they were asked for, and one whose scope ends while waiting is given up.
import { get } from 'svelte/store';
import { openSheets } from '../SettingsDialog.svelte';

type Waiter = { readonly grant: (release: (() => void) | null) => void };

const waiting: Waiter[] = [];
let held = false;
let listening: (() => void) | null = null;
let looking: ReturnType<typeof setTimeout> | null = null;

/**
 * Waits for the turn to show a sheet: resolves with the function that gives it back (call it when the sheet closes),
 * or null when `signal` aborted first.
 */
export function turn(signal: AbortSignal): Promise<(() => void) | null> {
  if (signal.aborted) return Promise.resolve(null);
  return new Promise((grant) => {
    const waiter: Waiter = { grant };
    waiting.push(waiter);
    signal.addEventListener('abort', () => {
      const index = waiting.indexOf(waiter);
      if (index < 0) return;
      waiting.splice(index, 1);
      grant(null);
    }, { once: true });
    next();
  });
}

/** Gives the turn to the first waiting, once no sheet is up. */
function next() {
  if (held || !waiting.length) {
    listening?.();
    listening = null;
    return;
  }
  // A sheet closing as another opens in the same update (Copy turning into its confirmation) counts 1, 0, 1: the count
  // is looked at again once the update has settled.
  listening ??= openSheets.subscribe(() => { if (listening) next(); });
  if (get(openSheets) > 0 || looking) return;
  looking = setTimeout(() => {
    looking = null;
    if (held || get(openSheets) > 0) return;
    const first = waiting.shift();
    if (!first) return next();
    held = true;
    let given = false;
    first.grant(() => {
      if (given) return;
      given = true;
      held = false;
      next();
    });
  }, 0);
}
