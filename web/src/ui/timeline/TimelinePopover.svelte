<!--
  A button of the all-cameras timeline's header that opens a small panel above itself: the calendar, the span label's
  menu or the legend. It behaves as every panel over the timelines does (popover.ts): one is open at a time. The button is the parent's `trigger`, given whether the panel is open and what a
  click does. Should the button itself go (the header narrows, or changes with what is shown), the panel goes with it
  and the focus moves to the header's first button.
-->
<script lang="ts">
  import { tick, type Snippet } from 'svelte';
  import { coveredByLayer } from '../modal-focus';
  import { fitPanel, focusShown, focusPanel, panelKey, tryFocus, watchPanel } from './popover';

  let { role, label, trigger, panel }: {
    role: 'menu' | 'dialog';
    /** The panel's name. */
    label: string;
    trigger: Snippet<[{ readonly open: boolean; readonly toggle: () => void }]>;
    /** The panel's controls, given what closes it once one is picked. */
    panel: Snippet<[() => void]>;
  } = $props();

  let open = $state(false);
  let anchor: HTMLElement;
  let element = $state<HTMLElement>();

  const button = () => anchor.querySelector<HTMLElement>('button');

  /** The first control in sight, looked for in what is around the button, then around that: what is next to it may be gone too. */
  function focusNear() {
    for (let around = anchor.parentElement; around && !focusShown(around, element);) around = around.parentElement;
  }

  function close() {
    open = false;
    if (!tryFocus(button())) focusNear();
  }

  function toggle() {
    if (open) {
      close();
      return;
    }
    open = true;
    void tick().then(() => {
      if (!element) return;
      fitPanel(element);
      focusPanel(element);
    });
  }

  $effect(() => {
    if (!open) return;
    // On the window and first, so the keys are the panel's wherever the focus is.
    const onkeydown = (event: KeyboardEvent) => {
      if (open && element && !coveredByLayer(element)) panelKey(event, element, close);
    };
    window.addEventListener('keydown', onkeydown, true);
    const unwatch = watchPanel(() => (open ? element : undefined), button, () => { open = false; }, close);
    return () => {
      window.removeEventListener('keydown', onkeydown, true);
      unwatch();
    };
  });

  // A day picked can take its own button away (a phone at a past time has no room for it), and the focus with it.
  $effect(() => {
    const own = button();
    if (!own) return;
    let had = false;
    const into = (event: FocusEvent) => { had = event.target === own; };
    const sizes = new ResizeObserver(() => {
      if (had && own.getClientRects().length === 0 && (document.activeElement === own || document.activeElement === document.body)) focusNear();
    });
    sizes.observe(own);
    document.addEventListener('focusin', into);
    return () => {
      sizes.disconnect();
      document.removeEventListener('focusin', into);
    };
  });
</script>

<span class="anchor" bind:this={anchor}>
  {@render trigger({ open, toggle })}
  {#if open}
    <div class="panel" {role} aria-label={label} tabindex="-1" data-layer bind:this={element}>{@render panel(close)}</div>
  {/if}
</span>

<style>
  .anchor {
    position: relative;
    display: inline-flex;
  }

  .panel {
    position: absolute;
    left: 0;
    bottom: calc(100% + 8px);
    z-index: 30;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    width: max-content;
    max-width: calc(100vw - 16px);
    padding: 5px;
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel);
    animation: rise var(--sw-t-reveal) var(--sw-ease-out);
  }

  @keyframes rise {
    from { opacity: 0; translate: 0 4px; }
  }

  @media (prefers-reduced-motion: reduce) {
    .panel {
      animation: none;
    }
  }
</style>
