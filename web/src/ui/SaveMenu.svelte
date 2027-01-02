<!--
  Save's menu and the button it hangs from, in the timeline's row (CameraDock) and in the play bar (PlayBar): the
  snapshots, Save event, the clip lengths, With sound and Send a link…. What it offers and what each does is the
  screen's (`SaveOffer`). The button is drawn by what it stands in, with the attributes it is given. The menu behaves as
  every panel over the timelines does (timeline/popover.ts).
-->
<script lang="ts">
  import { tick, type Snippet } from 'svelte';
  import type { HTMLButtonAttributes } from 'svelte/elements';
  import { saveHeading, type SaveOffer } from './camera-save';
  import { SEND_A_LINK } from './clip-links';
  import { ICONS } from './grid-icons';
  import { WITH_SOUND } from './recorded-sound';
  import { fitPanel, focusPanel, focusShown, panelKey, tryFocus, watchPanel } from './timeline/popover';

  interface Props {
    saving: SaveOffer;
    /** There is nothing recorded to save here. */
    off: boolean;
    open?: boolean;
    /** What the button stands in: a control of it takes the focus when the button can't. */
    within: HTMLElement | undefined;
    /** Esc asks the screen first: true when it used the key, and the menu then stays open. */
    onescape: () => boolean;
    button: Snippet<[HTMLButtonAttributes]>;
  }
  let { saving, off, open = $bindable(false), within, onescape, button }: Props = $props();

  let anchor: HTMLElement | undefined = $state();
  let menu: HTMLElement | undefined = $state();
  let opener: HTMLElement | null = null;

  async function show(from: HTMLElement) {
    saving.onopen();
    open = true;
    opener = from;
    await tick();
    if (!menu) return;
    fitPanel(menu);
    // Save's own entries come before the snapshots over them: E and Return save the event, as before.
    if (!tryFocus(menu.querySelector<HTMLElement>('[data-save-event]:not(:disabled), [data-save-length]:not(:disabled)'))) focusPanel(menu);
  }

  /** Closes it where it is open, and leaves the focus alone. */
  export function cancel(): void {
    open = false;
    opener = null;
  }
  /** Closes it where it is open, with the focus back on its button. */
  export function close(): void {
    if (!open) return;
    const target = opener;
    cancel();
    if (!tryFocus(target)) focusShown(within, menu);
  }
  function onKey(event: KeyboardEvent) {
    if (menu) panelKey(event, menu, () => { if (!onescape()) close(); });
  }
  /** A key pressed with the focus outside the open menu, which takes it. False when it isn't open. */
  export function menuKey(event: KeyboardEvent): boolean {
    if (!open) return false;
    onKey(event);
    return true;
  }

  /** E: opens it, on Save event or else the first length. Asked for while the button is off, it opens as soon as that is on. */
  let wanted = $state(false);
  export function openSave(): void {
    wanted = true;
  }
  $effect(() => {
    const from = anchor?.querySelector<HTMLElement>('[data-save]');
    if (!wanted || off || saving.busy || !from) return;
    wanted = false;
    void show(from);
  });
  $effect(() => {
    if (open) return watchPanel(() => (open ? menu : undefined), () => opener, cancel, close);
  });

  const attributes = $derived<HTMLButtonAttributes>({
    'data-save': '', 'aria-label': 'Save', title: 'Save a clip or the event (E)', 'aria-haspopup': 'menu', 'aria-expanded': open,
    disabled: off || saving.busy, 'aria-busy': saving.busy,
    onclick: (event) => { if (open) close(); else void show(event.currentTarget); },
  });
</script>

<span class="anchor" bind:this={anchor}>
  {@render button(attributes)}
  {#if open}
    <div class="popover" role="menu" aria-label={saving.overStill ? 'Save the recorded video around this time' : `Save a clip around ${saving.time}`}
      tabindex="-1" bind:this={menu} onkeydown={onKey} data-dock-menu="save">
      {#each saving.snapshots as item (item.label)}
        <button type="button" class="btn" role="menuitem" data-save-snapshot={item.whole ? 'whole' : item.enhanced ? 'enhanced' : item.boxes === null ? 'own' : 'other'} disabled={!saving.canSnapshot}
          onclick={() => { const from = opener; close(); saving.onsnapshot(from ?? undefined, item.boxes ?? undefined, item.whole); }}>{item.label}</button>
      {/each}
      {#if saving.snapshots.length}<hr class="menu-line" />{/if}
      {#if saving.eventLabel !== null}
        <button type="button" class="btn" role="menuitem" data-save-event disabled={saving.eventOff !== null}
          title={saving.eventOff ?? saving.eventHint ?? 'The event with 3 seconds either side'}
          onclick={() => { close(); saving.onevent(); }}>{saving.eventLabel}</button>
      {/if}
      <span class="menu-head" data-save-head>{saving.overStill ? 'Save the recorded video around this time' : saveHeading(saving.time)}</span>
      {#each saving.lengths as length (length.us)}
        <button type="button" class="btn" role="menuitem" data-save-length={length.us} disabled={length.off !== null}
          title={length.off ?? undefined}
          onclick={() => { close(); saving.onlength(length.us); }}>{length.label}</button>
      {/each}
      {#if saving.sound !== null}
        <button type="button" class="btn with-sound" role="menuitemcheckbox" aria-checked={saving.sound} data-save-sound onclick={() => saving.onsound(!saving.sound)}>
          <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.tick} /></svg>{WITH_SOUND}
        </button>
      {:else if saving.soundNote}
        <span class="menu-head" data-save-no-sound>{saving.soundNote}</span>
      {/if}
      {#if saving.onsendlink}
        {@const send = saving.onsendlink}
        <hr class="menu-line" />
        <button type="button" class="btn" role="menuitem" data-send-link onclick={() => { close(); send(); }}>{SEND_A_LINK}</button>
      {/if}
    </div>
  {/if}
</span>

<style>
  .anchor {
    position: relative;
    display: inline-flex;
  }

  /* Above the button; solid, since it lies over the track's marks or the picture. As wide as its words, not as the button. */
  .popover {
    position: absolute;
    right: 0;
    bottom: calc(100% + 8px);
    z-index: 30;
    display: flex;
    flex-wrap: wrap;
    width: max-content;
    max-width: min(340px, calc(100vw - 16px));
    overflow-y: auto;
    gap: 4px;
    padding: 5px;
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    border: 1px solid var(--sw-hairline-strong);
    box-shadow: var(--sw-shadow-panel);
    animation: rise var(--sw-t-reveal) var(--sw-ease-out);
  }

  @keyframes rise {
    from { opacity: 0; translate: 0 4px; }
  }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .btn:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .btn:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  .btn[aria-checked="true"] {
    background: var(--sw-accent-tint);
    color: var(--sw-accent-text);
  }

  .btn[aria-checked="true"]:is(:hover, :focus-visible) {
    background: var(--sw-accent-tint-hover);
  }

  /* Its tick keeps its place, so that nothing moves as it comes and goes. */
  .with-sound {
    gap: var(--sw-2);
  }

  .with-sound[aria-checked="false"] .ic {
    visibility: hidden;
  }

  .ic {
    width: 20px;
    height: 20px;
    flex: none;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Between two kinds of entries: it takes a line of its own. */
  .menu-line {
    flex: 0 0 100%;
    height: 1px;
    margin: 0;
    border: 0;
    background: var(--sw-hairline);
  }

  .menu-head {
    align-self: center;
    padding: 0 6px;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .popover {
      animation: none;
    }
  }
</style>
