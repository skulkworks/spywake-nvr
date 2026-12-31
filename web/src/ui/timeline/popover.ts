// How a menu, a calendar or any other small panel over the timelines behaves, for the camera dock's and the all-cameras
// header's alike: kept inside the window, the focus kept in it and always in sight, every key its own while it is open,
// closed by Esc and a press outside, and closed too when the button it hangs from is no longer shown.
import { coveredByLayer } from '../modal-focus';

const CONTROLS = 'button:not(:disabled), a[href]';
/** Clear of the window's edges. */
const MARGIN_PX = 8;
/** A panel is never shorter than this, whatever the room above its button: it scrolls. */
const MIN_HEIGHT_PX = 120;

const controls = (panel: HTMLElement) => [...panel.querySelectorAll<HTMLElement>(CONTROLS)];

/** Whether an element can be seen, or null and so on: false. */
function shown(el: HTMLElement | null | undefined): el is HTMLElement {
  if (!el?.isConnected) return false;
  const rect = el.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden';
}

/** Gives the focus to a control that is shown and enabled; true when it went there. */
export function tryFocus(el: HTMLElement | null | undefined): boolean {
  if (!shown(el) || el.hasAttribute('disabled') || el.closest('[inert]')) return false;
  el.focus({ preventScroll: true });
  return document.activeElement === el;
}

/** Gives the focus to the first control in sight inside `root`, but for a panel's that is closing; true when it went to one. */
export function focusShown(root: ParentNode | null | undefined, closing?: HTMLElement): boolean {
  const all = root?.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), [tabindex="0"]') ?? [];
  return [...all].some((each) => !closing?.contains(each) && tryFocus(each));
}

/**
 * Focuses a control of the panel and scrolls the panel, and only the panel (never the page or what is around it), so
 * the control is wholly in sight: a panel capped to the room above its button hides some of its controls.
 */
function focusItem(panel: HTMLElement, item: HTMLElement) {
  item.focus({ preventScroll: true });
  const box = panel.getBoundingClientRect();
  const r = item.getBoundingClientRect();
  const top = box.top + panel.clientTop;
  const bottom = top + panel.clientHeight;
  if (r.top < top) panel.scrollTop -= top - r.top;
  else if (r.bottom > bottom) panel.scrollTop += Math.min(r.bottom - bottom, r.top - top);
}

/** The focus into the panel: its current choice (of several, not a switch that is on), else its first control, else itself. */
export function focusPanel(panel: HTMLElement) {
  const item = panel.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"], [aria-current="date"]:not(:disabled)') ?? controls(panel)[0];
  if (item) focusItem(panel, item);
  else panel.focus({ preventScroll: true });
}

/**
 * Keeps the panel inside the window: moved sideways from where it would be, and no taller than the room above. One
 * that is cut short ends halfway down a control, so it can be seen that there is more below.
 */
export function fitPanel(panel: HTMLElement) {
  for (const each of ['margin-left', 'margin-right', 'max-height']) panel.style.removeProperty(each);
  const r = panel.getBoundingClientRect();
  const dx = Math.max(MARGIN_PX - r.left, Math.min(0, window.innerWidth - MARGIN_PX - r.right));
  // Its left margin moves a panel hung from its left edge; its right margin one hung from its right.
  if (dx) {
    panel.style.setProperty('margin-left', `${dx}px`);
    panel.style.setProperty('margin-right', `${-dx}px`);
  }
  const room = r.bottom - MARGIN_PX;
  if (r.height <= room) return;
  const most = Math.max(room, MIN_HEIGHT_PX);
  const halves = controls(panel).map((control) => control.getBoundingClientRect()).map((c) => c.top + c.height / 2 - r.top);
  panel.style.setProperty('max-height', `${halves.findLast((half) => half <= most) ?? most}px`);
}

