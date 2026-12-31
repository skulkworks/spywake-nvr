<!--
  A small modal dialog for Settings: centred on a wide screen, a sheet from the bottom
  on a phone, with the focus rules of the camera list's sheet: everything outside it is inert while it is up, Tab stays
  inside, Esc closes it, and the focus goes back to where it was when it closes. The control marked `data-autofocus`
  takes the focus as it opens (the first control otherwise). On a phone it is a bottom sheet with a grabber, its
  buttons stacked with the main one on top. `openSheets` counts the sheets up, so a Settings
  page that goes out of reach while the server isn't answering leaves an open sheet usable (it has made the rest inert).
-->
<script lang="ts" module>
  import { writable } from 'svelte/store';

  /** How many Settings sheets are up now. */
  export const openSheets = writable(0);
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';
  import { plainEscape } from './keys';
  import { focusFirst, holdTab, inertOutside } from './modal-focus';

  let { title, onclose, children, name = 'dialog', wide = false }: {
    title: string;
    onclose: () => void;
    children: Snippet;
    /** The dialog's name for the page's tests (`data-settings-dialog`). */
    name?: string;
    /** A wider sheet on a wide screen, for a picture to draw on (the zones and masks editor). */
    wide?: boolean;
  } = $props();

  let layer: HTMLElement | undefined = $state();
  let dialog: HTMLElement | undefined = $state();
  const titleId = `settings-dialog-${Math.random().toString(36).slice(2)}`;

  $effect(() => {
    openSheets.update((n) => n + 1);
    return () => openSheets.update((n) => n - 1);
  });

  $effect(() => {
    if (!layer || !dialog) return;
    const back = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const restore = inertOutside(layer);
    const first = dialog.querySelector<HTMLElement>('[data-autofocus]');
    if (first) first.focus();
    else focusFirst(dialog);
    return () => {
      restore();
      if (back?.isConnected) back.focus({ preventScroll: true });
    };
  });

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      // A held Esc closes this sheet once, and the layer under it not at all.
      if (plainEscape(event)) onclose();
    } else if (dialog) {
      holdTab(dialog, event);
    }
  }
</script>

<div class="layer" bind:this={layer} {onkeydown} role="presentation">
  <button type="button" class="scrim" tabindex="-1" aria-label="Close" onclick={onclose}></button>
  <div class="dialog" class:wide role="dialog" aria-modal="true" aria-labelledby={titleId} data-settings-dialog={name} bind:this={dialog}>
    <h2 class="title" id={titleId}>{title}</h2>
    {@render children()}
  </div>
</div>

<style>
  .layer {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .scrim {
    position: absolute;
    inset: 0;
    border: 0;
    background: var(--sw-scrim);
  }

  .dialog {
    position: relative;
    width: min(calc(100% - 2 * var(--sw-6)), 520px);
    max-height: calc(100dvh - 2 * var(--sw-6));
    overflow-y: auto;
    padding: var(--sw-6);
    border-radius: var(--sw-r-panel);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel);
    color: var(--sw-text);
    text-align: left;
  }

  .dialog.wide {
    width: min(calc(100% - 2 * var(--sw-6)), 760px);
  }

  .title {
    margin: 0 0 var(--sw-4);
    font-size: var(--sw-size-large);
    font-weight: var(--sw-weight-semibold);
  }

  /* A phone: a sheet from the bottom edge, with a grabber; its buttons stacked, the main one on top. */
  @media (max-width: 699px) {
    .layer {
      align-items: flex-end;
    }

    .dialog,
    .dialog.wide {
      width: 100%;
      max-height: 85dvh;
      padding-top: 10px;
      padding-bottom: max(var(--sw-6), env(safe-area-inset-bottom));
      border-radius: var(--sw-r-sheet) var(--sw-r-sheet) 0 0;
    }

    .dialog::before {
      content: "";
      display: block;
      width: 36px;
      height: 5px;
      margin: 0 auto 14px;
      border-radius: 3px;
      background: var(--sw-hairline-strong);
    }

    .dialog :global([data-sheet-buttons]) {
      flex-direction: column-reverse;
      align-items: stretch;
    }

    .dialog :global([data-sheet-buttons] button) {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
