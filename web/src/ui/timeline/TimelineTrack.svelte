<!--
  The timeline track, drawn on a canvas from the timeline model ("Anatomy"): the head with the
  playhead knob, the well with footage, gaps, days still loading, midnights and the future, and the ticks under it.

  It draws only when something changed. Any input other than time redraws at once; while the view or now moves, it
  redraws only when its picture would move by half a device pixel or more. The loading hatch animates only while a
  day still loading is on the track, never under prefers-reduced-motion, and nothing is drawn in a hidden tab.

  The parent prepares coverage once per change of data (prepareCoverageHistory) and passes it in with the time of
  now; the track takes from it only what its view shows, so a live draw costs the same with a day or a fortnight
  loaded. The same history serves the gestures, the card and the transport.

  It handles no pointer, touch, wheel or key input itself: a parent that wants gestures wraps it in GestureTrack.svelte,
  which also tells it how to draw the knob and where a hovering mouse is: a hairline across the
  well, drawn by the same rule (again only when it moves by half a device pixel, and erased when it goes) by painting
  the scene it already has again, without building it. The preview card is PreviewTrack.svelte's; no marks yet.
-->
<script lang="ts">
  import { coverageInRange, type CoverageHistory, type PreparedCoverage } from './coverage';
  import type { PlainMotionSetting, TimelineEvent, TrackItemsLayout } from './events';
  import type { PointerKind } from './sizes';
  import { localDaySpan } from './days';
  import { timeFormat, type TimeFormat } from '../time-format';
  import { localDayKeyOf } from './timezone';
  import type { TimelineView } from './view';
  import {
    HATCH_SPEED_PX_PER_S,
    paintTrack,
    paintTrackOverlay,
    paintTrackPulseStrip,
    paintTrackStatic,
  } from './track-paint';
  import { backingStoreSize } from './track-pixels';
  import {
    hatchPhasePx,
    hatchRedrawDue,
    hoverRedrawDue,
    PULSE_STEADY_ALPHA,
    pulseAlphaAt,
    pulseRedrawDue,
    redrawDue,
    type DrawnTime,
    type TrackDrawKind,
  } from './track-redraw';
  import {
    buildTrackScene,
    describeTrack,
    sceneHasVisibleActive,
    sceneHasVisibleLoading,
    sceneWithHover,
    type KnobState,
    type TrackScene,
  } from './track-scene';
  import { readTrackTokens, type TrackTokens } from './track-tokens';

  const EMPTY_LAYOUT: TrackItemsLayout = { items: [], motionTicks: [] };

  interface Props {
    /** The view to show. It is drawn at the track's own width, which `width` reports back. */
    view: TimelineView;
    /**
     * Coverage from prepareCoverageHistory, with the loaded days and the recorder's time zone it was prepared for.
     * Prepare it again when the data changes, not when now moves: a new one redraws the track.
     */
    coverage: CoverageHistory;
    nowUs: number;
    pointer: PointerKind;
    live: boolean;
    /** How the playhead knob is drawn: grown while a gesture presses the track, again while it snaps. */
    knob?: KnobState;
    /** x of a hovering mouse in CSS pixels from the track's left edge, for the hover hairline; null for none. */
    hoverX?: number | null;
    /** Event marks, cluster pills and plain motion ticks to draw on the track. */
    events: readonly TimelineEvent[];
    /** Selected event ID, drawn with an orange bracket in the 16 px head and highlighted mark. */
    selectedEventId: string | null;
    /** Plain motion setting: `'listed'` widens motion tick hit zones; `'faint'` (default) keeps them tight. */
    plainMotion: PlainMotionSetting;
    /** Accessible name of the track. */
    label?: string;
    /** The track's width in CSS pixels, once measured. */
    width?: number;
    /**
     * Called after every draw with how long it took, in milliseconds, and what it did: built the scene and painted it,
     * painted the scene it had again with only hover or hatch moved, or updated only the pulsing active edge.
     */
    ondraw?: (ms: number, kind: TrackDrawKind) => void;
  }

  let {
    view,
    coverage,
    nowUs,
    pointer,
    live,
    knob = 'rest',
    hoverX = null,
    events,
    selectedEventId,
    plainMotion,
    label = 'Timeline',
    width = $bindable(0),
    ondraw,
  }: Props = $props();

  const descriptionId = $props.id();
  let description = $state('');

  let root: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let ctx: CanvasRenderingContext2D | null = null;

  // Measured size: CSS pixels and the backing store in device pixels.
  let cssWidth = 0;
  let cssHeight = 0;
  let dpr = 1;

  let tokens: TrackTokens | null = null;
  let tokensFor: PointerKind | null = null;
  let reducedMotion = false;

  // What the picture on the canvas was drawn from.
  interface Drawn {
    time: DrawnTime;
    coverage: CoverageHistory;
    events: readonly TimelineEvent[];
    selectedEventId: string | null;
    plainMotion: PlainMotionSetting;
    live: boolean;
    knob: KnobState;
    hoverX: number | null;
    timeFormat: TimeFormat;
    tokens: TrackTokens;
    backingWidth: number;
    backingHeight: number;
  }
  let drawn: Drawn | null = null;
  let scene: TrackScene | null = null;
  let currentLayout = $state.raw<TrackItemsLayout>(EMPTY_LAYOUT);
  let drawnPhase = 0;
  let drawnPulseAlpha: number | null = null;
  /** Offscreen static layer allocated lazily only when an active event is visible, so pulse ticks repaint only the edge strip. */
  let baseCanvas: HTMLCanvasElement | null = null;
  let baseCtx: CanvasRenderingContext2D | null = null;
  let baseReady = false;

  let frame = 0;
  let describedAt = -Infinity;
  let describeTimer: ReturnType<typeof setTimeout> | undefined;
  let pendingDescription = '';

  function viewAtWidth(): TimelineView {
    return view.widthPx === cssWidth ? view : { ...view, widthPx: cssWidth };
  }

  /** Coverage at now for what the view shows, the playhead included. */
  function coverageForView(v: TimelineView): PreparedCoverage {
    return coverageInRange(coverage, nowUs, Math.min(v.startUs, v.playheadUs), Math.max(v.endUs, v.playheadUs));
  }

  function currentTime(v: TimelineView): DrawnTime {
    return { startUs: v.startUs, spanUs: v.spanUs, widthPx: v.widthPx, playheadUs: v.playheadUs, nowUs };
  }

  /** The hover hairline's place, or null when there is none or it is off the track (it would draw nothing). */
  function shownHoverX(): number | null {
    return hoverX !== null && hoverX >= 0 && hoverX <= cssWidth ? hoverX : null;
  }

  function stale(t: TrackTokens, time: DrawnTime): boolean {
    const d = drawn;
    return (
      d === null ||
      d.coverage !== coverage ||
      d.events !== events ||
      d.selectedEventId !== selectedEventId ||
      d.plainMotion !== plainMotion ||
      d.live !== live ||
      d.knob !== knob ||
      d.timeFormat !== timeFormat() ||
      d.tokens !== t ||
      d.backingWidth !== canvas.width ||
      d.backingHeight !== canvas.height ||
      redrawDue(d.time, time, dpr)
    );
  }

  function isPulseAnimating(s: TrackScene | null, t: TrackTokens | null): boolean {
    return !reducedMotion && !!t && t.motion.pulseMs > 0 && !!s && sceneHasVisibleActive(s);
  }

  function releaseBaseCanvas(): void {
    if (baseCanvas) {
      baseCanvas.width = 0;
      baseCanvas.height = 0;
    }
    baseCanvas = null;
    baseCtx = null;
    baseReady = false;
  }

  function ensureBaseCanvas(): CanvasRenderingContext2D | null {
    if (!baseCanvas) baseCanvas = document.createElement('canvas');
    if (baseCanvas.width !== canvas.width || baseCanvas.height !== canvas.height) {
      baseCanvas.width = canvas.width;
      baseCanvas.height = canvas.height;
    }
    if (!baseCtx) baseCtx = baseCanvas.getContext('2d');
    return baseCtx;
  }

  function pulseAlpha(t: TrackTokens): number {
    if (reducedMotion || t.motion.pulseMs <= 0) return PULSE_STEADY_ALPHA;
    return pulseAlphaAt(performance.now(), t.motion.pulseMs);
  }

  function paint(phase: number, alpha: number): void {
    if (!ctx || !scene || !tokens) return;
    const target = { ctx, width: canvas.width, height: canvas.height, dpr };
    if (isPulseAnimating(scene, tokens)) {
      const bctx = ensureBaseCanvas();
      if (bctx && baseCanvas) {
        paintTrackStatic({ ctx: bctx, width: canvas.width, height: canvas.height, dpr }, scene, tokens, phase);
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.clearRect(0, 0, canvas.width, canvas.height);
        ctx.drawImage(baseCanvas, 0, 0);
        paintTrackOverlay(target, scene, tokens, alpha);
        baseReady = true;
        drawnPhase = phase;
        drawnPulseAlpha = alpha;
        return;
      }
    }
    releaseBaseCanvas();
    drawnPulseAlpha = null;
    paintTrack(target, scene, tokens, phase, alpha);
    drawnPhase = phase;
  }

  function hatchPhase(): number {
    return reducedMotion || !tokens ? 0 : hatchPhasePx(performance.now(), HATCH_SPEED_PX_PER_S, tokens.sizes.hatch);
  }

  /** Builds the scene and paints it, whatever was drawn before. Returns how long it took in milliseconds. */
  function drawAll(t: TrackTokens): number {
    const began = performance.now();
    const v = viewAtWidth();
    const p = coverageForView(v);
    const { loadedDays, timeZone } = coverage;
    const hx = shownHoverX();
    scene = buildTrackScene({
      view: v,
      prepared: p,
      loadedDays,
      timeZone,
      live,
      knob,
      hoverX: hx,
      events,
      pointer,
      selectedEventId,
      plainMotion,
      sizes: t.sizes,
    });
    currentLayout = { items: scene.items, motionTicks: scene.motionTicks };
    paint(hatchPhase(), pulseAlpha(t));
    const day = localDaySpan(localDayKeyOf(nowUs, timeZone), timeZone);
    drawn = {
      time: { ...currentTime(v), nowDay: { startUs: day.startUs, endUs: day.endUs }, nowGapStartUs: scene.nowGapStartUs },
      coverage,
      events,
      selectedEventId,
      plainMotion,
      live,
      knob,
      hoverX: hx,
      timeFormat: timeFormat(),
      tokens: t,
      backingWidth: canvas.width,
      backingHeight: canvas.height,
    };
    describe(describeTrack(v, p, timeZone, live));
    return performance.now() - began;
  }

  /** Updates the screen reader text at most once a second, keeping the newest. */
  function describe(text: string): void {
    pendingDescription = text;
    if (text === description || describeTimer !== undefined) return;
    const wait = describedAt + 1_000 - performance.now();
    if (wait <= 0) {
      description = text;
      describedAt = performance.now();
      return;
    }
    describeTimer = setTimeout(() => {
      describeTimer = undefined;
      description = pendingDescription;
      describedAt = performance.now();
    }, wait);
  }

  function ensureTokens(): TrackTokens | null {
    if (tokens === null || tokensFor !== pointer) {
      const style = getComputedStyle(root);
      tokens = readTrackTokens((name) => style.getPropertyValue(name));
      tokensFor = pointer;
    }
    return tokens;
  }

  /** Draws if anything changed; keeps the hatch or active pulse going while visible. */
  function update(): void {
    if (!ctx || cssWidth <= 0 || cssHeight <= 0 || document.visibilityState === 'hidden') return;
    const t = ensureTokens();
    if (!t) return;
    const v = viewAtWidth();
    if (stale(t, currentTime(v))) {
      // Drawn first, reported after: `ondraw?.(drawAll(t))` would skip the drawing itself when no one listens.
      const ms = drawAll(t);
      ondraw?.(ms, 'scene');
    } else if (scene && drawn) {
      // Only hover, the loading hatch or an active event's pulse moved: the scene stands, with no coverage query,
      // no scene build and no new description for the screen reader.
      const hx = shownHoverX();
      const hoverDue = hoverRedrawDue(drawn.hoverX, hx, dpr);
      const hatchAnimating = !reducedMotion && sceneHasVisibleLoading(scene);
      const phase = hatchAnimating ? hatchPhase() : drawnPhase;
      const hatchDue = hatchAnimating && hatchRedrawDue(drawnPhase, phase, t.sizes.hatch, dpr);
      const pulseAnimating = !reducedMotion && t.motion.pulseMs > 0 && sceneHasVisibleActive(scene);
      const nextAlpha = pulseAnimating ? pulseAlpha(t) : PULSE_STEADY_ALPHA;
      const pulseDue = pulseAnimating && pulseRedrawDue(drawnPulseAlpha, nextAlpha);
      if (hoverDue || hatchDue) {
        const began = performance.now();
        const prevHovered = scene.hoveredItemIndex;
        if (hoverDue) {
          scene = sceneWithHover(scene, hx);
          drawn = { ...drawn, hoverX: hx };
        }
        if (!hatchDue && pulseAnimating && baseReady && baseCanvas && scene.hoveredItemIndex === prevHovered) {
          // Hover hairline moved without changing any mark's hovered state: blit the cached static base directly.
          ctx.setTransform(1, 0, 0, 1, 0, 0);
          ctx.clearRect(0, 0, canvas.width, canvas.height);
          ctx.drawImage(baseCanvas, 0, 0);
          paintTrackOverlay({ ctx, width: canvas.width, height: canvas.height, dpr }, scene, t, nextAlpha);
          drawnPulseAlpha = nextAlpha;
        } else {
          paint(hatchDue ? phase : drawnPhase, nextAlpha);
        }
        ondraw?.(performance.now() - began, 'repaint');
      } else if (pulseDue && baseReady && baseCanvas) {
        const began = performance.now();
        paintTrackPulseStrip({ ctx, width: canvas.width, height: canvas.height, dpr }, baseCanvas, scene, t, nextAlpha);
        drawnPulseAlpha = nextAlpha;
        ondraw?.(performance.now() - began, 'pulse');
      }
    }
    if (
      scene &&
      !reducedMotion &&
      (sceneHasVisibleLoading(scene) || (t.motion.pulseMs > 0 && sceneHasVisibleActive(scene)))
    ) {
      schedule();
    }
  }

  function schedule(): void {
    if (frame !== 0 || typeof requestAnimationFrame === 'undefined') return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      update();
    });
  }

  /**
   * Draws everything again now, whatever changed, and returns how long it took in milliseconds. The tokens are read
   * again (a theme or size change the track could not see takes effect), and coverage for the view is taken from the
   * history again, as on every draw while live.
   */
  export function redrawNow(): number {
    tokens = null;
    const t = ensureTokens();
    if (!ctx || !t || cssWidth <= 0) return 0;
    const ms = drawAll(t);
    ondraw?.(ms, 'scene');
    return ms;
  }

  /** Event marks, cluster pills and motion ticks with hit zones from the last built scene. */
  export function getLayout(): TrackItemsLayout {
    return currentLayout;
  }

  // Any input changing asks for a frame; the frame decides whether the picture is out of date.
  $effect(() => {
    void [view, coverage, nowUs, pointer, live, knob, hoverX, events, selectedEventId, plainMotion, timeFormat()];
    schedule();
  });

  function measure(css: { width: number; height: number }, device?: { width: number; height: number }): void {
    const ratio = window.devicePixelRatio || 1;
    const size = backingStoreSize(css.width, css.height, ratio, device);
    cssWidth = css.width;
    cssHeight = css.height;
    dpr = css.width > 0 ? size.width / css.width : ratio;
    if (canvas.width !== size.width || canvas.height !== size.height) {
      // Setting either size clears the backing store, so whatever was drawn before is gone.
      canvas.width = size.width;
      canvas.height = size.height;
      drawn = null;
      baseReady = false;
      drawnPulseAlpha = null;
    }
    if (width !== css.width) width = css.width;
    // Draw straight away: a resized backing store is blank, and a resize observer runs before the page is painted.
    if (frame !== 0) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    update();
  }

  $effect(() => {
    ctx = canvas.getContext('2d');
    const motion = matchMedia('(prefers-reduced-motion: reduce)');
    reducedMotion = motion.matches;
    const onMotion = () => {
      reducedMotion = motion.matches;
      tokens = null;
      drawn = null;
      releaseBaseCanvas();
      drawnPulseAlpha = null;
      schedule();
    };
    motion.addEventListener('change', onMotion);

    const onVisibility = () => {
      if (document.visibilityState === 'visible') schedule();
    };
    document.addEventListener('visibilitychange', onVisibility);

    let device: { width: number; height: number } | undefined;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      const box = entry.contentBoxSize?.[0];
      const dev = entry.devicePixelContentBoxSize?.[0];
      device = dev ? { width: dev.inlineSize, height: dev.blockSize } : undefined;
      measure(box ? { width: box.inlineSize, height: box.blockSize } : entry.contentRect, device);
    });
    try {
      observer.observe(canvas, { box: 'device-pixel-content-box' });
    } catch {
      observer.observe(canvas);
    }

    // Without the device-pixel box, a change of pixel ratio alone (another screen, page zoom) resizes nothing. The
    // CSS size is read as the fraction it is (clientWidth would round it).
    let ratioQuery: MediaQueryList | null = null;
    const onRatio = () => {
      watchRatio();
      if (!device) {
        const rect = canvas.getBoundingClientRect();
        measure({ width: rect.width, height: rect.height });
      }
    };
    const watchRatio = () => {
      ratioQuery?.removeEventListener('change', onRatio);
      ratioQuery = matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
      ratioQuery.addEventListener('change', onRatio);
    };
    watchRatio();

    return () => {
      observer.disconnect();
      motion.removeEventListener('change', onMotion);
      ratioQuery?.removeEventListener('change', onRatio);
      document.removeEventListener('visibilitychange', onVisibility);
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = 0;
      clearTimeout(describeTimer);
      describeTimer = undefined;
      ctx = null;
      releaseBaseCanvas();
    };
  });
</script>

<div class="sw-track" data-pointer={pointer} bind:this={root}>
  <div class="sw-track-picture" role="img" aria-label={label} aria-describedby={descriptionId}>
    <canvas bind:this={canvas} aria-hidden="true"></canvas>
  </div>
  <p id={descriptionId} class="sw-track-text">{description}</p>
</div>

<style>
  .sw-track {
    position: relative;
    height: var(--sw-track-hit);
    min-width: 0;
  }

  .sw-track-picture {
    height: 100%;
  }

  canvas {
    display: block;
    width: 100%;
    height: 100%;
  }

  .sw-track-text {
    position: absolute;
    width: 1px;
    height: 1px;
    margin: -1px;
    padding: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
