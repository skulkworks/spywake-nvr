<script lang="ts">
  // The panel a button of the bars opens (Boxes, and a camera's sound): under the button, placed on the page's body over
  // everything on the screen. Esc or a press outside closes it (the press goes no further) and focus goes back to the
  // button. Any other attribute goes on the panel.
  import { untrack, type Snippet } from 'svelte';
  import type { HTMLAttributes } from 'svelte/elements';
  import { plainEscape } from './keys';
  import { bodyLayer, holdTab } from './modal-focus';

  let { label, trigger = 'under', first = 'input', onopenchange, children, ...rest }: HTMLAttributes<HTMLElement> & {
    /** What it is, for a screen reader. */
    label: string;
    /** Where it opens: under the control given to `openMenu`, or in the middle for a phone's ⋯. */
    trigger?: 'external' | 'under';
    /** What the focus goes to as it opens. */
    first?: string;
    onopenchange?: (open: boolean) => void;
    children: Snippet;
  } = $props();

  const layer = bodyLayer();
  let opener: HTMLElement | null = null;
  let panel = $state<HTMLElement | null>(null);
  let open = $state(false);
  /** From the window's top, or from its bottom for one that stands over its button. */
  let placed = $state<{ top?: number; bottom?: number; right: number; width: number; maxHeight: number }>({ top: 0, right: 0, width: 300, maxHeight: 0 });

  $effect(() => { onopenchange?.(open); });
  // Taken away while open, it says so too.
  $effect(() => () => onopenchange?.(false));

  export function openMenu(from?: HTMLElement | null) {
    if (open) return;
    opener = from ?? null;
    measure();
    open = true;
  }
  export const isOpen = () => open;
  /** Moves the open menu under its button again, wherever that is now; closes it when the button is no longer shown. */
  export function place() {
    if (!open) return;
    if (opener && opener.getClientRects().length === 0) close(false);
    else measure();
  }
  export function close(refocus = true) {
    if (!open) return;
    open = false;
    layer.release();
    if (refocus && opener?.isConnected) opener.focus({ preventScroll: true });
    opener = null;
  }
  /** The space the menu keeps from the window's edges. */
  const MARGIN = 12;
  /**
   * Under the button, its right edge at the button's, as tall as the window leaves; moved left or right as far as it
   * takes to keep both edges inside the window by the margin (a phone 320 px wide). Opened from ⋯ on a phone, placed
   * cleanly inside the viewport from the top so every setting stays reachable and scrollable.
   */
  function measure() {
    const viewport = document.documentElement.clientWidth || window.innerWidth;
    const width = Math.min(300, viewport - 2 * MARGIN);
    if (trigger === 'external' || !opener) {
      const right = Math.max(MARGIN, Math.round((viewport - width) / 2));
      const top = MARGIN;
      placed = { top, right, width, maxHeight: Math.max(160, window.innerHeight - 2 * MARGIN) };
      return;
    }
    const box = opener.getBoundingClientRect();
    const top = box.bottom + 6;
    const right = Math.min(Math.max(MARGIN, viewport - box.right), viewport - MARGIN - width);
    const under = window.innerHeight - top - MARGIN, over = box.top - 6 - MARGIN;
    // Opened from a timeline's ⋯, at the window's foot, it stands over the button.
    placed = under < 200 && over > under ? { bottom: window.innerHeight - box.top + 6, right, width, maxHeight: over } : { top, right, width, maxHeight: Math.max(160, under) };
  }
  $effect(() => {
    if (!open) return;
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  });
  // Focus goes into the menu as it opens.
  $effect(() => {
    if (!open || !panel) return;
    untrack(() => {
      if (!panel?.contains(document.activeElement)) (panel?.querySelector<HTMLElement>(first) ?? panel)?.focus({ preventScroll: true });
    });
  });

  function onKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      // A held Esc closes this layer once, and the layer under it not at all.
      if (plainEscape(event)) close();
      return;
    }
    if (panel && holdTab(panel, event)) event.stopPropagation();
  }
  // A press outside the menu closes it, and goes no further (it would otherwise tap the picture); a tap too gives focus
  // back to the button, as Esc and a click do.
  function onScrimDown(event: PointerEvent) {
    event.preventDefault();
    close();
  }
</script>

{#if open}
  <div class="layer" {@attach layer.attach} data-panel-layer>
    <div class="scrim" role="presentation" onpointerdown={onScrimDown} data-panel-scrim></div>
    <div
      {...rest}
      class="panel"
      class:external={trigger === 'external'}
      class:under={trigger === 'under'}
      bind:this={panel}
      role="dialog"
      aria-modal="true"
      aria-label={label}
      tabindex="-1"
      onkeydown={onKeydown}
      style:top={trigger === 'external' || placed.top === undefined ? undefined : `${placed.top}px`}
      style:bottom={trigger === 'external' || placed.bottom === undefined ? undefined : `${placed.bottom}px`}
      style:right={trigger === 'external' ? undefined : `${placed.right}px`}
      style:width={trigger === 'external' ? undefined : `${placed.width}px`}
      style:max-height={trigger === 'external' ? undefined : `${placed.maxHeight}px`}
    >
      {@render children()}
    </div>
  </div>
{/if}

<style>
  /* The layer over the whole window: a clear scrim that takes a press outside the menu, and the menu. */
  .layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    color: var(--sw-text);
    font-size: var(--sw-size-small);
  }

  .scrim {
    position: absolute;
    inset: 0;
  }

  .panel {
    position: absolute;
    overflow-y: auto;
    padding: var(--sw-3) 0 var(--sw-4);
    border-radius: var(--sw-r-panel);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
  }

  /* Over the grid's tiles, or a phone's timeline and list: solid, so their words don't show through its own. */
  .panel.under,
  .panel.external {
    background: var(--sw-chrome);
  }

  /* Opened from ⋯ on a phone: clear the standalone status bar, home indicator and side safe areas. */
  .panel.external {
    top: calc(12px + env(safe-area-inset-top));
    left: 50%;
    transform: translateX(-50%);
    width: min(300px, calc(100vw - 24px - env(safe-area-inset-left) - env(safe-area-inset-right)));
    max-height: max(160px, calc(100dvh - 24px - env(safe-area-inset-top) - env(safe-area-inset-bottom)));
  }
</style>
