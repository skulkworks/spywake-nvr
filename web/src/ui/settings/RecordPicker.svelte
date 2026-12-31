<!--
  The Starts a recording row's control: a button with what starts a recording in words
  ("People and vehicles", "Only cats"), and under it while open the class chips the zones editor uses, with Anything
  recognised first, each class's kinds under it, and Plain motion (which writes `motion_records`) last. Each chip saves
  at once, computed from what the picker shows (`RecordEdit`: the values from when it opened, moved by its own presses),
  one press out at a time, each from the edit begun before it, so a change made elsewhere meanwhile is the row's
  conflict. Esc, a click outside or leaving it closes it, the focus back on the button. The panel
  is placed over the page (the settings card would clip it), under the button or above it, whichever has more room,
  8 px inside the window on both sides, narrower when it must be, and follows it as the page scrolls.
-->
<script lang="ts">
  import { tick } from 'svelte';
  import { useSession } from '../session-context';
  import ClassChips from './ClassChips.svelte';
  import { BUILTIN_CLASSES, RecordEdit, recordChips, recordWords, type RecordValues } from './detection';

  let { record, motion, onpress, onopen, onclose }: {
    /** `record_classes`: null for anything recognised. */
    record: readonly number[] | null | undefined;
    /** `motion_records`. */
    motion: boolean;
    /** A chip pressed: what it writes (`record_classes` or `motion_records`), saved from the row's edit; settles with the save. */
    onpress: (patch: Record<string, unknown>) => unknown;
    /** The row's edit begins: as it opens, and again as each press settles (its baseline is what the row shows then). */
    onopen?: () => void;
    /** It closed: the row's edit ends. */
    onclose?: () => void;
  } = $props();

  const { recorder } = useSession();
  const classes = $derived($recorder?.info.classes?.length ? $recorder.info.classes : BUILTIN_CLASSES);
  const words = $derived(recordWords(record, motion, classes));
  /** The edit while it is open, and what the person sees in it: held, moved by their presses. */
  let edit: RecordEdit | null = null;
  let held = $state.raw<RecordValues | null>(null);
  /** The last press wasn't saved, so the ones after it weren't made: the row's line says why. */
  let stopped = $state(false);
  const chips = $derived(held ? recordChips(held.record, held.motion, classes) : recordChips(record, motion, classes));

  let open = $state(false);
  let picker: HTMLElement | undefined = $state();
  /** A pointer is pressed down (while it is open). */
  let pointerHeld = false;
  let button: HTMLButtonElement | undefined = $state();
  let panel: HTMLElement | undefined = $state();
  const panelId = `record-${Math.random().toString(36).slice(2)}`;
  /**
   * Where the panel goes: its right edge at the button's, moved left or right as far as it takes to keep the whole panel
   * 8 px inside the window (its width is at most the window's less 16 px), under the button (`top`) or above it
   * (`bottom`).
   */
  let place = $state<{ left: number; top?: number; bottom?: number; maxHeight: number }>({ left: 8, top: 0, maxHeight: 0 });

  function measure() {
    if (!button) return;
    const box = button.getBoundingClientRect();
    const width = Math.min(panel?.offsetWidth ?? 0, window.innerWidth - 16);
    const left = Math.max(8, Math.min(box.right - width, window.innerWidth - 8 - width));
    const below = window.innerHeight - box.bottom - 16;
    const above = box.top - 16;
    place = below >= 320 || below >= above
      ? { left, top: box.bottom + 4, maxHeight: Math.max(160, below) }
      : { left, bottom: window.innerHeight - box.top + 4, maxHeight: Math.max(160, above) };
  }

  async function show() {
    const made: RecordEdit = new RecordEdit({
      save: (patch) => onpress(patch),
      begin: () => onopen?.(),
      shown: () => ({ record: record ?? null, motion }),
      classes: () => classes,
      changed: () => { if (edit === made) { held = made.held; stopped = made.stopped; } },
    });
    edit = made;
    held = made.held;
    stopped = false;
    onopen?.();
    measure();
    open = true;
    await tick();
    // Placed again now that the panel is there to measure.
    measure();
    panel?.querySelector<HTMLElement>('button')?.focus();
  }

  function close(focus = true) {
    if (!open) return;
    open = false;
    edit?.close();
    edit = null;
    held = null;
    stopped = false;
    if (focus) button?.focus();
    onclose?.();
  }

  function press(key: string) {
    edit?.press(key);
  }

  /**
   * The focus leaving the button and the panel as a group, for elsewhere on the page, closes it: from a chip, and from
   * the button too, as Shift+Tab off it does. Focus that goes nowhere (a chip blurred) closes it
   * too, but only while the page still has the focus: another window taking it blurs the chip the same way, and the
   * picker is still open on return.
   */
  function onleave(event: FocusEvent) {
    const to = event.relatedTarget as Node | null;
    if (!open || (to && picker?.contains(to))) return;
    if (to) {
      close(false);
      return;
    }
    // A press under way (WebKit doesn't focus a button it clicks, so the chip before it blurs to nowhere): the press
    // decides, inside or outside (`away`).
    if (pointerHeld) return;
    setTimeout(() => {
      const now = document.activeElement;
      if (open && document.hasFocus() && !(now && picker?.contains(now))) close(false);
    });
  }

  // A click outside closes it, and so does Escape wherever the focus is (WebKit doesn't focus a button it clicks).
  $effect(() => {
    if (!open) return;
    const away = (event: PointerEvent) => {
      pointerHeld = true;
      if (!panel?.contains(event.target as Node) && !button?.contains(event.target as Node)) close(false);
    };
    const lifted = () => { pointerHeld = false; };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.stopPropagation();
      event.preventDefault();
      close();
    };
    document.addEventListener('pointerdown', away, true);
    document.addEventListener('pointerup', lifted, true);
    document.addEventListener('pointercancel', lifted, true);
    document.addEventListener('keydown', escape, true);
    document.addEventListener('scroll', measure, true);
    window.addEventListener('resize', measure);
    return () => {
      document.removeEventListener('pointerdown', away, true);
      document.removeEventListener('pointerup', lifted, true);
      document.removeEventListener('pointercancel', lifted, true);
      pointerHeld = false;
      document.removeEventListener('keydown', escape, true);
      document.removeEventListener('scroll', measure, true);
      window.removeEventListener('resize', measure);
    };
  });
