<!--
  Class chips: the chip picker for classes, each a toggle button that shows whether it
  is chosen. The zones editor's Looks for and the Starts a recording picker use it. A chip `covered` by another choice
  (a class's kinds while the class is chosen) shows chosen, fainter, and still takes a press.
-->
<script lang="ts">
  type Chip = { readonly key: string; readonly label: string; readonly pressed: boolean; readonly covered?: boolean };

  let { chips, onpress, data }: {
    chips: readonly Chip[];
    onpress: (key: string) => void;
    /** The `data-` attribute each chip carries its key in, for tests: `area-class` gives `data-area-class="1"`. */
    data: string;
  } = $props();
</script>

<div class="chips">
  {#each chips as chip (chip.key)}
    <button type="button" class="chip" class:covered={chip.covered} aria-pressed={chip.pressed} onclick={() => onpress(chip.key)}
      {...{ [`data-${data}`]: chip.key }}>{chip.label}</button>
  {/each}
</div>

<style>
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
    margin-bottom: var(--sw-2);
  }

  .chip {
    min-height: 30px;
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: 999px;
    background: var(--sw-raised);
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-small);
    cursor: pointer;
  }

  .chip[aria-pressed="true"] {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .chip.covered[aria-pressed="true"] {
    opacity: 0.6;
  }

  .chip[aria-pressed="true"]:not(:disabled):is(:hover, :focus-visible) {
    background: var(--sw-accent-hover);
  }

  .chip:disabled {
    cursor: default;
  }

  @media (pointer: coarse) {
    .chip {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
