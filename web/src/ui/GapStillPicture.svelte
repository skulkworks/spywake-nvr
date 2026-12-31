<!--
  The picture on screen paused in a gap ("Stills in a gap"): the stored still nearest the
  playhead, over the picture's box (the camera's aspect, fitted to the screen) in place of the dimmed held picture,
  zoomed as the picture is, and a chip at the box's top left saying it is a still with no video here. The chip does not
  fade with the overlay: a still always says so. Boxes are never drawn on it (they belong to the recorded picture under
  it). Takes no pointer events, so the picture's taps, swipes and zoom work through it.
-->
<script lang="ts">
  import type { PictureView } from '../lib/sw/decoder';
  import type { TextConfig } from '../lib/sw/text-overlay-format';
  import type { TextInsets } from '../lib/sw/text-overlays';
  import StillCanvas from './StillCanvas.svelte';
  import { stillChipLabel, type StillBitmap } from './stills';

  interface Props {
    bitmap: StillBitmap;
    text?: TextConfig;
    textInsets?: TextInsets;
    pictureUs: number;
    /** Whether the still is a small preview picture or a full-size timed still. */
    source: 'preview' | 'timed';
    /** Formatted time of the still when it differs from the playhead by a second or more. */
    chipTime: string | null;
    /** The picture's box in the stage, in CSS pixels. */
    box: { left: number; top: number; width: number; height: number };
    /** The part of the picture shown (the zoom), or null for all of it. */
    view: PictureView | null;
    /** The camera's proportions, once known. */
    aspect?: number;
  }

  let { bitmap, pictureUs, source, chipTime, box, view, text, textInsets, aspect }: Props = $props();
</script>

<div
  class="gap-still"
  data-gap-still={pictureUs}
  data-still-source={source}
  style:left="{box.left}px"
  style:top="{box.top}px"
  style:width="{box.width}px"
  style:height="{box.height}px"
>
  <StillCanvas {bitmap} {view} {text} {textInsets} {aspect} frame={{ pts: pictureUs }} />
</div>
<span class="still-chip" data-still-chip style:--still-box-top="{box.top}px" style:--still-box-left="{box.left}px">
  <span class="kind">{stillChipLabel(source)}</span> · no video here{#if chipTime}<span>·</span><span data-still-chip-time>{chipTime}</span>{/if}
</span>

<style>
  .gap-still {
    position: absolute;
    pointer-events: none;
  }

  /* At the picture's top left, under the overlay's row, as the zoom chip sits at its top right. */
  .still-chip {
    position: absolute;
    z-index: 3;
    top: max(calc(var(--still-box-top) + var(--sw-4)), calc(var(--row-bottom) + var(--sw-4)));
    left: max(calc(var(--still-box-left) + var(--sw-4)), max(var(--sw-5), env(safe-area-inset-left)));
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    box-sizing: border-box;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    color: var(--sw-text-2);
    font-size: var(--sw-size-chip);
    white-space: nowrap;
    pointer-events: none;
  }

  .kind {
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
  }
</style>
