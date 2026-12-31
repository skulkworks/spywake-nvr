<!--
  Search an area (area-search.ts): the outline on an open camera's picture, right on it at any zoom and fit, its corners
  while the buttons over the picture show, and the line that says what to do before there is one. It takes no presses:
  the camera screen hands those to `AreaDraw`, beside the picture's other gestures. A corner with the keyboard's focus
  moves with the arrows, as in the zone editor.
-->
<script lang="ts">
  import type { Point } from '../lib/sw/api';
  import { AREA_WORDS, moveCorner, toScreen, type PicturePlace } from './area-search';

  let { points, hint, raised, place, corners, touch, onchange }: {
    points: readonly Point[] | null;
    /** Nothing has been searched for yet: the line that says what to do. */
    hint: boolean;
    /** The timeline lies over the picture: the line is in the middle, clear of it. */
    raised: boolean;
    /** Where the picture is in this area. */
    place: PicturePlace;
    /** The corners show, and can have the keyboard's focus. */
    corners: boolean;
    touch: boolean;
    /** A corner moved with the keyboard. */
    onchange: (points: readonly Point[]) => void;
  } = $props();

  const drawn = $derived(points?.map((p) => toScreen(place, p)) ?? []);
  const probe = $derived(__SW_TEST_HOOKS__ ? { 'data-points': points?.map((p) => `${p.x},${p.y}`).join(' ') ?? '' } : {});

  function onkeydown(event: KeyboardEvent, index: number) {
    const size = event.shiftKey ? 0.05 : event.altKey ? 0.002 : 0.01;
    const step = { ArrowLeft: [-size, 0], ArrowRight: [size, 0], ArrowUp: [0, -size], ArrowDown: [0, size] }[event.key];
    if (!step || !points || event.metaKey || event.ctrlKey) return;
    // The arrows are the events list's and the timeline's elsewhere on the screen.
    event.preventDefault();
    event.stopPropagation();
    const next = moveCorner(points, index, { x: points[index].x + step[0], y: points[index].y + step[1] });
    if (next !== points) onchange(next);
  }
</script>

{#if points}
  <svg class="area" data-area-outline {...probe}>
    <polygon points={drawn.map((p) => `${p.x},${p.y}`).join(' ')} />
    {#if corners}
      {#each drawn as p, index (index)}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <circle cx={p.x} cy={p.y} r={touch ? 9 : 6} tabindex="0" role="button" aria-label="Corner {index + 1} of {drawn.length}. The arrow keys move it" onkeydown={(event) => onkeydown(event, index)} data-area-corner={index} />
      {/each}
    {/if}
  </svg>
{:else if hint}
  <p class="hint" class:raised role="status" data-area-hint>{AREA_WORDS.hint}</p>
{/if}

<style>
  .area {
    position: absolute;
    inset: 0;
    z-index: 1;
    width: 100%;
    height: 100%;
    pointer-events: none;
  }

  polygon {
    fill: none;
    stroke: var(--sw-accent);
    stroke-width: 1.5;
    stroke-linejoin: round;
  }

  circle {
    fill: #f2f1ee;
    stroke: #16181c;
    stroke-width: 2;
    outline: none;
  }

  circle:focus-visible {
    fill: var(--sw-accent);
  }

  .hint {
    position: absolute;
    bottom: calc(var(--sw-5) + var(--play-bar-lift, 0px));
    left: 50%;
    z-index: 2;
    max-width: calc(100% - 2 * var(--sw-5));
    width: max-content;
    margin: 0;
    padding: var(--sw-3) var(--sw-5);
    transform: translateX(-50%);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    text-align: center;
    pointer-events: none;
  }

  .hint.raised {
    bottom: auto;
    top: 50%;
    transform: translate(-50%, -50%);
  }
</style>
