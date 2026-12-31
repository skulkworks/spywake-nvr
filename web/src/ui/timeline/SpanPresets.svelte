<!-- The spans in a span label's menu, the current one ticked. The menu around them is the parent's. -->
<script lang="ts">
  import { formatSpanLabel } from './zoom';

  let { options, spanUs, onpick }: {
    options: readonly number[];
    /** The view's span now. */
    spanUs: number;
    onpick: (spanUs: number) => void;
  } = $props();
</script>

{#each options as option (option)}
  {@const label = formatSpanLabel(option)}
  {@const current = formatSpanLabel(spanUs) === label}
  <button type="button" role="menuitemradio" aria-checked={current} data-span-option={option} onclick={() => onpick(option)}>
    <span>{label}</span><span class="tick" aria-hidden="true">{current ? '✓' : ''}</span>
  </button>
{/each}

<style>
  button {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-5);
    min-width: 104px;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    cursor: pointer;
    touch-action: manipulation;
  }

  .tick {
    width: 1em;
    color: var(--sw-accent);
    font-weight: var(--sw-weight-bold);
    text-align: right;
  }

  @media (pointer: coarse) {
    button {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
