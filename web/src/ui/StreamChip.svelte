<script lang="ts">
  // The camera screen's stream chip (SD, HD, 4K) and its note on why the view shows that stream.
  // With no note the chip is a plain label. Stepped down to sub, the chip turns amber and opens the note: "Showing
  // the sub stream. The 4K stream fell behind…" with Try 4K again and Keep SD. With no sub stream to step down to it
  // reads "Slow". A stream this browser cannot play opens its note by itself, with Use the sub stream and Why?; the
  // note stays until it is closed or the choice made, and the amber chip opens it again. The note sits under the chip,
  // over the picture; it does not block the screen, and Esc or Close closes it.
  import { tick, untrack } from 'svelte';
  import { plainEscape } from './keys';
  import { bodyLayer, holdTab } from './modal-focus';
  import { streamLabel } from './camera-screen';
  import { tryFocus } from './timeline/popover';
  import { streamChoices, streamNoteWords, streamShown, type ChipNote, type KeptNote, type NoteAction } from './stream-note';

  let { stream, note, name, mainSize, subSize, shown, onaction, onfocusaway, trigger = 'chip', opensItself = true, canSwitchSub = false, currentProfile = null }: {
    /** The stream's label (SD, HD, 4K). */
    stream: string;
    /** Why the view shows this stream, a stream the owner kept, or null. */
    note: ChipNote | KeptNote | null;
    /** The camera's name, for the note's words. */
    name: string;
    /** Its main stream's size as health gives it, so the note names it as the picture would ("The 4K stream"). */
    mainSize?: { width?: number | null; height?: number | null };
    /** The sub stream's size, as health gives it: the button keeping it says Keep HD or Keep SD. */
    subSize?: { width?: number | null; height?: number | null };
    /** The overlay is shown: hidden, the chip leaves the Tab order. */
    shown: boolean;
    onaction: (action: NoteAction) => void;
    /**
     * Takes the focus to a stable control of the screen, when the chip with the focus is about to stop being a button
     * (its note gone: Try 4K again, or a kept stream let go).
     */
    onfocusaway?: () => void;
    /** `'chip'` draws the overlay chip; `'external'` omits it so the dock's ⋯ menu opens the note or stream choice. */
    trigger?: 'chip' | 'external';
    /** A note that has to be read opens without being asked; false where the overlay's chip does that. */
    opensItself?: boolean;
    /** True while live and the camera has a sub stream to choose from in external mode. */
    canSwitchSub?: boolean;
    /** The stream profile currently shown (`'main'` or `'sub'`). */
    currentProfile?: 'main' | 'sub' | null;
  } = $props();

  const words = $derived(note ? streamNoteWords(note, name, mainSize, subSize) : null);
  const mainLabel = $derived(mainSize?.width && mainSize?.height ? streamLabel(mainSize.width, mainSize.height) : 'Main');
  const subLabel = $derived(subSize?.width && subSize?.height ? streamLabel(subSize.width, subSize.height) : 'SD');
  const choices = $derived(streamChoices(mainLabel ?? 'Main', subLabel ?? 'SD'));
  let open = $state(false);
  let why = $state(false);
  let button = $state<HTMLButtonElement | null>(null);
  const layer = bodyLayer();
  let opener: HTMLElement | null = null;
  let card = $state<HTMLElement | null>(null);
  let whyText = $state<HTMLElement | null>(null);
  const noteId = `stream-note-${Math.random().toString(36).slice(2)}`;

  // A note that opens by itself (a stream this browser cannot play) opens once for each note; closed, it stays closed
  // until the note changes. Every note closes when it ends.
  let opened: ChipNote | KeptNote | null = null;
  $effect(() => {
    const now = note, opens = words?.open ?? false;
    untrack(() => {
      if (!now) {
        if (trigger === 'chip') open = false;
        why = false;
      } else if (opensItself && opens && opened?.kind !== now.kind) {
        open = true;
      }
      opened = now;
    });
  });
  // The note ends with the focus on the chip (it ended by itself, or after an action): the chip is about to become a
  // plain label, so the focus goes to the screen before it does, never to the page.
  $effect.pre(() => {
    if (words) return;
    untrack(() => { if (button && document.activeElement === button) onfocusaway?.(); });
  });

  // On phone portrait (trigger === 'external'), the dialog is modal with inertOutside; focus moves inside whether it
  // opened from ⋯ or automatically for an unplayable codec, so Esc and Tab always stay inside the dialog.
  $effect(() => {
    if (trigger !== 'external' || !open || !card) return;
    untrack(() => {
      if (!card?.contains(document.activeElement)) {
        (card?.querySelector<HTMLElement>('button') ?? card)?.focus({ preventScroll: true });
      }
    });
  });

  function focusExternalTarget(target: HTMLElement | null) {
    if (!tryFocus(target)) onfocusaway?.();
  }

  export function openMenu(from?: HTMLElement | null) {
    opener = from ?? button;
    open = true;
    why = false;
    if (trigger === 'chip') {
      queueMicrotask(() => card?.querySelector<HTMLElement>('button')?.focus({ preventScroll: true }));
    }
  }

  function toggle() {
    if (open) close();
    else openMenu(button);
  }
  function close(refocus = true) {
    if (!open) return;
    const inside = card?.contains(document.activeElement) ?? false;
    open = false;
    why = false;
    layer.release();
    const target = opener ?? button;
    opener = null;
    if (refocus && trigger === 'external') focusExternalTarget(target);
    else if (refocus && inside) target?.focus({ preventScroll: true });
  }
  /**
   * A note's action. The note closes; the focus goes to the chip when it stays a button (Keep SD, Use the sub stream:
   * its note becomes the stream kept), else to the screen (Try 4K again, a kept stream let go).
   */
  function act(action: NoteAction) {
    const inside = card?.contains(document.activeElement) ?? false;
    const target = opener ?? button;
    close(false);
    onaction(action);
    if (!inside && trigger === 'chip') return;
    if (trigger === 'external') {
      focusExternalTarget(target);
      return;
    }
    if (action === 'try-main' || action === 'forget') onfocusaway?.();
    else button?.focus({ preventScroll: true });
  }
  /** Why?: its words open in the note, and the focus goes to them (the Why? button is gone). */
  async function showWhy() {
    why = true;
    await tick();
    whyText?.focus({ preventScroll: true });
  }
  function onKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (plainEscape(event)) close();
      return;
    }
    if (trigger === 'external' && card && holdTab(card, event)) event.stopPropagation();
  }
  function onScrimDown(event: PointerEvent) {
    event.preventDefault();
    close();
  }
