<script lang="ts">
  import { untrack } from 'svelte';
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import type { GridArchive } from './grid-archive';
  import { decodeStill } from './stills';
  import { drawnSize, type PictureBox } from './tile-picture';
  import { formatTime } from './timeline/timezone';
  import { SEC_US } from './timeline/units';

  let { archive, id, timeUs, playing, scrubbing, picture, timeZone, fallback, onpicture }: {
    archive: GridArchive;
    id: string;
    timeUs: number;
    playing: boolean;
    scrubbing: boolean;
    picture: PictureBox;
    timeZone: string;
    fallback: string;
    /** The time of the still shown, or null for none; `stamped` while its time stands in the tile's corner. */
    onpicture?: (at: number | null, stamped: boolean) => void;
  } = $props();

  const preferTimed = $derived(!scrubbing && drawnSize(picture, devicePixelRatio.current ?? 1).width > 320);

  let canvas: HTMLCanvasElement;
  let lastPreference: boolean | undefined;
  let stillAt = $state<number | null>(null);
  let message = $state('');
  const stamped = $derived(stillAt !== null && Math.abs(stillAt - timeUs) > 2 * SEC_US);
  $effect(() => { onpicture?.(stillAt, stamped); });
  $effect(() => () => onpicture?.(null, false));
  // An uninterrupted clock only samples stills every two seconds. A seek uses its exact time.
  const sample = $derived(playing ? Math.floor(timeUs / (2 * SEC_US)) : timeUs);
  $effect(() => {
    void sample;
    const at = untrack(() => timeUs);
    const abort = new AbortController();
    const signal = abort.signal;
    if (!playing) {
      stillAt = null;
      message = '';
    }
    void show(at, signal, preferTimed);
    return () => abort.abort();
  });

  async function show(at: number, signal: AbortSignal, preferTimed: boolean) {
    const reply = await archive.still(id, at, signal, preferTimed);
    if (signal.aborted) return;
    if (reply?.ok) {
      if (stillAt === reply.pictureUs && lastPreference === preferTimed) return;
      try {
        const image = await decodeStill(reply.blob);
        try {
          if (signal.aborted) return;
          const scale = Math.min(1, Math.max(canvas.clientWidth, canvas.clientHeight) * (devicePixelRatio.current ?? 1) / Math.max(image.width, image.height));
          canvas.width = Math.max(1, Math.round(image.width * scale));
          canvas.height = Math.max(1, Math.round(image.height * scale));
          canvas.getContext('2d')?.drawImage(image, 0, 0, canvas.width, canvas.height);
          lastPreference = preferTimed;
          stillAt = reply.pictureUs;
          message = '';
          return;
        } finally {
          image.close();
        }
      } catch {
        // The picture couldn't be decoded.
      }
    }
    stillAt = null;
    message = fallback;
  }
</script>

<canvas
  class:shown={stillAt !== null}
  bind:this={canvas}
  aria-hidden="true"
  style:left="{picture.left}px"
  style:top="{picture.top}px"
  style:width="{picture.width}px"
  style:height="{picture.height}px"
  data-grid-still={stillAt ?? undefined}
></canvas>
{#if stillAt !== null && stamped}
  <time class="stamp" id="grid-footage-{id}" data-grid-still-time datetime={new Date(stillAt / 1000).toISOString()}>{formatTime(stillAt, timeZone, true)}</time>
{:else if message}
  <span class="note" id="grid-footage-{id}">{message}</span>
{/if}

<style>
  canvas {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
  }

  canvas.shown { visibility: visible; }

  .note {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: var(--sw-text-3);
    font-size: var(--sw-size-caption);
  }

  .stamp {
    position: absolute;
    top: 4px;
    left: var(--sw-3);
    padding: 2px var(--sw-2);
    border-radius: var(--sw-r-tile);
    background: var(--sw-glass);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
  }
</style>
