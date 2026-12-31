// Keeping keyboard focus in a sheet over a screen, as the signed-out sheet does: everything outside it is made inert
// while it is up, and Tab and Shift-Tab move through its own controls only (every Tab is handled, not only at the
// ends: Safari's default Tab skips buttons and would leave the sheet).

/** Makes every element outside `inside` inert (each sibling along its path to the body); returns the function that undoes only what it did, once. */
export function inertOutside(inside: HTMLElement): () => void {
  const made: HTMLElement[] = [];
  for (let node: HTMLElement | null = inside; node && node !== document.body; node = node.parentElement) {
    const parent: HTMLElement | null = node.parentElement;
    if (!parent) break;
    for (const sibling of Array.from(parent.children)) {
      if (sibling === node || !(sibling instanceof HTMLElement) || sibling.inert) continue;
      sibling.inert = true;
      made.push(sibling);
    }
  }
  return () => {
    for (const element of made.splice(0)) element.inert = false;
  };
}

/**
 * A layer over the whole page: `attach` puts it on the body, so nothing on its screen clips it or draws over it, with
 * everything else inert while it is there, so neither focus nor a screen reader can wander behind it. `release` ends
 * that ahead of the layer going, so the focus can go back to what opened it.
 */
export function bodyLayer() {
  let release = () => {};
  return {
    release: () => release(),
    attach(node: HTMLElement) {
      document.body.appendChild(node);
      const undo = release = inertOutside(node);
      return () => {
        undo();
        node.remove();
      };
    },
  };
}

/**
 * `items` in the order they are seen: each run of neighbours in one reversed flex container (`reversed` of their
 * shared parent) is turned round, so Tab follows the layout. A sheet's buttons stack with the main one on top on a
 * phone (`column-reverse` in `SettingsDialog`) while Cancel comes first in the markup, as it is seen on a wide screen.
 */
export function seenOrder<T>(items: readonly T[], parent: (item: T) => unknown, reversed: (parent: unknown) => boolean): T[] {
  const out: T[] = [];
  for (let i = 0; i < items.length;) {
    const shared = parent(items[i]);
    let end = i + 1;
    while (end < items.length && parent(items[end]) === shared) end++;
    const run = items.slice(i, end);
    out.push(...(shared != null && run.length > 1 && reversed(shared) ? run.reverse() : run));
    i = end;
  }
  return out;
}

/** Whether `element` lays its children out backwards: a flex container whose direction ends in `-reverse`. */
function reversedFlex(element: unknown): boolean {
  if (!(element instanceof HTMLElement)) return false;
  const style = getComputedStyle(element);
  return style.display.endsWith('flex') && style.flexDirection.endsWith('-reverse');
}

/**
 * The controls Tab reaches in `container`, in the order they are seen. A control taken out of the Tab order
 * (`tabindex="-1"`, such as a radio group's unchecked radios, which the arrow keys reach) is left out.
 */
export function tabbable(container: HTMLElement): HTMLElement[] {
  const items = [...container.querySelectorAll<HTMLElement>('input, select, textarea, button, a[href], [tabindex]')]
    .filter((item) => item.getAttribute('tabindex') !== '-1' && !item.matches(':disabled') && item.getClientRects().length > 0);
  return seenOrder(items, (item) => item.parentElement, reversedFlex);
}

/** Moves focus to the first control in `container`. */
export function focusFirst(container: HTMLElement): void {
  tabbable(container)[0]?.focus();
}

/**
 * Tab and Shift-Tab kept inside `container`, wrapping at the ends; true when the key was taken. With Option as well:
 * that is how Safari's Tab reaches buttons and links, and left to it the focus falls out onto the inert page.
 */
export function holdTab(container: HTMLElement, event: KeyboardEvent): boolean {
  if (event.key !== 'Tab' || event.ctrlKey || event.metaKey) return false;
  const items = tabbable(container);
  if (!items.length) return false;
  event.preventDefault();
  const at = items.indexOf(document.activeElement as HTMLElement);
  const step = event.shiftKey ? -1 : 1;
  const next = at === -1 ? (event.shiftKey ? items.length - 1 : 0) : (at + step + items.length) % items.length;
  items[next].focus();
  return true;
}

/**
 * Whether a modal layer (`aria-modal="true"`) that does not hold `element` is open: `element` is covered by it (the
 * cheat sheet over a dock menu or Events' Cameras menu), and a press outside `element` is the covering layer's (its
 * Close, its backdrop), never one that closes the covered layer under it.
 */
export function coveredByLayer(element: Element | null | undefined): boolean {
  if (!element) return false;
  for (const layer of document.querySelectorAll('[aria-modal="true"]')) {
    if (!layer.contains(element)) return true;
  }
  return false;
}

/**
 * Whether a menu (`role="menu"`) is open anywhere on the page: one of the camera dock's, or the Events screen's Cameras
 * filter around an embedded player. A screen's single-key shortcuts wait while one is: its keys are the menu's.
 */
export function menuOpen(root: ParentNode = document): boolean {
  return root.querySelector('[role="menu"]') !== null;
}
