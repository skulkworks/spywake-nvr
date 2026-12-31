<!--
  How loud a camera is heard, beside its speaker button: a thin track, filled up to a round thumb. Kept on this device.
  The camera's own levels in Settings use it too (`row`): as wide as the row lets it be, and there for a finger as well.
  Any other attribute goes on the input.
-->
<script lang="ts">
  import type { HTMLInputAttributes } from 'svelte/elements';

  let { value, label = 'Volume', row = false, onslide, ...rest }: Omit<HTMLInputAttributes, 'value'> & {
    /** From 0 to 1. */
    value: number;
    label?: string;
    row?: boolean;
    onslide?: (value: number) => void;
  } = $props();
  const percent = $derived(Math.round(value * 100));
</script>

<input type="range" min="0" max="100" step="1" value={percent} aria-label={label} aria-valuetext="{percent}%" title={label} style:--at="{percent}%"
  oninput={(event) => onslide?.(Number(event.currentTarget.value) / 100)} data-volume {...rest} class:row />

<style>
  input {
    -webkit-appearance: none;
    appearance: none;
    flex: none;
    width: 84px;
    height: var(--sw-hit-pointer);
    margin: 0 6px 0 14px;
    background: linear-gradient(to right, var(--sw-text) var(--at), var(--sw-control) var(--at)) center / 100% 3px no-repeat;
    border-radius: 2px;
    cursor: pointer;
    touch-action: none;
  }

  input:is(:hover, :focus-visible) {
    background-image: linear-gradient(to right, #fff var(--at), var(--sw-control-hover) var(--at));
  }

  input::-webkit-slider-thumb {
    -webkit-appearance: none;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    background: var(--sw-text);
  }

  input::-moz-range-thumb {
    width: 12px;
    height: 12px;
    border: 0;
    border-radius: 50%;
    background: var(--sw-text);
  }

  input:is(:hover, :focus-visible)::-webkit-slider-thumb {
    background: #fff;
    scale: 1.2;
  }

  input:is(:hover, :focus-visible)::-moz-range-thumb {
    background: #fff;
    scale: 1.2;
  }

  .row {
    flex: 1 1 180px;
    width: 180px;
    min-width: 0;
    margin: 0;
  }

  .row:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (pointer: coarse) {
    /* A phone or a tablet has buttons of its own for how loud it plays. */
    input:not(.row) {
      display: none;
    }

    /* A page scrolls when a finger moves up or down across it. */
    .row {
      height: var(--sw-hit-touch);
      touch-action: pan-y;
    }

    .row::-webkit-slider-thumb {
      width: 26px;
      height: 26px;
    }

    .row::-moz-range-thumb {
      width: 26px;
      height: 26px;
    }
  }
</style>