</script>

{#snippet noteCard()}
  {#if words}
    <div class="card" class:modal={trigger === 'external'} id={noteId} bind:this={card} role="dialog" aria-modal={trigger === 'external' ? 'true' : 'false'} aria-label={words.title} tabindex="-1" onkeydown={onKeydown} data-stream-note={note?.kind}>
      <p class="text" data-stream-note-text>{words.text}</p>
      {#if why && words.why}<p class="why" tabindex="-1" bind:this={whyText} data-stream-note-why>{words.why}</p>{/if}
      <div class="actions">
        {#each words.actions as item (item.action)}
          <button type="button" class="action" class:primary={item.action !== 'keep-sub'} onclick={() => act(item.action)} data-stream-note-action={item.action}>{item.label}</button>
        {/each}
        {#if words.why && !why}
          <button type="button" class="action" onclick={showWhy} data-stream-note-action="why">Why?</button>
        {/if}
        <button type="button" class="action quiet" onclick={() => close()} data-stream-note-action="close">Close</button>
      </div>
    </div>
  {:else if trigger === 'external'}
    <div class="card modal" id={noteId} bind:this={card} role="dialog" aria-modal="true" aria-label="Stream" tabindex="-1" onkeydown={onKeydown} data-stream-menu>
      <p class="text" data-stream-menu-text>
        {streamShown(currentProfile === 'sub' ? 'sub' : 'main', stream)}
      </p>
      <div class="actions">
        {#if canSwitchSub}
          <button type="button" class="action" class:primary={currentProfile !== 'sub'} aria-pressed={currentProfile !== 'sub'} onclick={() => act('try-main')} data-stream-choice="main">{choices.main}</button>
          <button type="button" class="action" class:primary={currentProfile === 'sub'} aria-pressed={currentProfile === 'sub'} onclick={() => act('keep-sub')} data-stream-choice="sub">{choices.sub}</button>
        {/if}
        <button type="button" class="action quiet" onclick={() => close()} data-stream-note-action="close">Close</button>
      </div>
    </div>
  {/if}
{/snippet}

{#if trigger === 'external'}
  {#if open}
    <div class="layer" {@attach layer.attach} data-stream-layer>
      <div class="scrim" role="presentation" onpointerdown={onScrimDown} data-stream-scrim></div>
      {@render noteCard()}
    </div>
  {/if}
{:else if words}
  <span class="anchor">
    <button
      type="button"
      class="chip stream noted"
      class:amber={words.amber}
      bind:this={button}
      aria-expanded={open}
      aria-controls={open ? noteId : undefined}
      aria-label="{words.chip ?? stream}: {words.title}"
      title={words.title}
      tabindex={shown ? undefined : -1}
      onclick={toggle}
      data-stream-chip
      data-stream-note-chip={note?.kind}
    >{words.chip ?? stream}</button>
    {#if open}
      {@render noteCard()}
    {/if}
  </span>
{:else}
  <span class="chip stream" data-stream-chip title="The stream on screen">{stream}</span>
{/if}

<style>
  .anchor {
    position: relative;
    flex: none;
    display: inline-flex;
  }

  /* As the screen's chips: 20 px, 11 px bold uppercase with 0.06 em tracking, on glass over the picture. */
  .chip {
    flex: none;
    display: inline-flex;
    align-items: center;
    height: 20px;
    padding: 0 7px;
    border: 0;
    border-radius: var(--sw-r-pill);
    font: inherit;
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    color: var(--sw-text-2);
    background: var(--sw-glass);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .chip.noted {
    cursor: pointer;
    touch-action: manipulation;
  }

  .chip.amber {
    color: var(--sw-slow);
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--sw-slow) 55%, transparent);
  }

  /* A larger target than it looks, for a finger. */
  .chip.noted::after {
    content: '';
    position: absolute;
    inset: -12px -6px;
  }

  .chip.noted:is(:hover, :focus-visible),
  .chip.noted[aria-expanded="true"] {
    background: var(--sw-control-hover);
  }

  .card {
    position: absolute;
    top: calc(100% + 10px);
    right: 0;
    z-index: 3;
    width: min(320px, calc(100vw - 2 * var(--sw-5)));
    padding: var(--sw-4) var(--sw-5);
    border-radius: var(--sw-r-panel);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    line-height: 1.45;
    text-transform: none;
    letter-spacing: normal;
    white-space: normal;
  }

  .text,
  .why {
    margin: 0 0 var(--sw-3);
  }

  .why {
    color: var(--sw-text-2);
  }

  .why:focus-visible {
    color: var(--sw-text);
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-2);
  }

  .action {
    display: inline-flex;
    align-items: center;
    height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-weight: var(--sw-weight-semibold);
    cursor: pointer;
    touch-action: manipulation;
  }

  .action.primary {
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .action.quiet {
    margin-left: auto;
    background: transparent;
    color: var(--sw-text-2);
  }

  .action.quiet:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sw-5);
  }

  .scrim {
    position: absolute;
    inset: 0;
    background: rgba(0, 0, 0, 0.35);
  }

  .card.modal {
    position: relative;
    top: auto;
    right: auto;
    z-index: 1;
  }

  @media (pointer: coarse) {
    .action {
      height: var(--sw-hit-touch);
    }
  }
</style>
