<!-- Where a text stands: a small picture with its nine places to press. Radios, so the arrow keys move through them. -->
<script lang="ts">
  import type { TextAnchor } from '../../lib/sw/api';
  import { PLACES } from './camera-text';

  let { value, labelledby, onchange }: { value: TextAnchor; labelledby: string; onchange: (anchor: TextAnchor) => void } = $props();
  const name = `place-${Math.random().toString(36).slice(2)}`;
</script>

<div class="places" role="radiogroup" aria-labelledby={labelledby} data-place={value}>
  {#each PLACES as { anchor, label } (anchor)}
    <label class="place" title={label}>
      <input type="radio" {name} value={anchor} aria-label={label} checked={value === anchor} tabindex={value === anchor ? 0 : -1} onchange={() => onchange(anchor)} />
      <span class="mark"></span>
    </label>
  {/each}
</div>

<style>
  .places {
    display: grid;
    grid-template: repeat(3, 34px) / repeat(3, 60px);
    padding: var(--sw-1);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
  }

  .place {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sw-3);
    border-radius: var(--sw-r-tile);
    cursor: pointer;
  }

  .place:nth-child(3n + 1) { justify-content: flex-start; }
  .place:nth-child(3n) { justify-content: flex-end; }
  .place:nth-child(-n + 3) { align-items: flex-start; }
  .place:nth-child(n + 7) { align-items: flex-end; }

  input {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    margin: 0;
    opacity: 0;
    cursor: pointer;
  }

  /* A line of text, where it would be. */
  .mark {
    width: 24px;
    height: 5px;
    border-radius: 3px;
    background: var(--sw-text-3);
  }

  .place:has(input:is(:hover, :focus-visible)) {
    border-radius: var(--sw-r-tile);
    background: var(--sw-lift);
    box-shadow: none;
  }

  .place:has(input:checked) {
    background: var(--sw-accent-tint);
  }

  .place:has(input:checked:is(:hover, :focus-visible)) {
    box-shadow: none;
    background: var(--sw-accent-tint-hover);
  }

  .place:has(input:checked) .mark {
    background: var(--sw-accent);
  }

  @media (max-width: 699px), (pointer: coarse) {
    .places {
      grid-template: repeat(3, var(--sw-hit-touch)) / repeat(3, 1fr);
      width: min(100%, 260px);
    }
  }
</style>
