<!--
  The box lab, at /#boxes-lab: the boxes drawn by the media worker's own painter over a drawn
  two-tone background, never a camera picture, at these sizes: the camera view at 360, 640 and 1440 px,
  zoomed 2× and 4×, a phone zoomed, grid tiles above and below 320 px, a framed tile, and the fades. It makes no server
  calls and needs no sign-in. The browser tests read it (`swBoxLab`, `swBoxLabProbe`) and take its screenshots, which
  hold only drawn boxes. `still=faint|shown|hidden`, `label=class|confidence` and `grid=from-320|never` switch the
  owner's undecided choices; `focus=<id>` (with `selected=1`) shows a box under the pointer
  or selected; `light=day|night|snow`. Remove this folder and its lines in App.svelte with the track lab.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { BoxPainter, probeBoxes, type BoxCounts, type DrawnBoxPlace } from '../../lib/sw/box-paint';
  import type { CanvasContext, PictureView } from '../../lib/sw/decoder';
  import { BACKGROUND, EDGE, fadeScene, HORIZON, labOptions, VIEWS, YARD, type LabView, type Light } from './scenes';
  import { testHook } from '../../test-hooks';

  const options = labOptions(location.hash.includes('?') ? location.hash.slice(location.hash.indexOf('?')) : location.search);
  const ratio = window.devicePixelRatio || 1;
  type Drawn = { counts: BoxCounts; places: DrawnBoxPlace[]; ratio: number; width: number; height: number; view: PictureView | null };
  const drawn: Record<string, Drawn> = {};
  const under: Record<string, CanvasContext> = {};

  /** The background through the view: sky above the horizon, ground below. */
  function background(context: CanvasContext, light: Light, view: LabView['view'] | undefined) {
    const { width, height } = context.canvas;
    const v = view ?? { x: 0, y: 0, w: 1, h: 1 };
    const horizon = Math.max(0, Math.min(height, (HORIZON - v.y) / v.h * height));
    context.fillStyle = BACKGROUND[light].sky;
    context.fillRect(0, 0, width, horizon);
    context.fillStyle = BACKGROUND[light].ground;
    context.fillRect(0, horizon, width, height - horizon);
  }

  function draw(canvas: HTMLCanvasElement, lab: LabView) {
    canvas.width = Math.round(lab.width * ratio);
    canvas.height = Math.round(lab.height * ratio);
    const context = canvas.getContext('2d', { alpha: false })!;
    background(context, options.light, lab.view);
    const alone = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d', { alpha: false })!;
    background(alone, options.light, lab.view);
    under[lab.id] = alone;
    const painter = new BoxPainter();
    painter.ratio = ratio;
    painter.css = { width: lab.width, height: lab.height };
    painter.tile = lab.tile === true;
    painter.focus = options.focus;
    if (lab.frame) {
      const left = (lab.width - lab.frame.width) / 2;
      painter.shown = { x: left / lab.width, y: 0, w: lab.frame.width / lab.width, h: lab.frame.height / lab.height };
    }
    const places: DrawnBoxPlace[] = [];
    const counts = painter.draw(context, lab.scene === 'yard' ? YARD : lab.scene === 'edge' ? EDGE : fadeScene(), lab.view ?? null, places, { style: options.style });
    drawn[lab.id] = { counts, places, ratio, width: canvas.width, height: canvas.height, view: lab.view ?? null };
    // The canvas taken away: its drawing and its background alone go with it.
    return () => {
      delete drawn[lab.id];
      delete under[lab.id];
    };
  }

  // The tests' readouts, on the window while the lab is open and taken off when it closes.
  if (__SW_TEST_HOOKS__) onMount(() => {
    const unhook = [
      testHook('swBoxLab', (): Record<string, Drawn> => drawn),
      testHook('swBoxLabProbe', (id: string) => {
        const canvas = document.querySelector<HTMLCanvasElement>(`canvas[data-lab="${id}"]`);
        const result = drawn[id];
        if (!canvas || !result) return null;
        return probeBoxes(canvas.getContext('2d')!, result.places, result.view, null, under[id], result.ratio);
      }),
    ];
    return () => { for (const off of unhook) off(); };
  });
</script>

<main class="lab" data-boxes-lab data-light={options.light}>
  <h1>Box lab</h1>
  {#each VIEWS as lab (lab.id)}
    <section data-lab-view={lab.id}>
      <h2>{lab.title}</h2>
      {#if lab.frame}
        <div class="frame" style:width="{lab.frame.width}px" style:height="{lab.frame.height}px">
          <canvas data-lab={lab.id} style:left="{-(lab.width - lab.frame.width) / 2}px" style:width="{lab.width}px" style:height="{lab.height}px" {@attach (canvas) => draw(canvas, lab)}></canvas>
        </div>
      {:else}
        <canvas data-lab={lab.id} style:width="{lab.width}px" style:height="{lab.height}px" {@attach (canvas) => draw(canvas, lab)}></canvas>
      {/if}
    </section>
  {/each}
</main>

<style>
  .lab {
    padding: var(--sw-6);
    background: var(--sw-base);
    color: var(--sw-text);
    font-family: var(--sw-font);
    min-height: 100vh;
  }
  h1 { font-size: var(--sw-size-large); margin: 0 0 var(--sw-6); }
  h2 { font-size: var(--sw-size-small); color: var(--sw-text-2); font-weight: 600; margin: var(--sw-6) 0 var(--sw-3); }
  section { display: inline-block; vertical-align: top; margin: 0 var(--sw-6) var(--sw-4) 0; }
  canvas { display: block; border-radius: var(--sw-r-tile); }
  .frame { position: relative; overflow: hidden; border-radius: var(--sw-r-tile); }
  .frame canvas { position: absolute; top: 0; border-radius: 0; }
</style>
