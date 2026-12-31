<!--
  One event of a day tried (`TryDay`): its picture cut to the subject, what it is and when. The picture comes from the
  session's thumbnails, as an event row's does (`EventRow`), once the button is near the view; the class symbol stands
  in until it is drawn, and when there is none. It opens the event; one that is no longer kept can't be opened.
-->
<script lang="ts">
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import type { TrialEvent } from '../../lib/sw/api';
  import ClassGlyph from '../ClassGlyph.svelte';
  import { thumbChoice, type ThumbnailCache, type ThumbPicture } from '../events/thumbs';
  import type { EventClass } from '../timeline/events';

  let { event, name, cls, time, camera = null, picture = null, thumbs, onopen }: {
    event: TrialEvent;
    /** What it is: "Person". */
    name: string;
    cls: EventClass;
    time: string;
    /** Its camera's name, when the list has several cameras. */
    camera?: string | null;
    /** Where the picture of an event is that only a look at the video found: it has no stored one. */
    picture?: string | null;
    thumbs: ThumbnailCache | null;
    onopen: () => void;
  } = $props();

  let slot: HTMLSpanElement;
  let canvas: HTMLCanvasElement;
  let near = $state(false);
  let width = $state(0);
  let shown = $state(false);
  const snapshot = $derived(event.incident?.snapshot ?? null);

  $effect(() => {
    const watch = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      watch.disconnect();
      near = true;
    }, { rootMargin: '240px 0px' });
    watch.observe(slot);
    return () => watch.disconnect();
  });

  function draw(picture: ThumbPicture, across: number, scale: number) {
    canvas.width = Math.max(1, Math.round(across * scale));
    canvas.height = Math.max(1, Math.round((across * scale * 9) / 16));
    const fit = Math.max(canvas.width / picture.width, canvas.height / picture.height);
    const [w, h] = [canvas.width / fit, canvas.height / fit];
    try {
      canvas.getContext('2d')?.drawImage(picture as unknown as CanvasImageSource, (picture.width - w) / 2, (picture.height - h) / 2, w, h, 0, 0, canvas.width, canvas.height);
      shown = true;
    } catch {
      // Let go by the cache meanwhile: the symbol stays.
    }
  }

  $effect(() => {
    const [snap, across, scale] = [snapshot, width, devicePixelRatio.current || 1];
    if (!snap || !thumbs || !near || across <= 0) return;
    const cache = thumbs;
    let gone = false;
    void (async () => {
      const ask = thumbChoice(snap, across, scale);
      let picture = await cache.get(snap.id, ask.width, ask.crop, event.camera_id);
      if (!picture && ask.crop && !gone) {
        // The server turned the crop down: the whole picture.
        const whole = thumbChoice(snap, across, scale, true);
        picture = await cache.get(snap.id, whole.width, whole.crop, event.camera_id);
      }
      if (picture && !gone) draw(picture, across, scale);
    })();
    return () => { gone = true; };
  });
</script>

<button type="button" class="shot" disabled={!event.incident && !picture} onclick={onopen} data-try-shot={event.verdict}
  aria-label={`${name}, ${time}${camera ? `, ${camera}` : ''}${event.incident || picture ? '' : ', no longer kept'}`}>
  <span class="pic" bind:this={slot} bind:clientWidth={width}>
    <canvas class:shown bind:this={canvas}></canvas>
    {#if picture && near}<img class:shown src={picture} alt="" onload={() => { shown = true; }} />{/if}
    {#if !shown}<ClassGlyph {cls} />{/if}
  </span>
  <span class="what"><b>{name}</b><span class="time">{time}</span></span>
  {#if camera}<span class="camera">{camera}</span>{/if}
</button>

<style>
  .shot {
    min-width: 0;
    padding: 0;
    border: 0;
    border-radius: 6px;
    background: none;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
    touch-action: manipulation;
  }

  .shot:disabled {
    cursor: default;
  }

  .pic {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    aspect-ratio: 16 / 9;
    border-radius: 6px;
    overflow: hidden;
    background: var(--sw-chrome);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  canvas,
  img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    opacity: 0;
  }

  img {
    object-fit: cover;
  }

  .shown {
    opacity: 1;
  }

  .what {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 0 var(--sw-3);
    margin-top: var(--sw-2);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  b {
    min-width: 0;
    overflow-wrap: anywhere;
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .time {
    font-variant-numeric: tabular-nums;
  }

  .camera {
    display: block;
    font-size: var(--sw-size-caption);
    overflow-wrap: anywhere;
    color: var(--sw-text-2);
  }
</style>
