import { on } from 'svelte/events';
import { createSubscriber } from 'svelte/reactivity';

const follow = createSubscriber((changed) => on(document, 'visibilitychange', changed));

/** Whether the page is shown, not in a tab behind another: read in an effect or a `$derived`, it is followed. */
export function pageVisible(): boolean {
  follow();
  return document.visibilityState === 'visible';
}
