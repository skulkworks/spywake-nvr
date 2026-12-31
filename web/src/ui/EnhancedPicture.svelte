<!--
  An enhanced picture over the recorded one it was made from, in the canvas's own place (`box`, in the stage), at the part of
  the picture it shows. `view` is the part the canvas shows. The model's result begins and ends at whole pixels of the
  recording, so it reaches a little past the box, which clips it. The camera's text stays over it, where it was.
-->
<script lang="ts">
  import { placeOf, type EnhancedPicture } from './enhance';
  import type { PictureView } from './picture-zoom';
  import type { TextConfig, TextFrame } from '../lib/sw/text-overlay-format';
  import { linesOf, paintText, type TextInsets } from '../lib/sw/text-overlays';

  let { picture, away, view, box, text, frame, textInsets, ratio }: {
    picture: EnhancedPicture;
    /** The original shows. It stays drawn, so that it is back at once. */
    away: boolean;
    view: PictureView;
    box: { left: number; top: number; width: number; height: number };
    text: TextConfig | undefined;
    frame: TextFrame;
    textInsets: TextInsets;
    ratio: number;
  } = $props();
  const place = $derived(placeOf(picture.part, view));
  /** Drawn at once with its element, so the picture under it is never replaced by an empty one. */
  const draw = (bitmap: ImageBitmap) => (canvas: HTMLCanvasElement) => {
    [canvas.width, canvas.height] = [bitmap.width, bitmap.height];
    canvas.getContext('2d', { alpha: false })?.drawImage(bitmap, 0, 0);
  };
  const write = (canvas: HTMLCanvasElement) => {
    if (!text) return;
    [canvas.width, canvas.height] = [Math.round(box.width * ratio), Math.round(box.height * ratio)];
    const context = canvas.getContext('2d');
    if (context) paintText(context, linesOf(context, text, frame, [0, 0, box.width, box.height], textInsets), ratio);
  };
</script>

<div class="enhanced" style:left="{box.left}px" style:top="{box.top}px" style:width="{box.width}px" style:height="{box.height}px" style:visibility={away ? 'hidden' : null} data-enhanced>
  <canvas aria-hidden="true" {@attach draw(picture.bitmap)} style:left="{place.left}%" style:top="{place.top}%" style:width="{place.width}%" style:height="{place.height}%" data-enhanced-picture></canvas>
  {#if text}<canvas aria-hidden="true" class="text" {@attach write}></canvas>{/if}
</div>

<style>
  .enhanced {
    position: absolute;
    overflow: hidden;
    pointer-events: none;
  }

  canvas {
    position: absolute;
    display: block;
  }

  .text {
    inset: 0;
    width: 100%;
    height: 100%;
  }
</style>