</script>

<span bind:this={picker} class="picker" onfocusout={onleave} data-record-picker>
  <button bind:this={button} type="button" class="button" aria-expanded={open} aria-controls={panelId} aria-label={`Starts a recording: ${words}`}
    onclick={() => (open ? close() : void show())} data-analysis-control="records">
    <span class="words">{words}</span><svg viewBox="0 0 20 20" aria-hidden="true"><path d="M6 8l4 4 4-4" /></svg>
  </button>
  {#if open}
    <div bind:this={panel} class="panel" id={panelId} role="group" aria-label="Starts a recording"
      style:left={`${place.left}px`} style:top={place.top === undefined ? undefined : `${place.top}px`}
      style:bottom={place.bottom === undefined ? undefined : `${place.bottom}px`} style:max-height={`${place.maxHeight}px`} data-record-panel>
      {#if stopped}
        <p class="stopped" role="status" data-record-stopped>That choice wasn’t saved, so the ones after it weren’t made. The line under Starts a recording says why.</p>
      {/if}
      <ClassChips data="record-class" chips={[chips.any, ...chips.classes]} onpress={press} />
      {#each chips.kinds as group (group.parent.key)}
        <p class="kind">Or only some {group.parent.label.toLowerCase()}</p>
        <ClassChips data="record-class" chips={group.chips} onpress={press} />
        <p class="help">{group.parent.key === '1' ? 'Other people are people who aren’t riding a bicycle or a motorcycle'
          : `${group.chips.at(-1)?.label} are ${group.parent.label.toLowerCase()} the detector names no kind for${group.parent.key === '3' ? ', such as horses, sheep and cows' : ''}`}.</p>
      {/each}
      <div class="separator" role="separator"></div>
      <ClassChips data="record-class" chips={[chips.motion]} onpress={press} />
      <p class="help">Plain motion is motion with no person, vehicle or animal, such as branches in the wind. Only where a stream records around events.</p>
    </div>
  {/if}
</span>

<style>
  .picker {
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

  .panel {
    position: fixed;
    z-index: 40;
    width: max-content;
    max-width: min(360px, calc(100vw - 16px));
    box-sizing: border-box;
    overflow-y: auto;
    padding: var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
    font-size: var(--sw-size-small);
    text-align: left;
  }

  .stopped {
    margin: 0 0 var(--sw-3);
    color: var(--sw-slow);
    white-space: normal;
  }

  .kind {
    margin: var(--sw-2) 0;
    color: var(--sw-text-2);
  }

  .separator {
    height: 1px;
    margin: var(--sw-3) 0;
    background: var(--sw-hairline);
  }

  .help {
    margin: var(--sw-2) 0 0;
    color: var(--sw-text-3);
    font-size: var(--sw-size-caption);
    white-space: normal;
  }

  @media (max-width: 699px) {
    .button {
      max-width: 100%;
    }
  }

  @media (pointer: coarse) {
    .button {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
