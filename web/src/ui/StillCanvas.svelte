<!--
  A stored still drawn on a canvas: fills its parent's box, the still fitted inside with the camera's `aspect` (its own without one) on black,
  showing only the part `view` names (fractions of the picture, the picture's zoom) when given. Drawn again when the
  still, the part, the box's size or the screen's pixel ratio changes, at the box's size in device pixels. Nothing when `bitmap` is null.
-->
<script lang="ts">
  import { createSubscriber } from 'svelte/reactivity';
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import type { PictureView } from '../lib/sw/decoder';
  import { onTextFont } from '../lib/sw/text-font';
  import type { TextConfig, TextFrame } from '../lib/sw/text-overlay-format';
  import type { TextInsets } from '../lib/sw/text-overlays';
  import { paintStill, type StillBitmap } from './stills';

  interface Props {
    bitmap: StillBitmap | null;
    text?: TextConfig;
    textInsets?: TextInsets;
    frame?: TextFrame;
    view?: PictureView | null;
    aspect?: number;
  }

  let { bitmap, view = null, text, textInsets, frame, aspect }: Props = $props();
  let canvas: HTMLCanvasElement;
  /** Drawn again when the letters of its text have come. */
  const lettersCame = createSubscriber(onTextFont);
  let width = $state(0);
  let height = $state(0);

  $effect(() => {
    const observer = new ResizeObserver(() => {
      width = canvas.clientWidth;
      height = canvas.clientHeight;
    });
    observer.observe(canvas);
    return () => observer.disconnect();
  });

  $effect(() => {
    void width;
    void height;
    if (text) lettersCame();
    paintStill(canvas, bitmap, view, devicePixelRatio.current ?? 1, text, frame, textInsets, aspect);
  });
</script>

<canvas bind:this={canvas} aria-hidden="true" data-still-canvas data-still-drawn={bitmap ? 'true' : 'false'}></canvas>

<style>
  canvas {
    display: block;
    width: 100%;
    height: 100%;
  }
</style>
