// A control that goes away, or can't be pressed any more, while the keyboard is on it: the browser drops the focus to the
// page, where Tab starts again at the top and a list's or a sheet's own keys go unheard. `use:passFocus` on the control
// hands it on instead, to the nearest control that makes sense.
import { tick } from 'svelte';
import { tryFocus } from './timeline/popover';

/**
 * Names, as selectors, the controls that take the focus: the first one shown and enabled does, looked for in the same
 * screen once the page has settled. With none of them, the screen itself takes it, as it does when it opens. A focus put
 * there by a click is left alone: nobody is following it.
 */
export function passFocus(control: HTMLElement, to: readonly string[] = []) {
  const screen = control.closest<HTMLElement>('main[data-screen]');
  let held = false;
  const keep = (event: Event) => { held = event.type === 'keydown' || control.matches(':focus-visible'); };
  // A control being taken away may lose the focus just before it goes: what matters is whether it is gone in a moment.
  const leave = () => { queueMicrotask(() => { if (document.activeElement !== control) held = false; }); };
  const pass = () => {
    if (!held) return;
    held = false;
    void tick().then(() => {
      const now = document.activeElement;
      if (now && now !== document.body && now !== control) return;
      const around = screen?.isConnected ? screen : document;
      if (to.some((selector) => [...around.querySelectorAll<HTMLElement>(selector)].some(tryFocus))) return;
      const main = screen?.isConnected ? screen : document.querySelector<HTMLElement>('main[data-screen]');
      if (!main) return;
      main.tabIndex = -1;
      main.focus({ preventScroll: true });
    });
  };
  const disabled = new MutationObserver(() => { if (control.matches(':disabled')) pass(); });
  disabled.observe(control, { attributes: true, attributeFilter: ['disabled'] });
  control.addEventListener('focus', keep);
  control.addEventListener('keydown', keep);
  control.addEventListener('blur', leave);
  return {
    destroy() {
      disabled.disconnect();
      control.removeEventListener('focus', keep);
      control.removeEventListener('keydown', keep);
      control.removeEventListener('blur', leave);
      pass();
    },
  };
}