/**
 * A key while the panel is open: all of them are the panel's, so none goes on to the screen's shortcuts. With ⌘, Ctrl
 * or Alt, or while composing, the panel does nothing with it. Tab and Shift+Tab go round its controls (with Option
 * too, which is how Safari’s Tab reaches a button), and in a
 * menu the arrows too, only unmodified (held, they repeat, as in any list); Esc calls `escape` once, a held Esc's
 * repeats nothing more. With the focus outside it (the page itself has it, as after the focused control went away),
 * those keys bring it back in.
 */
export function panelKey(event: KeyboardEvent, panel: HTMLElement, escape: () => void) {
  event.stopPropagation();
  if (event.metaKey || event.ctrlKey || (event.altKey && event.key !== 'Tab') || event.isComposing) return;
  const inside = event.target instanceof Node && panel.contains(event.target);
  if (!inside) event.preventDefault();
  if (event.key === 'Escape') {
    event.preventDefault();
    if (!event.repeat && !event.shiftKey) escape();
    return;
  }
  const arrow = !event.shiftKey && /^Arrow/.test(event.key);
  if (!inside) {
    if (event.key === 'Tab' || arrow || (!event.shiftKey && (event.key === 'Home' || event.key === 'End'))) focusPanel(panel);
    return;
  }
  if (event.key !== 'Tab' && !(arrow && panel.getAttribute('role') === 'menu')) return;
  event.preventDefault();
  const items = controls(panel);
  if (!items.length) return;
  const at = items.indexOf(document.activeElement as HTMLElement);
  const step = (event.key === 'Tab' ? event.shiftKey : event.key === 'ArrowUp' || event.key === 'ArrowLeft') ? -1 : 1;
  focusItem(panel, items[at < 0 ? 0 : (at + step + items.length) % items.length]);
}

/** Closes the panel open now, before another opens: none is told by a press, as with a screen reader's or a script's click. */
let closeOpen: (() => void) | null = null;

/**
 * Watches an open panel until the returned function is called; `panel` gives none once it is closing. `dismiss` on a
 * press anywhere outside it and its button, except while a layer covers them (the cheat sheet), whose press it is, and
 * when another panel opens: one is open at a time, wherever it was opened from. `orphaned` once its button is no longer
 * shown. A focus moved outside (by the page or a script; a press outside closes it first) is brought back in, but not
 * from its own button while that is pressed: the press closes the panel. A change of the window's size fits it again.
 */
export function watchPanel(panel: () => HTMLElement | undefined, opener: () => HTMLElement | null, dismiss: () => void, orphaned: () => void): () => void {
  let onButton = false;
  const outside = (event: PointerEvent) => {
    const target = event.target instanceof Node ? event.target : null;
    onButton = !!target && !!opener()?.contains(target);
    if (onButton || (target && panel()?.contains(target))) return;
    if (!coveredByLayer(panel() ?? opener())) dismiss();
  };
  const keepIn = (event: FocusEvent) => {
    const element = panel();
    const target = event.target instanceof Node ? event.target : null;
    if (!element || (target && (element.contains(target) || (onButton && opener()?.contains(target)))) || coveredByLayer(element)) return;
    focusPanel(element);
  };
  const refit = () => {
    const element = panel();
    if (element) fitPanel(element);
  };
  const sizes = new ResizeObserver(() => { if (!shown(opener())) orphaned(); });
  const stop = () => {
    if (closeOpen === close) closeOpen = null;
    sizes.disconnect();
    document.removeEventListener('pointerdown', outside, true);
    document.removeEventListener('focusin', keepIn);
    window.removeEventListener('resize', refit);
  };
  const close = () => {
    stop();
    dismiss();
  };
  closeOpen?.();
  closeOpen = close;
  const button = opener();
  if (button) sizes.observe(button);
  document.addEventListener('pointerdown', outside, true);
  document.addEventListener('focusin', keepIn);
  window.addEventListener('resize', refit);
  return stop;
}
