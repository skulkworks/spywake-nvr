<!--
  A pop-up menu: a button showing the current choice, and under it while open the
  choices, with separators where the list has them (the Record pop-up: the five people use, then the other four). It
  saves at once on a choice, through the row's handler. Keyboard: Enter, Space or ↓ opens it with the current choice
  focused; ↑ ↓ Home End move; Enter or Space chooses; Esc and Tab close it, the focus back on the button.
-->
<script lang="ts" module>
  export type PopUpChoice = { readonly value: string; readonly label: string; readonly note?: string; readonly disabled?: boolean } | 'separator';
</script>

<script lang="ts">
  import { tick } from 'svelte';

  let { label, value, choices, disabled = false, busy = false, onchoose, name, shown, onopen, ondismiss }: {
    /** What the button is for, for a screen reader: the row's title. */
    label: string;
    /** The current choice's value; a value not among the choices shows `shown`. */
    value: string;
    choices: readonly PopUpChoice[];
    disabled?: boolean;
    /**
     * A change is being saved: it doesn't open, as when disabled, but its button keeps the focus a choice gave it back
     * (a disabled button would drop it to the page in WebKit).
     */
    busy?: boolean;
    onchoose: (value: string) => void;
    /** For tests: `data-popup`. */
    name: string;
    /** The button's words when `value` is not among the choices. */
    shown?: string;
    /** It opened: the row's edit starts from what it shows now. */
    onopen?: () => void;
    /** It closed without a new choice (Esc, Tab, a click outside, the current choice again): the edit ends. */
    ondismiss?: () => void;
  } = $props();

  let open = $state(false);
  let button: HTMLButtonElement | undefined = $state();
  let list: HTMLElement | undefined = $state();
  const listId = `popup-${Math.random().toString(36).slice(2)}`;
  const options = $derived(choices.filter((choice): choice is Exclude<PopUpChoice, 'separator'> => choice !== 'separator'));
  const current = $derived(options.find((choice) => choice.value === value));
  const words = $derived(current?.label ?? shown ?? '');

  async function show() {
    if (disabled || busy) return;
    onopen?.();
    open = true;
    await tick();
    const items = [...(list?.querySelectorAll<HTMLElement>('[role="option"]:not([aria-disabled="true"])') ?? [])];
    (items.find((item) => item.dataset.value === value) ?? items[0])?.focus();
  }

  function close(focus = true) {
    open = false;
    if (focus) button?.focus();
  }

  /** Closed without a new choice. */
  function dismiss(focus = true) {
    if (!open) return;
    close(focus);
    ondismiss?.();
  }

  function choose(choice: Exclude<PopUpChoice, 'separator'>) {
    if (choice.disabled) return;
    if (choice.value === value) {
      dismiss();
      return;
    }
    close();
    onchoose(choice.value);
  }

  function onbuttonkey(event: KeyboardEvent) {
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      void show();
    }
  }

  function onlistkey(event: KeyboardEvent) {
    const items = [...(list?.querySelectorAll<HTMLElement>('[role="option"]:not([aria-disabled="true"])') ?? [])];
    const at = items.indexOf(document.activeElement as HTMLElement);
    const go = (index: number) => items[Math.max(0, Math.min(items.length - 1, index))]?.focus();
    if (event.key === 'ArrowDown') go(at + 1);
    else if (event.key === 'ArrowUp') go(at - 1);
    else if (event.key === 'Home') go(0);
    else if (event.key === 'End') go(items.length - 1);
    else if (event.key === 'Escape') {
      event.stopPropagation();
      dismiss();
    } else if (event.key === 'Tab') {
      dismiss(false);
      return;
    } else return;
    event.preventDefault();
  }

  // A click outside closes it.
  $effect(() => {
    if (!open) return;
    const away = (event: PointerEvent) => {
      if (!list?.contains(event.target as Node) && !button?.contains(event.target as Node)) dismiss(false);
    };
    document.addEventListener('pointerdown', away, true);
    return () => document.removeEventListener('pointerdown', away, true);
  });
</script>

<span class="popup" data-popup={name}>
  <button bind:this={button} type="button" class="button" {disabled} aria-disabled={busy && !disabled ? 'true' : undefined} aria-haspopup="listbox" aria-expanded={open} aria-controls={listId}
    aria-label={`${label}: ${words}`} onclick={() => (open ? dismiss() : void show())} onkeydown={onbuttonkey} data-popup-button>
    <span class="words">{words}</span>
    <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M6 8l4 4 4-4" /></svg>
  </button>
  {#if open}
    <!-- svelte-ignore a11y_interactive_supports_focus -->
    <div bind:this={list} class="list" id={listId} role="listbox" aria-label={label} onkeydown={onlistkey} data-popup-list>
      {#each choices as choice, index (choice === 'separator' ? `separator-${index}` : choice.value)}
        {#if choice === 'separator'}
          <div class="separator" role="separator"></div>
        {:else}
          <div class="option" role="option" tabindex="-1" aria-selected={choice.value === value} aria-disabled={choice.disabled ? 'true' : undefined}
            data-value={choice.value} onclick={() => choose(choice)}
            onkeydown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); choose(choice); } }}>
            <span class="check" aria-hidden="true">{choice.value === value ? '✓' : ''}</span>
            <span>{choice.label}{#if choice.note}{' '}<span class="note">· {choice.note}</span>{/if}</span>
          </div>
        {/if}
      {/each}
    </div>
  {/if}
</span>

<style>
  .popup {
    position: relative;
    display: inline-block;
  }

  .button {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    max-width: 280px;
    min-height: 30px;
    padding: 0 var(--sw-3) 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    cursor: pointer;
    touch-action: manipulation;
  }

  .button:disabled,
  .button[aria-disabled='true'] {
    opacity: 0.5;
    cursor: default;
  }

  .words {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  svg {
    width: 14px;
    height: 14px;
    flex: none;
    fill: none;
    stroke: var(--sw-text-2);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .list {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 20;
    min-width: 100%;
    width: max-content;
    max-width: min(320px, 90vw);
    max-height: 60vh;
    overflow-y: auto;
    padding: 5px;
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
    font-size: var(--sw-size-small);
  }

  .option {
    position: relative;
    display: flex;
    gap: var(--sw-2);
    padding: 6px 10px 6px 4px;
    border-radius: 6px;
    color: var(--sw-text);
    cursor: pointer;
  }

  .option:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .option[aria-disabled='true'] {
    color: var(--sw-text-3);
    cursor: default;
    background: none;
  }

  .check {
    width: 16px;
    flex: none;
    text-align: center;
  }

  .note {
    opacity: 0.7;
  }

  .separator {
    height: 1px;
    margin: 4px 6px;
    background: var(--sw-hairline);
  }

  @media (max-width: 699px) {
    .button {
      max-width: 100%;
    }
  }

  @media (pointer: coarse) {
    .button,
    .option {
      min-height: var(--sw-hit-touch);
    }

    .option {
      align-items: center;
    }
  }
</style>
