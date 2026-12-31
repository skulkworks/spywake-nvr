<!--
  Asking before a change that may shorten retention: the server's estimate of what goes, per
  camera and stream about how many hours and which dates, and about how many events with their pictures (or that they
  can't be counted now); "Incomplete." naming each location the server couldn't count; then Delete Older Footage in
  red. Asked again after a stale preview, it says why above the figures. `extra` goes before the figures (Use Defaults
  lists the values that change there).
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { RetentionPreview } from '../../lib/sw/api';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { ASKED_AGAIN, estimateLines, incompleteLines } from './retention';

  let { title, preview, again, busy, timeZone, cameraName, single, onconfirm, oncancel, extra, confirm = 'Delete Older Footage' }: {
    title: string;
    preview: RetentionPreview;
    again: boolean;
    busy: boolean;
    timeZone: string;
    cameraName: (id: string) => string;
    /** The change is about one camera: its lines are listed without its name. */
    single: boolean;
    onconfirm: () => void;
    oncancel: () => void;
    extra?: Snippet;
    confirm?: string;
  } = $props();

  const cameras = $derived(estimateLines(preview.estimate, timeZone));
  const gaps = $derived(incompleteLines(preview.estimate, single ? 1 : preview.estimate.cameras.length));
</script>

<ConfirmSheet {title} {confirm} danger {busy} {onconfirm} {oncancel} name="retention">
  {#if again}<p class="again" role="status" data-retention-again>{ASKED_AGAIN}</p>{/if}
  {#if extra}{@render extra()}{/if}
  <p>Deleting starts with the server’s next clean-up passes. About this much goes:</p>
  {#if cameras.length === 0}
    <p data-retention-nothing>Nothing that could be counted.</p>
  {:else if single && cameras.length === 1}
    <ul data-retention-camera={cameras[0].cameraId}>
      {#each cameras[0].lines as line, index (index)}<li>{line}</li>{/each}
    </ul>
  {:else}
    {#each cameras as camera (camera.cameraId)}
      <p class="camera">{cameraName(camera.cameraId)}</p>
      <ul data-retention-camera={camera.cameraId}>
        {#each camera.lines as line, index (index)}<li>{line}</li>{/each}
      </ul>
    {/each}
  {/if}
  {#each gaps as gap, index (index)}
    <p class="incomplete" data-retention-incomplete><b>Incomplete.</b> {gap}</p>
  {/each}
  <p>An estimate from the server a moment ago, for this change alone. This can’t be undone.</p>
</ConfirmSheet>

<style>
  ul {
    margin: 0 0 10px;
    padding-left: 18px;
    color: var(--sw-text);
  }

  li + li {
    margin-top: 4px;
  }

  .camera {
    margin: 10px 0 4px !important;
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text);
  }

  .incomplete,
  .again {
    color: var(--sw-slow);
  }

  .incomplete b {
    font-weight: var(--sw-weight-bold);
  }
</style>
