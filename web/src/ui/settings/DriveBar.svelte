<!--
  One drive's space on Settings → Storage: a bar with each footage location's footage on that
  drive, the stills when the images location is on it too, what else uses it and what is free, with Keep free marked
  at the free end, and a legend with each part's size. Locations on one drive share it, so it is drawn once for them.
  Until every part is counted the bar is the drive's used and free alone, and the legend says the breakdown isn't
  known yet.
-->
<script lang="ts">
  import { bytesText, type Drive, type Segment } from './storage';

  let { bar, named = false }: {
    bar: NonNullable<Drive['bar']>;
    /** Several locations on the drive: each footage part is named after its location instead of "Footage". */
    named?: boolean;
  } = $props();

  const percent = (bytes: number) => `${Math.max(0, Math.min(100, (bytes / bar.total) * 100))}%`;
  const label = (segment: Segment) => {
    if (segment.kind === 'footage') return named ? segment.name : 'Footage';
    return { stills: 'Stills', other: 'Other', free: 'Free', used: 'Used' }[segment.kind];
  };
  const shown = $derived(bar.segments.filter((segment) => segment.kind !== 'free' || bar.total > 0));
  const words = $derived(shown.map((segment) => `${label(segment)} ${bytesText(segment.bytes)}`).join(', '));
</script>

<div class="space" data-drive-bar>
  <div class="meter" role="img" aria-label={words}>
    {#each shown as segment, index (index)}
      {#if segment.kind !== 'free'}
        <i class="part {segment.kind} {segment.kind === 'footage' ? `foot-${segment.index % 3}` : ''}" style:width={percent(segment.bytes)}
          data-bar-part={segment.kind === 'footage' ? segment.id : segment.kind}></i>
      {/if}
    {/each}
    <i class="rest"></i>
    {#if bar.reserve > 0}<i class="reserve" style:width={percent(bar.reserve)} data-bar-part="reserve"></i>{/if}
  </div>
  <div class="legend">
    {#each shown as segment, index (index)}
      <span data-legend={segment.kind === 'footage' ? segment.id : segment.kind}>
        <i class="key {segment.kind} {segment.kind === 'footage' ? `foot-${segment.index % 3}` : ''}"></i>{label(segment)} {bytesText(segment.bytes)}
      </span>
    {/each}
    {#if !bar.known}<span class="note" data-breakdown-unknown>Breakdown not known yet</span>{/if}
  </div>
</div>

<style>
  .space {
    margin-top: 10px;
  }

  .meter {
    position: relative;
    display: flex;
    height: 8px;
    border-radius: 4px;
    overflow: hidden;
    background: var(--sw-base);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .part {
    flex: none;
    height: 100%;
  }

  .rest {
    flex: 1;
  }

  .reserve {
    position: absolute;
    top: 0;
    right: 0;
    height: 100%;
    background: repeating-linear-gradient(135deg, rgba(255, 255, 255, 0.28) 0 2px, transparent 2px 4px);
  }

  .foot-0 {
    background: var(--sw-recorded);
  }

  .foot-1 {
    background: #8db3e0;
  }

  .foot-2 {
    background: #2f5f99;
  }

  .stills {
    background: var(--sw-animal);
  }

  .other {
    background: rgba(255, 255, 255, 0.28);
  }

  .used {
    background: rgba(255, 255, 255, 0.4);
  }

  .legend .note {
    color: var(--sw-text-3);
  }

  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
    margin-top: 8px;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .legend span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }

  .key {
    width: 8px;
    height: 8px;
    border-radius: 2px;
  }

  .key.free {
    background: var(--sw-base);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }
</style>
