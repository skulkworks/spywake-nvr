<!--
  The zoom slider of both timelines: a thin track with no filled part (a zoom has no amount) and a round thumb, larger
  for a finger. Its width is the parent's, through --zoom-slider-w and --zoom-slider-flex. Any other attribute goes on
  the input.
-->
<script lang="ts">
  import type { HTMLInputAttributes } from 'svelte/elements';

  let { value, max, valueText, onslide, ...rest }: Omit<HTMLInputAttributes, 'value' | 'max'> & {
    value: number;
    max: number;
    /** The span, in words. */
    valueText: string;
    onslide: (value: number) => void;
  } = $props();
</script>

<input
  {...rest}
  type="range"
  min="0"
  {max}
  step="1"
  {value}
  aria-label="Zoom"
  aria-valuetext={valueText}
  oninput={(event) => onslide(Number(event.currentTarget.value))}
/>

<style>
  input {
    -webkit-appearance: none;
    appearance: none;
    flex: var(--zoom-slider-flex, none);
    width: var(--zoom-slider-w, 120px);
    min-width: 0;
    height: var(--sw-hit-pointer);
    margin: 0;
    background: transparent;
    cursor: pointer;
    touch-action: none;
  }

  input:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  input::-webkit-slider-runnable-track {
    height: 4px;
    border-radius: 2px;
    background: var(--sw-control);
  }

  input::-moz-range-track {
    height: 4px;
    border-radius: 2px;
    background: var(--sw-control);
  }

  input:is(:hover, :focus-visible)::-webkit-slider-runnable-track {
    background: var(--sw-control-hover);
  }

  input:is(:hover, :focus-visible)::-moz-range-track {
    background: var(--sw-control-hover);
  }

  input::-webkit-slider-thumb {
    -webkit-appearance: none;
    width: 18px;
    height: 18px;
    margin-top: -7px;
    border-radius: 50%;
    background: var(--sw-text);
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.6);
  }

  input::-moz-range-thumb {
    width: 18px;
    height: 18px;
    border: 0;
    border-radius: 50%;
    background: var(--sw-text);
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.6);
  }

  input:is(:hover, :focus-visible)::-webkit-slider-thumb {
    background: #fff;
    scale: 1.2;
  }

  input:is(:hover, :focus-visible)::-moz-range-thumb {
    background: #fff;
    scale: 1.2;
  }

  @media (pointer: coarse) {
    input {
      height: var(--sw-hit-touch);
    }

    input::-webkit-slider-thumb {
      width: 26px;
      height: 26px;
      margin-top: -11px;
    }

    input::-moz-range-thumb {
      width: 26px;
      height: 26px;
    }
  }
</style>
