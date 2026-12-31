// Keeps the reader's place across a camera step in Settings: computes a clamped scroll position that
// keeps the anchor group visible, and watches the new page briefly for late layout changes (such as a delayed picture
// loading above the anchor or the anchor group appearing late) without overriding a scroll from the person.

type ScrollAnchor = {
  readonly name: string;
  /** Distance from the scroll container's top edge to the anchor group's top edge (negative when scrolled into the group). */
  readonly offset: number;
};

type ScrollTarget = {
  /** Destination group's top position in scroll coordinates (`scrollTop + rect.top - origin`). */
  readonly targetTop: number;
  readonly targetHeight: number;
  readonly anchorOffset: number;
  readonly viewportHeight: number;
  readonly scrollHeight: number;
};

/**
 * Scroll position that keeps a stepped camera's anchor group visible:
 * - normally restores `targetTop` to `anchorOffset` below the container's top edge,
 * - when the reader was deeper into the source group than the destination group is tall (so the group would end at or
 *   above the viewport top), places the destination group so its bottom is in view instead (showing its top when the
 *   whole group fits in the viewport),
 * - clamps to `[0, maxScroll]` on shorter or taller pages.
 */
export function restoredScrollTop({ targetTop, targetHeight, anchorOffset, viewportHeight, scrollHeight }: ScrollTarget): number {
  const maxScroll = Math.max(0, scrollHeight - viewportHeight);
  let desired = targetTop - anchorOffset;
  if (anchorOffset + targetHeight <= 0) {
    desired = targetTop + targetHeight - Math.min(targetHeight, viewportHeight);
  }
  return Math.max(0, Math.min(maxScroll, desired));
}

const SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' ']);
const RESTORE_WINDOW_MS = 1_000;
const activeRestores = new WeakMap<Element, () => void>();

/**
 * Finds the vertical scroll container enclosing `from` (falling back to the document scroller), records the first
 * visible `[data-settings-group]`, and returns a function to run right after `replace(...)` and `await tick()`.
 */
export function captureCameraScroll(from: HTMLElement): () => void {
  let scrollEl: Element | null = null;
  for (let element = from.parentElement; element; element = element.parentElement) {
    if (/(auto|scroll)/.test(getComputedStyle(element).overflowY)) {
      scrollEl = element;
      break;
    }
  }
  const scroller = scrollEl ?? document.scrollingElement ?? document.documentElement;
  const fallbackTop = scroller.scrollTop;
  activeRestores.get(scroller)?.();
  if (fallbackTop <= 0) return () => {};

  const scrollerTopOf = (element: Element) => (element === document.scrollingElement ? 0 : element.getBoundingClientRect().top);
  const origin = scrollerTopOf(scroller);
  let anchor: ScrollAnchor | null = null;
  for (const group of scroller.querySelectorAll<HTMLElement>('[data-settings-group]')) {
    const rect = group.getBoundingClientRect();
    const name = group.dataset.settingsGroup;
    if (name && rect.bottom > origin) {
      anchor = { name, offset: rect.top - origin };
      break;
    }
  }

  let cancelled = false;
  const cancelPending = () => {
    cancelled = true;
    if (activeRestores.get(scroller) === cancelPending) activeRestores.delete(scroller);
  };
  activeRestores.set(scroller, cancelPending);

  return () => {
    if (cancelled || !scroller.isConnected) return;
    if (activeRestores.get(scroller) === cancelPending) activeRestores.delete(scroller);

    const page = scroller.querySelector('[data-settings-page]');
    const isDocument = scroller === document.scrollingElement || scroller === document.documentElement;
    const inputTarget: EventTarget = isDocument ? window : scroller;
    const selector = anchor ? `[data-settings-group="${CSS.escape(anchor.name)}"]` : null;

    const apply = () => {
      if (!scroller.isConnected) return false;
      if (page && scroller.querySelector('[data-settings-page]') !== page) return false;
      const viewportHeight = isDocument ? window.innerHeight : scroller.clientHeight;
      const scrollHeight = scroller.scrollHeight;
      const target = selector ? scroller.querySelector<HTMLElement>(selector) : null;
      if (target && anchor) {
        const rect = target.getBoundingClientRect();
        const originNow = scrollerTopOf(scroller);
        const next = restoredScrollTop({
          targetTop: scroller.scrollTop + (rect.top - originNow),
          targetHeight: rect.height,
          anchorOffset: anchor.offset,
          viewportHeight,
          scrollHeight,
        });
        if (Math.abs(scroller.scrollTop - next) > 0.5) scroller.scrollTop = next;
      } else {
        const next = Math.max(0, Math.min(Math.max(0, scrollHeight - viewportHeight), fallbackTop));
        if (Math.abs(scroller.scrollTop - next) > 0.5) scroller.scrollTop = next;
      }
      return true;
    };

    if (!apply()) return;
    if (!page || typeof ResizeObserver === 'undefined') return;

    let stopped = false;
    let observer: ResizeObserver | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const stop = () => {
      if (stopped) return;
      stopped = true;
      if (activeRestores.get(scroller) === stop) activeRestores.delete(scroller);
      observer?.disconnect();
      if (timer !== null) clearTimeout(timer);
      inputTarget.removeEventListener('wheel', stop, true);
      inputTarget.removeEventListener('touchstart', stop, true);
      inputTarget.removeEventListener('touchmove', stop, true);
      inputTarget.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
    };
    const onPointerDown = (event: Event) => {
      if (event.target === scroller) stop();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (SCROLL_KEYS.has(event.key)) stop();
    };

    activeRestores.set(scroller, stop);
    inputTarget.addEventListener('wheel', stop, { passive: true, capture: true });
    inputTarget.addEventListener('touchstart', stop, { passive: true, capture: true });
    inputTarget.addEventListener('touchmove', stop, { passive: true, capture: true });
    inputTarget.addEventListener('pointerdown', onPointerDown, { passive: true, capture: true });
    window.addEventListener('keydown', onKeyDown, { passive: true, capture: true });
    observer = new ResizeObserver(() => {
      if (stopped) return;
      if (!apply()) stop();
    });
    observer.observe(page);
    timer = setTimeout(stop, RESTORE_WINDOW_MS);
  };
}
