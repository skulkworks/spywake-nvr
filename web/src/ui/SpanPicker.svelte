<script lang="ts">
  // A tile's size picker in Arrange: a 3×3 square of cells under the tile's size button. Pointing at a cell previews
  // its size with a word on what it shows; a click or tap sets it. A size the columns cannot hold is hatched, and
  // pointing at or tapping it says why. "Reset to 1×1" below. Arrows move between the cells; Esc closes it (the grid
  // screen's keys).
  import type { Span } from './grid';
  import { sizeCells, sizeWords, type SizeCell } from './grid-arrange';
  import { plainKey } from './keys';

  let { name, current, cols, switches, anchor, onPick, onClose }: {
    /** The camera's name. */
    name: string;
    /** Its span now. */
    current: Span;
    /** The columns sizes are offered for. */
    cols: number;
    /** Picking a size switches Fit all to `cols` columns. */
    switches: boolean;
    /** The size button's box in the window, which the picker opens beside. */
    anchor: DOMRect;
    onPick: (span: Span) => void;
    onClose: () => void;
  } = $props();

  const cells = $derived(sizeCells(cols));
  let pointed = $state<SizeCell | null>(null);
  const shown = $derived(pointed ?? { cs: current.cs, rs: current.rs, available: true, reason: null });

  let element: HTMLElement;
  let place = $state({ left: -9999, top: -9999 });
  // Beside the size button: right edges aligned, under it, or above it when there is no room below; inside the window.
  $effect(() => {
    const box = element.getBoundingClientRect();
    const margin = 8;
    const left = Math.max(margin, Math.min(innerWidth - box.width - margin, anchor.right - box.width));
    const below = anchor.bottom + 6;
    const top = below + box.height > innerHeight - margin ? Math.max(margin, anchor.top - box.height - 6) : below;
    place = { left, top };
  });

  // The current size's cell takes focus when it opens, so the arrows start there.
  $effect(() => {
    const cell = element.querySelector<HTMLElement>(`[data-cs="${current.cs}"][data-rs="${current.rs}"]`) ?? element.querySelector<HTMLElement>('.cell');
    cell?.focus({ preventScroll: true });
  });

  function pick(cell: SizeCell) {
    if (!cell.available) {
      pointed = cell;
      return;
    }
    onPick({ cs: cell.cs, rs: cell.rs });
  }

  function onKeydown(event: KeyboardEvent) {
    const target = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>('.cell') : null;
    if (!target) return;
    const cs = Number(target.dataset.cs), rs = Number(target.dataset.rs);
    const step: Record<string, [number, number]> = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
    const move = step[event.key];
    // An arrow alone: not with a modifier, not a held key's repeat, not while composing.
    if (!move || !plainKey(event, event.key)) return;
    event.preventDefault();
    event.stopPropagation();
    const next = element.querySelector<HTMLElement>(`[data-cs="${cs + move[0]}"][data-rs="${rs + move[1]}"]`);
    next?.focus();
  }

  function onFocusIn(event: FocusEvent) {
    const target = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>('.cell') : null;
    pointed = target ? (cells.find((cell) => cell.cs === Number(target.dataset.cs) && cell.rs === Number(target.dataset.rs)) ?? null) : null;
  }
</script>

<div
  class="picker"
  role="dialog"
  tabindex="-1"
  aria-label="Tile size of {name}"
  data-span-picker
  data-layer
  bind:this={element}
  style:left="{place.left}px"
  style:top="{place.top}px"
  onkeydown={onKeydown}
  onfocusin={onFocusIn}
  onpointerleave={() => { pointed = null; }}
>
  <div class="head">Tile size</div>
  <div class="for">{name}{switches ? ` · picking a size switches to ${cols} columns` : ''}</div>
  <div class="cells">
    {#each cells as cell (`${cell.cs}×${cell.rs}`)}
      <button
        type="button"
        class="cell"
        class:in={cell.cs <= shown.cs && cell.rs <= shown.rs && shown.available}
        class:cur={cell.cs <= current.cs && cell.rs <= current.rs && pointed === null}
        aria-disabled={cell.available ? undefined : 'true'}
        aria-label="{cell.cs} wide, {cell.rs} tall{cell.reason ? `: ${cell.reason}` : ''}"
        aria-pressed={cell.cs === current.cs && cell.rs === current.rs}
        title={cell.reason ?? `${cell.cs} × ${cell.rs}`}
        data-cs={cell.cs}
        data-rs={cell.rs}
        data-reason={cell.reason ?? undefined}
        onpointerenter={() => { pointed = cell; }}
        onclick={() => pick(cell)}
      ></button>
    {/each}
  </div>
  <div class="what" data-span-what aria-live="polite">
    <b>{shown.cs} × {shown.rs}</b><br />{shown.reason ?? sizeWords(shown)}
  </div>
  <button type="button" class="reset" disabled={current.cs === 1 && current.rs === 1} data-span-reset onclick={() => onPick({ cs: 1, rs: 1 })}>Reset to 1×1</button>
  <button type="button" class="visually-hidden" onclick={onClose}>Close</button>
</div>

<style>
  /* The square of cells fills the popup's width, with 8 px of padding round it. */
  .picker {
    position: fixed;
    z-index: 60;
    width: 196px;
    padding: var(--sw-4);
    border-radius: var(--sw-r-panel);
    border: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel);
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
  }

  .head {
    font-weight: var(--sw-weight-semibold);
  }

  .for {
    margin: 2px 0 var(--sw-3);
    color: var(--sw-text-3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .cells {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 4px;
  }

  /* 16:9 blocks, as wide as the square allows: about 57 × 32 px with a mouse, 65 × 37 with a finger. */
  .cell {
    width: 100%;
    aspect-ratio: 16 / 9;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: var(--sw-raised);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    cursor: pointer;
    touch-action: manipulation;
  }

  .cell.in {
    background: var(--sw-accent-tint);
    box-shadow: inset 0 0 0 1.5px var(--sw-accent);
  }

  .cell.cur {
    background: rgba(255, 116, 0, 0.42);
    box-shadow: inset 0 0 0 1.5px var(--sw-accent);
  }

  .cell[aria-disabled="true"] {
    cursor: not-allowed;
    --hatch: repeating-linear-gradient(135deg, transparent 0 4px, rgba(255, 255, 255, 0.07) 4px 6px);
    background: var(--hatch);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .what {
    min-height: 34px;
    margin-top: var(--sw-3);
    text-align: center;
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  .what b {
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
  }

  /* Laid over what the cell says of the size: chosen, in reach, or not possible. */
  .cells .cell:is(:hover, :focus-visible) {
    background-image: linear-gradient(var(--sw-lift-glass), var(--sw-lift-glass)), var(--hatch, none);
  }

  .reset {
    display: block;
    width: 100%;
    min-height: 32px;
    margin-top: var(--sw-2);
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text-2);
    font: inherit;
    cursor: pointer;
    touch-action: manipulation;
  }

  .reset:not(:disabled):is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .reset:disabled {
    opacity: 0.4;
    cursor: default;
  }

  @media (pointer: coarse) {
    .picker {
      width: 222px;
    }

    .reset {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
