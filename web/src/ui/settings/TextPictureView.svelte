<!-- A picture with camera text on it as the clients draw it, as wide as its place; on a plain one, the text alone. -->
<script lang="ts">
  import type { TextConfig } from '../../lib/sw/text-overlay-format';
  import StillCanvas from '../StillCanvas.svelte';
  import type { StillBitmap } from '../stills';
  import { exampleFrame } from './camera-text';
  import type { TextPicture } from './TextOverlayPreview.svelte';

  let { picture, text }: { picture: TextPicture | undefined; text: TextConfig } = $props();

  /** Stands in for a picture: a grey 16:9 one. */
  function plain(): StillBitmap | null {
    if (typeof document === 'undefined' || !document.createElement) return null;
    const canvas = document.createElement('canvas');
    canvas.width = 1280;
    canvas.height = 720;
    const context = canvas.getContext('2d');
    if (context) {
      context.fillStyle = '#2A2E34';
      context.fillRect(0, 0, 1280, 720);
    }
    return Object.assign(canvas, { close: () => {} });
  }
  const opened = Date.now() * 1000;
  const bitmap = $derived(picture?.bitmap ?? plain());
  const frame = $derived(exampleFrame(picture?.frame, opened));
</script>

<div class="picture" style:--aspect={picture ? picture.bitmap.width / picture.bitmap.height : 16 / 9}>
  <StillCanvas {bitmap} {frame} {text} />
</div>

<style>
  /* A tall picture keeps black at its sides, so that it never fills the screen. */
  .picture {
    width: 100%;
    aspect-ratio: max(var(--aspect), 1.6);
    background: var(--sw-video);
  }
</style>
