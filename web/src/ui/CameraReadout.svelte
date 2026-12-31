<script lang="ts">
  // The performance figures at the bottom right of a camera's live picture (I, or their button), as in the Mac app. They
  // are there only while they are on and the picture is live, and then read the view's own counters once a second (the
  // media worker sends them whether anyone reads them or not): off, there is no timer and no element. They do not fade.
  import { untrack } from 'svelte';
  import type { LiveStats } from '../lib/sw/live';
  import { cameraReadoutLines, sameLines, type ReadoutLine } from './camera-readout';
  import { READOUT_INTERVAL_MS, readoutInterval } from './grid-readout';
  import { ViewReadout } from './readout';

  let { stats, lift }: {
    /** The live view's counters now, or null before it has any. */
    stats: () => LiveStats | null;
    /** How far a floating dock covers the picture from below, in CSS px. */
    lift: number;
  } = $props();

  const readout = new ViewReadout();
  let lines = $state.raw<readonly ReadoutLine[]>([]);
  function read() {
    const now = stats();
    const next = now && now.height > 0 ? cameraReadoutLines(readout.read(now, performance.now()), now.boxHold) : [];
    if (!sameLines(lines, next)) lines = next;
  }
  $effect(() => {
    untrack(read);
    return readoutInterval(READOUT_INTERVAL_MS, read);
  });
</script>

{#if lines.length}
  <div class="readout" style:--readout-lift="{lift}px" data-camera-readout>
    {#each lines as line, at (at)}
      <p>{#each line as part, i (i)}{i ? ' · ' : ''}<span class:warn={part.warn}>{part.text}</span>{/each}</p>
    {/each}
  </div>
{/if}

<style>
  .readout {
    position: absolute;
    right: max(var(--sw-4), env(safe-area-inset-right));
    bottom: calc(max(var(--sw-4), env(safe-area-inset-bottom)) + var(--readout-lift));
    z-index: 1;
    padding: 5px var(--sw-4);
    border-radius: 6px;
    background: var(--sw-readout-backing);
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    line-height: 1.4;
    text-align: right;
    pointer-events: none;
  }

  p {
    margin: 0;
    white-space: nowrap;
  }

  .warn {
    color: var(--sw-slow);
  }
</style>
