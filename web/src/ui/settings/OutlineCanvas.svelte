<!--
  The drawing over a camera's still in the zones and masks editor. It draws the
  camera's other zones and masks faintly for reference, another device's outline dashed during a review, and the one
  being edited on top, with a handle on each point and a "+" at the middle of each edge.

  With a mouse, a pen or a finger (Pointer Events, so all three work the same way): press on the picture to add a
  point (and drag to place it), drag a point to move it, press a "+" to add a point there (and drag it), drag inside a
  closed outline to move all of it, and press the first point to close the outline. A drag that is interrupted (Esc,
  its pointer cancelled or its capture lost, the window losing the focus) goes back where it started; another
  pointer's events never touch it. With the keyboard: the picture takes the focus with a cross on it (arrows move the cross,
  Enter or Space adds a point there); a point moves with the arrows (Shift for bigger steps, Alt for smaller) and
  Delete or Backspace removes it, Enter on the first point closes the outline; Enter on a "+" adds a point there; the
  outline itself moves with the arrows. Every point stays inside the picture. Nothing here saves: the editor does.

  The drawing reaches `INSET` pixels past the picture on every side, so a handle on a point at the picture's edge is
  drawn whole and can be grabbed there too; a press out there counts as on the picture's edge.
-->
<script lang="ts">
  import { tick } from 'svelte';
  import type { Point, TrialDot } from '../../lib/sw/api';
  import { crossingMarks, insertAfter, inside, MAX_POINTS, midpoints, moveAll, movePoint, point } from './polygon';

  let {
    points = $bindable(),
    closed = $bindable(),
    selected = $bindable(),
    kind,
    others = [],
    theirs = null,
    saved = null,
    dots = [],
    moving = $bindable(false),
    locked = false,
    label,
  }: {
    points: Point[];
    closed: boolean;
    /** The point last pressed, focused or added: Remove Point removes it. */
    selected: number | null;
    kind: 'zone' | 'mask';
    /** The camera's other zones and masks, drawn faintly. */
    others?: readonly { readonly kind: 'zone' | 'mask'; readonly polygon: readonly Point[] }[];
    /** Another device's outline, dashed, while the person reviews a change made elsewhere. */
    theirs?: readonly Point[] | null;
    /** The outline as saved, dashed, while a change of it is tried on a day (`TryDay`). */
    saved?: readonly Point[] | null;
    /** Where that day's events were on the picture: filled when the outline has them, faint when not, a ring when it can't be told. */
    dots?: readonly TrialDot[];
    /** A point or the whole outline is being dragged. */
    moving?: boolean;
    /** While a review is open or a save is out: drawn, not editable. */
    locked?: boolean;
    /** What the picture is called for a screen reader. */
    label: string;
  } = $props();

  let width = $state(0);
  let height = $state(0);
  let svg: SVGSVGElement | undefined = $state();
  let area: HTMLDivElement | undefined = $state();
  /** The keyboard's cross, while the picture has the focus. */
  let cross = $state<Point>({ x: 0.5, y: 0.5 });
  let crossShown = $state(false);

  const crossing = $derived(closed ? new Set(crossingMarks(points)) : new Set<number>());
  const middles = $derived(points.length < MAX_POINTS ? midpoints(points, closed) : []);
  /** How far the drawing reaches past the picture, in pixels: a whole handle, at its largest (a finger's, focused). */
  const INSET = 14;
  /** The picture's size inside the drawing. */
  const across = $derived(Math.max(1, width - 2 * INSET));
  const down = $derived(Math.max(1, height - 2 * INSET));
  const px = (p: Point) => ({ x: INSET + p.x * across, y: INSET + p.y * down });
  const list = (ps: readonly Point[]) => ps.map((p) => `${INSET + p.x * across},${INSET + p.y * down}`).join(' ');
  const hatch = `outline-hatch-${Math.random().toString(36).slice(2)}`;
  /**
   * The points exactly as held, for the specs (a handle's place on screen is only as exact as a pixel): in the test
   * build only, like every other probe, so the shipped build has neither the attribute nor its name.
   */
  const probe = $derived(__SW_TEST_HOOKS__ ? { 'data-points': points.map((p) => `${p.x},${p.y}`).join(' ') } : {});

  /** How near a press has to be to a handle, by the pointer it comes from: a finger is less exact than a mouse. */
  const reach = (type: string) => (type === 'touch' ? 22 : type === 'pen' ? 14 : 10);
  /** How far a press may move and still count as a tap (closing on the first point). */
  const TAP = 5;

  type Drag =
    | { readonly what: 'point'; readonly index: number; readonly start: Point[]; readonly wasClosed: boolean; readonly from: { x: number; y: number }; moved: boolean; readonly closes: boolean }
    | { readonly what: 'all'; readonly start: Point[]; readonly wasClosed: boolean; readonly from: { x: number; y: number }; readonly grab: Point; moved: boolean };
  /** A drag also keeps its pointer and the selection from before it, which an interrupted drag puts back. */
  let drag: (Drag & { readonly pointer: number; readonly selectedBefore: number | null }) | null = null;

  /** The picture's box on the page: the drawing's, less its inset. */
  function picture() {
    const box = svg!.getBoundingClientRect();
    return { left: box.left + INSET, top: box.top + INSET, width: Math.max(1, box.width - 2 * INSET), height: Math.max(1, box.height - 2 * INSET) };
  }

  function at(event: PointerEvent): Point {
    const box = picture();
    return point((event.clientX - box.left) / box.width, (event.clientY - box.top) / box.height);
  }

  function nearest(candidates: readonly Point[], event: PointerEvent): number {
    const box = picture();
    let best = -1;
    let bestDistance = reach(event.pointerType);
    candidates.forEach((p, index) => {
      const distance = Math.hypot(p.x * box.width + box.left - event.clientX, p.y * box.height + box.top - event.clientY);
      if (distance <= bestDistance) {
        best = index;
        bestDistance = distance;
      }
    });
    return best;
  }

  function onpointerdown(event: PointerEvent) {
    if (locked || !svg || (event.pointerType === 'mouse' && event.button !== 0) || drag) return;
    const here = at(event);
    const from = { x: event.clientX, y: event.clientY };
    const start = [...points];
    const wasClosed = closed;
    const selectedBefore = selected;
    const vertex = nearest(points, event);
    const middle = vertex < 0 ? nearest(middles.map((m) => m.at), event) : -1;
    if (vertex >= 0) {
      selected = vertex;
      drag = { what: 'point', index: vertex, start, wasClosed, from, moved: false, closes: !closed && vertex === 0 && points.length >= 3, pointer: event.pointerId, selectedBefore };
    } else if (middle >= 0) {
      const index = middles[middle].after + 1;
      points = insertAfter(points, middles[middle].after, middles[middle].at);
      selected = index;
      drag = { what: 'point', index, start, wasClosed, from, moved: true, closes: false, pointer: event.pointerId, selectedBefore };
    } else if (closed && points.length >= 3 && inside(points, here)) {
      drag = { what: 'all', start, wasClosed, from, grab: here, moved: false, pointer: event.pointerId, selectedBefore };
    } else if (!closed && points.length < MAX_POINTS) {
      points = [...points, here];
      selected = points.length - 1;
      drag = { what: 'point', index: points.length - 1, start, wasClosed, from, moved: true, closes: false, pointer: event.pointerId, selectedBefore };
    } else {
      return;
    }
    moving = true;
    event.preventDefault();
    // The drag keeps its pointer when it leaves the picture; a pointer the browser doesn't track has none to keep.
    try {
      svg.setPointerCapture(event.pointerId);
    } catch {
      // Moves still arrive while the pointer is over the picture.
    }
  }

  function onpointermove(event: PointerEvent) {
    if (!drag || event.pointerId !== drag.pointer) return;
    if (Math.hypot(event.clientX - drag.from.x, event.clientY - drag.from.y) > TAP) drag.moved = true;
    if (!drag.moved) return;
    const here = at(event);
    if (drag.what === 'point') points = movePoint(points, drag.index, here);
    else points = moveAll(drag.start, here.x - drag.grab.x, here.y - drag.grab.y);
  }

  function onpointerup(event: PointerEvent) {
    if (!drag || event.pointerId !== drag.pointer) return;
    const ended = drag;
    drag = null;
    moving = false;
    if (ended.what === 'point' && ended.closes && !ended.moved) closed = true;
  }

  /**
   * The one way an interrupted drag ends: when `pointer` is the dragging one (a cancelled pointer, a lost capture, the
   * window losing the focus, Esc), the drawing and its selection go back to how they were before the drag and the capture is let go. Any
   * other pointer's interruption does nothing. Whether it put a drag back.
   */
  function rollback(pointer: number): boolean {
    if (!drag || drag.pointer !== pointer) return false;
    const ended = drag;
    drag = null;
    moving = false;
    points = ended.start;
    closed = ended.wasClosed;
    selected = ended.selectedBefore;
    try {
      if (svg?.hasPointerCapture(pointer)) svg.releasePointerCapture(pointer);
    } catch {
      // Not captured.
    }
    return true;
  }

  // Locked mid-drag (a save went out with what the drag had reached): the drag ends where it is, so what is shown is
  // what was sent.
  $effect(() => {
    if (!locked || !drag) return;
    const pointer = drag.pointer;
    drag = null;
    moving = false;
    try {
      svg?.releasePointerCapture(pointer);
    } catch {
      // Not captured.
    }
  });

  /** Arrow keys: a step of 1% of the picture, 5% with Shift, 0.2% with Alt. */
  function step(event: KeyboardEvent): { dx: number; dy: number } | null {
    const size = event.shiftKey ? 0.05 : event.altKey ? 0.002 : 0.01;
    switch (event.key) {
      case 'ArrowLeft': return { dx: -size, dy: 0 };
      case 'ArrowRight': return { dx: size, dy: 0 };
      case 'ArrowUp': return { dx: 0, dy: -size };
      case 'ArrowDown': return { dx: 0, dy: size };
      default: return null;
    }
  }

  async function focusPoint(index: number) {
    await tick();
    svg?.querySelector<SVGElement>(`[data-point="${index}"]`)?.focus();
  }

  /**
   * Removes a point; the one before it is selected and focused next, or the drawing itself when none is left, so the
   * focus never leaves the sheet (and Esc and the keyboard's drawing still work).
   */
  export function removePoint(index: number) {
    if (index < 0 || index >= points.length) return;
    points = points.filter((_, i) => i !== index);
    if (points.length === 0) closed = false;
    selected = points.length ? Math.max(0, index - 1) : null;
    if (selected !== null) void focusPoint(selected);
    else void tick().then(() => area?.focus());
  }

  /** Esc while dragging puts the drag back, wherever the focus is, and goes no further: the editor stays open. */
  function windowKey(event: KeyboardEvent) {
    if (event.key === 'Escape' && drag && rollback(drag.pointer)) {
      event.preventDefault();
      event.stopPropagation();
    }
  }
  /** A finger gets bigger handles. */
  const coarse = typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches;

  function pointKey(event: KeyboardEvent, index: number) {
    if (locked) return;
    const move = step(event);
    if (move) {
      event.preventDefault();
      points = movePoint(points, index, { x: points[index].x + move.dx, y: points[index].y + move.dy });
    } else if (event.key === 'Delete' || event.key === 'Backspace') {
      event.preventDefault();
      removePoint(index);
    } else if ((event.key === 'Enter' || event.key === ' ') && !closed && index === 0 && points.length >= 3) {
      event.preventDefault();
      closed = true;
    }
  }

  function middleKey(event: KeyboardEvent, middle: { readonly after: number; readonly at: Point }) {
    if (locked || (event.key !== 'Enter' && event.key !== ' ')) return;
    event.preventDefault();
    points = insertAfter(points, middle.after, middle.at);
    selected = middle.after + 1;
    void focusPoint(middle.after + 1);
  }

  function outlineKey(event: KeyboardEvent) {
    if (locked) return;
    const move = step(event);
    if (!move) return;
    event.preventDefault();
    points = moveAll(points, move.dx, move.dy);
  }

  function pictureKey(event: KeyboardEvent) {
    if (event.target !== event.currentTarget || locked) return;
    const move = step(event);
    if (move) {
      event.preventDefault();
      cross = point(cross.x + move.dx, cross.y + move.dy);
    } else if ((event.key === 'Enter' || event.key === ' ') && !closed && points.length < MAX_POINTS) {
      event.preventDefault();
      points = [...points, cross];
      selected = points.length - 1;
    }
  }

  const pointName = (index: number) => {
    const p = points[index];
    return `Point ${index + 1} of ${points.length}, ${Math.round(p.x * 100)}% across, ${Math.round(p.y * 100)}% down`
      + (!closed && index === 0 && points.length >= 3 ? '. Enter closes the outline' : '');
  };
