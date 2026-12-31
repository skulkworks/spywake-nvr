<!--
  Settings → Viewing's example: a camera's own picture where the server has a suitable one, else
  sample pictures, whose boxes are drawn by the media worker's own painter (`BoxPainter`) with the rules the
  page shows, so they follow each choice as every screen will (viewing-example.ts paints them).
  - A camera's own picture: a stored detection snapshot with the boxes the server stored for that moment, chosen
    once when Viewing opens (example-choice.ts, ViewingPage holds the choice) and kept while the rules change, so it
    doesn't jump; Refresh chooses again. It is shown in both drawings, each as tall as the picture's proportions make it.
  - The illustration, when there is no suitable picture or it can't be read: the camera view is a driveway
    with a person walking past and a car parked for 30 seconds (`drive-person`), at 480 × 270 CSS px, the narrowest
    picture whose boxes carry labels, scaled down where the column is narrower; the grid tile 360 px wide
     is the same driveway a moment later (`drive-wind`), the person gone and the plants moving in the wind, which
    is plain motion and has no box. The painter draws it as a tile, so Boxes on grid tiles decides whether the parked
    car has a box there (unlabelled: labels start at 480 px). Each picture fills its canvas, with the boxes that came
    with the rendered scene (`drive.ts`). It is loaded once and painted only once it has decoded; until then, or if it fails to
    load, the canvas is the empty frame's colour, with the boxes drawn once it has settled either way.
  While the picture is being chosen, both canvases are the empty frame alone, so nothing flashes between the two.
  With the tile switch on, the illustrated tile has the grid's faint MOTION outline and chip (`GridTile.svelte`), drawn
  with the same tokens: its scene is the wind alone. A camera's own picture never has them, as what it shows is no
  plain motion, nor the empty frame while the picture is chosen; the line says
  what the switch does. A small line says which picture it is ("From Driveway, today at 14:05", or "Illustration").
  Plain motion's faint mark, listed and hidden change the timeline and Events, not a picture: the rows say them in words.
  One line says what the pictures show, and is what a screen reader hears. The camera view is over the grid tile and the
  line under both at every width, as the owner approved.
  In the test build only, what each canvas drew is on it for the specs (`data-drawn`, `data-faint`, `data-labels`,
  `data-example-picture`: `painted`, or `failed` when the picture didn't load, and `data-example-source`: the
  snapshot's ID or `illustration`); the shipped build has none.
-->
<script lang="ts">
  import { driveScenes, type SampleBox } from '../../assets/samples/drive';
  import type { BoxStyle } from '../../lib/sw/box-paint';
  import type { DrawnBox } from '../../lib/sw/overlays';
  import {
    blankExample, CAMERA_WIDTH, exampleCaption, examplePicture, paintExample, TILE_WIDTH, type ExampleCanvas, type ExampleShown,
    type ExampleView,
  } from './viewing-example';

  let { style, motionLightsTiles, shown, label, refreshable, refreshing, onrefresh }: {
    style: BoxStyle;
    /** Plain motion lights grid tiles: the switch on, and plain motion not hidden. */
    motionLightsTiles: boolean;
    /** The picture chosen (ViewingPage holds it), the illustration, or nothing yet. */
    shown: ExampleShown;
    /** Which picture it is, in words; empty while one is being chosen. */
    label: string;
    /** The server can have camera pictures (analysis.v1), so Refresh is offered. */
    refreshable: boolean;
    /** A new choice is under way. */
    refreshing: boolean;
    onrefresh: () => void;
  } = $props();

  function box(identity: string, { x, y, width, height }: SampleBox, extra: Partial<DrawnBox>): DrawnBox {
    return {
      identity, trackId: identity, x, y, width, height, classCode: 1, parent: 1, className: 'person', confidence: 0.91,
      status: 'measured', dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0, ...extra,
    };
  }
  const walking = driveScenes['drive-person'];
  const wind = driveScenes['drive-wind'];
  const CAR = box('car', walking.boxes.car, { classCode: 2, parent: 2, className: 'vehicle', confidence: 0.95, still: true });
  /** The camera view: the person walking past, and the car that hasn't moved for 30 seconds. */
  const CAMERA: ExampleView = {
    size: { width: CAMERA_WIDTH, height: 270 }, boxes: [CAR, box('person', walking.boxes.person, {})], tile: false, source: 'illustration',
  };
  /** The tile a moment later: only the parked car is an object; the plants moving in the wind are plain motion. */
  const TILE: ExampleView = { size: { width: TILE_WIDTH, height: 203 }, boxes: [CAR], tile: true, source: 'illustration' };

  const cameraView = $derived(shown.kind === 'real' ? shown.camera : CAMERA);
  const tileView = $derived(shown.kind === 'real' ? shown.tile : TILE);
  const caption = $derived(exampleCaption(style, { motionLightsTiles, real: shown.kind === 'real' }));

  /** Paints one canvas for what is shown: nothing but the empty frame while choosing; the art is loaded only when shown. */
  function paint(canvas: ExampleCanvas, view: ExampleView, art: string) {
    const ratio = window.devicePixelRatio || 1;
    if (shown.kind === 'choosing') {
      blankExample(canvas, view.size, ratio);
      return;
    }
    return paintExample(canvas, shown.kind === 'real' ? shown.picture : examplePicture(art), view, style, ratio);
  }
</script>

<div class="example" data-viewing-example>
  <div class="drawings">
    <figure class="camera">
      <canvas
        width={cameraView.size.width}
        height={cameraView.size.height}
        style:aspect-ratio={`${cameraView.size.width} / ${cameraView.size.height}`}
        aria-hidden="true"
        data-viewing-camera
        {@attach (canvas) => paint(canvas, cameraView, walking.url)}
      ></canvas>
      <figcaption aria-hidden="true">Camera view</figcaption>
    </figure>
    <figure class="tile">
      <div class="tile-frame">
        <canvas
          width={tileView.size.width}
          height={tileView.size.height}
          style:aspect-ratio={`${tileView.size.width} / ${tileView.size.height}`}
          aria-hidden="true"
          data-viewing-tile
          {@attach (canvas) => paint(canvas, tileView, wind.url)}
        ></canvas>
        {#if motionLightsTiles && shown.kind === 'illustration'}
          <span class="chip" aria-hidden="true" data-viewing-tile-chip><span class="dot"></span><span class="words">Motion</span></span>
          <span class="outline" aria-hidden="true" data-viewing-tile-outline></span>
        {/if}
      </div>
      <figcaption aria-hidden="true">Grid tile, 360 px</figcaption>
    </figure>
  </div>
  <div class="source">
    <span class="said" data-viewing-source>{label}</span>
    {#if refreshable}
      <button type="button" class="link sw-link" disabled={refreshing || shown.kind === 'choosing'} onclick={onrefresh} data-viewing-refresh>Refresh</button>
    {/if}
  </div>
  <p class="caption" data-viewing-caption>{caption}</p>
</div>

<style>
  /* The look the owner approved: the camera view over the grid tile, the line under both. The
     Settings column is 780 px at most, too narrow for the drawings side by side, so this is the only layout. */
  .example {
    display: grid;
    gap: var(--sw-4);
    padding: 12px 14px;
  }

  .drawings {
    display: grid;
    gap: var(--sw-4);
    justify-items: start;
  }

  figure {
    display: grid;
    gap: 6px;
    width: 100%;
    margin: 0;
  }

  .camera {
    max-width: 480px;
  }

  .tile {
    max-width: 360px;
  }

  figcaption {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  canvas {
    display: block;
    width: 100%;
    height: auto;
    border-radius: var(--sw-r-tile);
    /* The empty frame's colour (viewing-example.ts), until the picture is painted. */
    background: #1a1c20;
  }

  /* Each canvas keeps its picture's proportions (`style:aspect-ratio`): 16:9 for the art and most cameras. */

  .tile-frame {
    position: relative;
    border-radius: var(--sw-r-tile);
  }

  /* The grid tile's plain-motion outline (GridTile.svelte): just inside the edge, a thin line in the neutral
     motion colour with a dark halo on both sides. */
  .outline {
    position: absolute;
    inset: 0;
    border-radius: inherit;
    pointer-events: none;
    outline: var(--sw-tile-motion-line) solid var(--sw-tile-motion);
    outline-offset: calc(-1 * (var(--sw-tile-motion-line) + var(--sw-tile-activity-halo)));
    box-shadow: inset 0 0 0 calc(var(--sw-tile-motion-line) + 2 * var(--sw-tile-activity-halo)) var(--sw-box-halo);
  }

  /* And its chip, at the tile's top left, as the grid shows it. */
  .chip {
    position: absolute;
    top: 6px;
    left: 6px;
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    height: 20px;
    padding: 0 7px;
    border-radius: var(--sw-r-pill);
    color: var(--sw-tile-motion);
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    white-space: nowrap;
    background: var(--sw-glass);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
  }

  /* Which picture it is, in small words, with Refresh beside them. The line keeps its height while a picture is chosen. */
  .source {
    display: flex;
    align-items: baseline;
    gap: var(--sw-3);
    min-height: 1.5em;
    margin-top: calc(-1 * var(--sw-2));
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-3);
  }

  .said {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .link {
    flex: none;
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .link:disabled {
    color: var(--sw-text-3);
    cursor: default;
  }

  .caption {
    min-width: 0;
    margin: 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }
</style>
