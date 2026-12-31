<script lang="ts">
  // Arrange's bar, under the top bar while the grid is being arranged: what is being arranged and for which device,
  // the column count, how the pictures show, a line on what the result is, and Reset, Cancel and Done. On a phone
  // it takes two lines: the title and the actions, then the columns and the pictures across the width.
  import { untrack } from 'svelte';
  import type { PictureFit } from './grid';
  import type { ColumnsChoice } from './grid-arrange';

  let { choices, cols, result, onCols, pictures, onPictures, onReset, onCancel, onDone }: {
    choices: readonly ColumnsChoice[];
    /** The column count chosen; 0 is Fit all. */
    cols: number;
    result: { text: string; warn: boolean };
    onCols: (cols: number) => void;
    /** How the tiles show their pictures: Fill (the width filled, cropped) or Whole. Previewed at once, kept on Done. */
    pictures: PictureFit;
    onPictures: (pictures: PictureFit) => void;
    onReset: () => void;
    onCancel: () => void;
    onDone: () => void;
  } = $props();

  // On a phone a warning takes a line of its own, and a long line on the result wraps, so the bar's height follows the
  // result. The result shown changes in the next animation frame, never in the same task: it is worked out from the
  // grid area's size, so a change made inside that area's ResizeObserver delivery would resize the very area just
  // measured, which WebKit reports as a ResizeObserver loop. In the next frame it changes before layout and the area is
  // measured again at once.
  let shown = $state({ text: '', warn: false });
  $effect(() => {
    const next = { text: result.text, warn: result.warn };
    if (next.text === untrack(() => shown.text) && next.warn === untrack(() => shown.warn)) return;
    const frame = requestAnimationFrame(() => { shown = next; });
    return () => cancelAnimationFrame(frame);
  });
</script>

<div class="arrange-bar" role="toolbar" aria-label="Arrange this device’s grid" data-arrange-bar>
  <span class="title"><strong>Arrange</strong><span class="where">{' · This device only'}</span></span>
  <span class="controls">
  <span class="cols">
    <span class="label" id="arrange-columns">Columns</span>
    <span class="seg" role="group" aria-labelledby="arrange-columns">
      {#each choices as choice (choice.cols)}
        <button
          type="button"
          aria-pressed={choice.cols === cols}
          disabled={choice.disabled}
          title={choice.title}
          data-columns={choice.cols}
          onclick={() => onCols(choice.cols)}
        >{choice.label}</button>
      {/each}
    </span>
  </span>
  <span class="cols pics">
    <span class="label" id="arrange-pictures">Picture</span>
    <span class="seg" role="group" aria-labelledby="arrange-pictures">
      <button
        type="button"
        aria-pressed={pictures === 'fill'}
        title="Fill the space, cutting off the edges of a picture where it has to"
        data-pictures="fill"
        onclick={() => onPictures('fill')}
      >Fill</button>
      <button
        type="button"
        aria-pressed={pictures === 'whole'}
        title="Show the whole pictures, with black where they don’t reach"
        data-pictures="whole"
        onclick={() => onPictures('whole')}
      >Whole</button>
    </span>
  </span>
  </span>
  <span class="result" class:warn={shown.warn} class:line={shown.warn} role="status" data-arrange-result>{shown.text}</span>
  <span class="actions">
    <button type="button" class="btn ghost" title="Fit all, in the camera list’s order" data-arrange-reset onclick={onReset}>Reset</button>
    <button type="button" class="btn" title="Put everything back as it was" data-arrange-cancel onclick={onCancel}>Cancel</button>
    <button type="button" class="btn accent" title="Keep this layout on this device (Enter)" data-arrange-done onclick={onDone}>Done</button>
  </span>
</div>

<style>
  .arrange-bar {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3) var(--sw-5);
    padding: var(--sw-2) max(var(--sw-5), env(safe-area-inset-right)) var(--sw-2) max(var(--sw-5), env(safe-area-inset-left));
    background: var(--sw-chrome);
    border-bottom: 1px solid var(--sw-hairline-strong);
    position: relative;
    z-index: 15;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .title strong {
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
  }

  .where {
    color: var(--sw-text-3);
  }

  /* One box for the columns and the pictures only on a phone, where they share a line. */
  .controls {
    display: contents;
  }

  .cols {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
  }

  .seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
  }

  .seg button {
    min-width: 30px;
    height: 28px;
    padding: 0 var(--sw-3);
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    touch-action: manipulation;
  }

  .seg button:not(:disabled):is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .seg button[aria-pressed="true"] {
    background: var(--sw-control-hover);
    color: var(--sw-text);
  }

  .seg button:disabled {
    opacity: 0.35;
    cursor: not-allowed;
  }

  .result {
    min-width: 0;
  }

  .result.warn {
    color: var(--sw-slow);
  }

  .actions {
    display: flex;
    gap: var(--sw-2);
    margin-left: auto;
  }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: 32px;
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro);
  }

  .btn.ghost {
    background: transparent;
    color: var(--sw-text-2);
  }

  .btn.ghost:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .btn.accent {
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  @media (pointer: coarse) {
    .seg button {
      height: 38px;
      min-width: 38px;
    }

    .btn {
      min-height: var(--sw-hit-touch);
    }
  }

  /* A phone: two lines, the title and the actions, then the columns across the whole width. "This device only" gives
     way, and so does the line on the result unless it is a warning; the columns the window
     cannot show are left out (columnsChoices). */
  @media (width < 600px) {
    .arrange-bar {
      gap: var(--sw-2) var(--sw-3);
    }

    .where,
    .result:not(.line),
    .cols > .label {
      display: none;
    }

    .actions {
      order: 1;
    }

    /* The columns and the pictures share the second line: the columns take what the pictures leave. */
    .controls {
      order: 2;
      width: 100%;
      display: flex;
      gap: var(--sw-3);
    }

    .cols {
      flex: 1 1 auto;
    }

    .cols.pics {
      flex: none;
    }

    /* A warning (larger tiles reduced, tiles that would be too small) still shows, on its own line under the columns. */
    .result.line {
      order: 3;
      width: 100%;
    }

    .seg {
      flex: 1;
    }

    .seg button {
      flex: 1;
    }
  }
</style>