</script>

<svelte:window onkeydowncapture={windowKey} onblur={() => { if (drag) rollback(drag.pointer); }} />

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div class="canvas" class:locked bind:this={area} bind:clientWidth={width} bind:clientHeight={height} data-outline-canvas {...probe}
  role="application" aria-roledescription="drawing" aria-label={label} tabindex={locked ? -1 : 0} onkeydown={pictureKey}
  onfocus={(event) => { if (event.target === event.currentTarget) crossShown = true; }}
  onblur={() => { crossShown = false; }}>
  <svg bind:this={svg} viewBox="0 0 {width || 1} {height || 1}" {onpointerdown} {onpointermove} {onpointerup}
    onpointercancel={(event) => rollback(event.pointerId)} onlostpointercapture={(event) => rollback(event.pointerId)}
    role="presentation">
    <defs>
      <pattern id={hatch} width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
        <rect width="4" height="10" fill="rgba(214, 69, 69, 0.45)" />
      </pattern>
      <pattern id="{hatch}-strong" width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
        <rect width="10" height="10" fill="rgba(214, 69, 69, 0.3)" />
        <rect width="4" height="10" fill="rgba(214, 69, 69, 0.85)" />
      </pattern>
      <pattern id="{hatch}-faint" width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
        <rect width="3" height="10" fill="rgba(214, 69, 69, 0.18)" />
      </pattern>
    </defs>

    {#each others as other, index (index)}
      <polygon class="other" points={list(other.polygon)} fill={other.kind === 'mask' ? `url(#${hatch}-faint)` : 'rgba(242, 241, 238, 0.06)'}
        stroke={other.kind === 'mask' ? 'rgba(214, 69, 69, 0.5)' : 'rgba(242, 241, 238, 0.45)'} data-other-outline />
    {/each}

    {#if theirs}
      <polygon class="theirs" points={list(theirs)} data-theirs-outline />
    {/if}

    {#if saved && saved.length >= 3}
      <polygon class="saved" points={list(saved)} data-saved-outline />
    {/if}

    {#if closed && points.length >= 3}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <polygon class="body {kind}" points={list(points)} fill={kind === 'mask' ? `url(#${hatch})` : 'rgba(255, 116, 0, 0.22)'}
        style:--strong={kind === 'mask' ? `url(#${hatch}-strong)` : 'rgba(255, 116, 0, 0.5)'}
        tabindex={locked ? -1 : 0} role="button" aria-label="The whole outline: the arrow keys move it" onkeydown={outlineKey} data-outline-body />
      {#each points as _, index (index)}
        {@const a = px(points[index])}
        {@const b = px(points[(index + 1) % points.length])}
        <line class="edge {kind}" class:crossing={crossing.has(index)} x1={a.x} y1={a.y} x2={b.x} y2={b.y} data-edge={index} />
      {/each}
    {:else if points.length}
      <polyline class="edge {kind} open" points={list(points)} fill="none" />
      {#if points.length >= 3}
        {@const a = px(points[points.length - 1])}
        {@const b = px(points[0])}
        <line class="closing" x1={a.x} y1={a.y} x2={b.x} y2={b.y} />
      {/if}
    {/if}

    <!-- Under the handles, and never in the way of a press. -->
    {#each dots as dot, index (index)}
      {@const c = px(dot)}
      <circle class="dot {kind}" class:held={dot.held === true} class:unsure={dot.held === null || dot.held === undefined} cx={c.x} cy={c.y} r={dot.held === false ? 4 : 5}
        data-dot={dot.held === true ? 'held' : dot.held === false ? 'free' : 'unsure'} />
    {/each}

    {#if !locked}
      {#each middles as middle (middle.after)}
        {@const c = px(middle.at)}
        <g class="middle" transform="translate({c.x} {c.y})" tabindex="0" role="button"
          aria-label="Add a point between point {middle.after + 1} and point {(middle.after + 1) % points.length + 1}"
          onkeydown={(event) => middleKey(event, middle)} data-middle={middle.after}>
          <circle r="7" />
          <path d="M -3.5 0 H 3.5 M 0 -3.5 V 3.5" />
        </g>
      {/each}
    {/if}

    {#each points as _, index (index)}
      {@const c = px(points[index])}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <circle class="point" class:selected={selected === index} class:first={!closed && index === 0 && points.length >= 3}
        cx={c.x} cy={c.y} r={(coarse ? 9 : 6) + (selected === index ? 1 : 0)} tabindex={locked ? -1 : 0} role="button" aria-label={pointName(index)}
        onfocus={() => { selected = index; }} onkeydown={(event) => pointKey(event, index)} data-point={index} />
    {/each}

    {#if crossShown && !locked}
      {@const c = px(cross)}
      <g class="cross" transform="translate({c.x} {c.y})" data-cross>
        <path d="M -12 0 H -4 M 4 0 H 12 M 0 -12 V -4 M 0 4 V 12" />
      </g>
    {/if}
  </svg>
</div>

<style>
  .canvas {
    position: absolute;
    /* INSET past the picture on every side. */
    inset: -14px;
    border-radius: var(--sw-r-control);
    touch-action: none;
  }

  .canvas:focus-visible {
    background: var(--sw-lift);
  }

  svg {
    display: block;
    width: 100%;
    height: 100%;
    cursor: crosshair;
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
  }

  .locked svg {
    cursor: default;
  }

  .other {
    stroke-width: 1.5;
    pointer-events: none;
  }

  .theirs {
    fill: rgba(63, 169, 164, 0.14);
    stroke: #3fa9a4;
    stroke-width: 2.5;
    stroke-dasharray: 7 5;
    pointer-events: none;
  }

  .saved {
    fill: none;
    stroke: rgba(242, 241, 238, 0.75);
    stroke-width: 2;
    stroke-dasharray: 7 5;
    pointer-events: none;
  }

  .dot {
    fill: rgba(242, 241, 238, 0.55);
    stroke: rgba(0, 0, 0, 0.55);
    stroke-width: 1.5;
    pointer-events: none;
  }

  .dot.held {
    fill: var(--sw-accent);
  }

  .dot.held.mask {
    fill: #d64545;
  }

  .dot.unsure {
    fill: rgba(0, 0, 0, 0.35);
    stroke: #f2f1ee;
    stroke-width: 2;
  }

  .body {
    cursor: move;
  }

  .canvas:not(.locked) .body:is(:hover, :focus-visible) {
    fill: var(--strong);
  }

  .edge {
    stroke-width: 2.5;
    pointer-events: none;
  }

  .edge.zone {
    stroke: var(--sw-accent);
  }

  .edge.mask {
    stroke: #d64545;
  }

  .edge.crossing {
    stroke: #ffd23f;
    stroke-width: 4;
    stroke-dasharray: 6 4;
  }

  .closing {
    stroke: rgba(242, 241, 238, 0.7);
    stroke-width: 1.5;
    stroke-dasharray: 4 4;
    pointer-events: none;
  }

  .point {
    fill: #f2f1ee;
    stroke: #16181c;
    stroke-width: 2;
    cursor: grab;
  }

  .point.first {
    stroke: var(--sw-accent);
    stroke-width: 3;
  }

  .point.selected {
    fill: var(--sw-accent);
  }

  .canvas:not(.locked) .point:is(:hover, :focus-visible) {
    transform-box: fill-box;
    transform-origin: center;
    scale: 1.5;
  }

  .middle {
    cursor: copy;
  }

  .middle circle {
    fill: rgba(22, 24, 28, 0.6);
    stroke: rgba(242, 241, 238, 0.85);
    stroke-width: 1.5;
  }

  .middle path {
    stroke: #f2f1ee;
    stroke-width: 1.5;
  }

  .middle:is(:hover, :focus-visible) circle {
    fill: #f2f1ee;
    stroke: #16181c;
  }

  .middle:is(:hover, :focus-visible) path {
    stroke: #16181c;
  }

  .cross path {
    stroke: var(--sw-accent);
    stroke-width: 2;
    pointer-events: none;
  }
</style>
