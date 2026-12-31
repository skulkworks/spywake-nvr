<!--
  The timeline track with gestures ("Dragging: preview card, jump on release"): a
  TimelineTrack wrapped in the band that answers to a mouse, a pen, a finger, a trackpad and a wheel. A parent that
  wants gestures uses this; one that does not (the all-cameras timeline's rows) uses TimelineTrack alone.

  What happens is decided by the state machine in track-gestures.ts; this component only feeds it the browser's events,
  animation frames and one timer, and passes on what it decides:

  - `view` is the parent's, bound: the parent owns it and may set it (the zoom slider, the transport and the keys will);
    while `busy` the gesture is changing it, and a parent that follows now while live should leave it alone. A view the
    parent puts in place during a gesture (another camera, a key) ends the gesture with nothing committed, and the
    parent's view stands; a change of width alone is a resize, and the gesture carries on at the new width. `cancel()`
    takes a gesture away as the window losing focus does.
  - `onscrub` gets the time under the playhead and whether it is snapped, continuously while a drag, a glide or a wheel
    pan is under way, and null when that ends.
  - At the end of a gesture exactly one `oncommit` with the time, or one `onlive`; a gesture taken away (a cancelled
    pointer, lost capture, the window losing focus, the tab hidden) puts the view back and calls neither. Nothing here
    seeks: a commit is reported, and the parent decides what to do with it.

  Touch: a horizontal drag scrubs; a vertical swipe that starts here scrolls the page (touch-action: pan-y, so the
  browser takes it and cancels the pointer, which reports nothing); a pinch zooms the track and never the page. The
  wheel never scrolls or zooms the page while it is over the track. Listeners on the window and the document, the
  animation frame and the timer exist only while a gesture or a hover needs them, and go with the component.

  Hover: a mouse over the track with no button held and no gesture under way is reported to `onhover`
  with its x on the track and the time under it (again when the view moves that time), and the track draws a hairline
  there; null when it leaves, any button is pressed, a gesture starts, the window loses focus or the component goes. A pen or
  a finger never hovers.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import TimelineTrack from './TimelineTrack.svelte';
  import type { CoverageHistory } from './coverage';
  import {
    hitTestTrackLayout,
    type ClusterPill,
    type PlainMotionSetting,
    type TimelineEvent,
    type TrackItemsLayout,
  } from './events';
  import type { PointerKind } from './sizes';
  import type { TrackDrawKind } from './track-redraw';
  import {
    TrackGestures,
    type GestureContext,
    type GesturePointer,
    type GestureStep,
    type HoverPoint,
    type KnobState,
  } from './track-gestures';
  import type { TimelineView } from './view';

  const EMPTY_LAYOUT: TrackItemsLayout = { items: [], motionTicks: [] };

  interface Props {
    /** The view to show, owned by the parent; gestures write it back. */
    view: TimelineView;
    coverage: CoverageHistory;
    nowUs: number;
    pointer: PointerKind;
    live: boolean;
    /** Events drawn on the track as marks, cluster pills and motion ticks. */
    events: readonly TimelineEvent[];
    /** Selected event ID (drawn with a bracket in the head and highlighted mark). */
    selectedEventId: string | null;
    /** Plain motion setting: `'listed'` widens motion tick hit zones; `'faint'` (default) keeps them tight. */
    plainMotion: PlainMotionSetting;
    label?: string;
    width?: number;
    /** True while a press, drag, glide, pinch or wheel pan is under way. */
    busy?: boolean;
    ondraw?: (ms: number, kind: TrackDrawKind) => void;
    onscrub?: (scrub: { timeUs: number; snapped: boolean; event?: TimelineEvent } | null) => void;
    /** `tap`: a click beside the events ended it, not a drag. */
    oncommit?: (timeUs: number, detail?: { readonly event?: TimelineEvent; readonly tap?: boolean }) => void;
    onlive?: (detail?: { readonly tap?: boolean }) => void;
    /** The gesture was taken away, with the view as when it began and nothing committed. */
    oncancel?: () => void;
    /** A tap or click picked an event mark or plain motion tick. */
    onpick?: (event: TimelineEvent) => void;
    /** A tap or click hit a cluster pill, with the view that separates its marks. */
    oncluster?: (hit: { cluster: ClusterPill; view: TimelineView }) => void;
    /** A hovering mouse's x on the track and the time under it, or null when the hover ends. */
    onhover?: (hover: HoverPoint | null) => void;
  }

  let {
    view = $bindable(),
    coverage,
    nowUs,
    pointer,
    live,
    events,
    selectedEventId,
    plainMotion,
    label,
    width = $bindable(0),
    busy = $bindable(false),
    ondraw,
    onscrub,
    oncommit,
    onlive,
    oncancel,
    onpick,
    oncluster,
    onhover,
  }: Props = $props();

  const machine = new TrackGestures();
  let knob = $state<KnobState>('rest');
  let scrubbing = $state(false);
  let hover = $state.raw<HoverPoint | null>(null);
  let root: HTMLDivElement;
  let track: ReturnType<typeof TimelineTrack> | undefined = $state();

  let reducedMotion = false;
  let frame = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let timerDue: number | null = null;
  let watching = false;
  /** A mouse or pen that has had another button pressed or let go during this press (see onLostCapture). */
  let chorded: number | null = null;

  /** The view as the component last left it during a gesture, to tell a view the parent put in place from its own. */
  let wrote: TimelineView | null = null;

  /** Takes away any gesture under way, as the window losing focus does: the view goes back and nothing is committed. */
  export function cancel(): void {
    takeAll();
  }

  /** Draws the track again now; see TimelineTrack.redrawNow. */
  export function redrawNow(): number {
    return track?.redrawNow() ?? 0;
  }

  /** Event marks, cluster pills and motion ticks with hit zones from the scene TimelineTrack last built. */
  export function getLayout(): TrackItemsLayout {
    return track?.getLayout() ?? EMPTY_LAYOUT;
  }

  function ctx(): GestureContext {
    const w = width > 0 ? width : view.widthPx;
    return {
      view: view.widthPx === w ? view : { ...view, widthPx: w },
      nowUs,
      coverage,
      reducedMotion,
      live,
      events,
      pointer,
      plainMotion,
      layout: track?.getLayout(),
    };
  }

  const overEvent = $derived.by(() => {
    if (!hover || busy || events.length === 0) return false;
    const layout = track?.getLayout();
    return layout ? hitTestTrackLayout(layout, hover.x) !== null : false;
  });

  /** The same times, whatever the width: a view that differs from another only in width is the same view resized. */
  function sameTimes(a: TimelineView, b: TimelineView): boolean {
    return a.model === b.model && a.playheadUs === b.playheadUs && a.spanUs === b.spanUs && a.startUs === b.startUs && a.endUs === b.endUs;
  }

  /** Ends a gesture whose view the parent has replaced, before anything else can write over the parent's. */
  function yieldToParent(): void {
    if (machine.busy && wrote !== null && !sameTimes(view, wrote)) apply(machine.abandon(ctx()));
  }

  /** Feeds the machine one input, after checking the view is still the gesture's. */
  function feed(input: (c: GestureContext) => GestureStep): void {
    yieldToParent();
    apply(input(ctx()));
  }

  function apply(step: GestureStep): void {
    if (step.view) view = step.view;
    if (!machine.busy) wrote = null;
    else if (step.view) wrote = step.view;
    else if (wrote === null) wrote = { ...view };
    for (const r of step.reports) {
      if (r.kind === 'scrub') onscrub?.(r.event ? { timeUs: r.timeUs, snapped: r.snapped, event: r.event } : { timeUs: r.timeUs, snapped: r.snapped });
      else if (r.kind === 'scrub-end') onscrub?.(null);
      else if (r.kind === 'commit') {
        if (r.event || r.tap) oncommit?.(r.timeUs, { ...(r.event ? { event: r.event } : {}), ...(r.tap ? { tap: true } : {}) });
        else oncommit?.(r.timeUs);
      }
      else if (r.kind === 'live') onlive?.(r.tap ? { tap: true } : undefined);
      else if (r.kind === 'cancel') oncancel?.();
      else if (r.kind === 'pick') onpick?.(r.event);
      else if (r.kind === 'cluster') oncluster?.({ cluster: r.cluster, view: r.view });
      else if (r.kind === 'hover') {
        hover = { x: r.x, timeUs: r.timeUs };
        onhover?.(hover);
      } else {
        hover = null;
        onhover?.(null);
      }
    }
    busy = machine.busy;
    knob = machine.knob;
    scrubbing = machine.scrub !== null;
    keepUp();
  }

  /** Asks for a frame, arms the timer and watches the window only while the machine needs them. */
  function keepUp(): void {
    if (machine.wantsFrame) {
      if (frame === 0) frame = requestAnimationFrame(onFrame);
    } else if (frame !== 0) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    const due = machine.timerDueAtMs;
    if (due !== timerDue) {
      clearTimeout(timer);
      timer = undefined;
      timerDue = due;
      if (due !== null) timer = setTimeout(onTimer, Math.max(0, due - performance.now()));
    }
    watch(machine.watching);
  }

  function onFrame(t: number): void {
    frame = 0;
    feed((c) => machine.frame(t, c));
  }

  function onTimer(): void {
    timer = undefined;
    timerDue = null;
    feed((c) => machine.timer(performance.now(), c));
  }

  function takeAll(): void {
    feed((c) => machine.cancel(null, c));
  }

  function onVisibility(): void {
    if (document.visibilityState === 'hidden') takeAll();
  }

  function watch(on: boolean): void {
    if (on === watching) return;
    watching = on;
    if (on) {
      window.addEventListener('blur', takeAll);
      document.addEventListener('visibilitychange', onVisibility);
    } else {
      window.removeEventListener('blur', takeAll);
      document.removeEventListener('visibilitychange', onVisibility);
    }
  }

  function localX(e: { clientX: number }): number {
    return e.clientX - root.getBoundingClientRect().left;
  }

  function pointerOf(e: PointerEvent): GesturePointer {
    const kind = e.pointerType === 'mouse' ? 'mouse' : e.pointerType === 'pen' ? 'pen' : 'touch';
    const rect = root.getBoundingClientRect();
    return { id: e.pointerId, kind, button: e.button, buttons: e.buttons, x: e.clientX - rect.left, y: e.clientY - rect.top, t: e.timeStamp, altKey: e.altKey };
  }

  function onDown(e: PointerEvent): void {
    chorded = null;
    if (e.pointerType !== 'touch' && e.button !== 0) {
      // Another button starts no gesture and takes no capture (at rest the browser's menu still opens), but it ends a
      // hover: no card or hairline stays up under the menu, and a rest under way never runs out.
      if (machine.hover) feed((c) => machine.down(pointerOf(e), c));
      return;
    }
    try {
      root.setPointerCapture(e.pointerId);
    } catch {
      // A pointer the browser does not know (a dispatched event) cannot be captured; the gesture works without.
    }
    feed((c) => machine.down(pointerOf(e), c));
  }

  function onMove(e: PointerEvent): void {
    if (e.pointerType !== 'touch' && e.button > 0) chorded = e.pointerId;
    if (!machine.busy) {
      feed((c) => machine.hoverMove(pointerOf(e), c));
      return;
    }
    feed((c) => machine.move(pointerOf(e), c));
  }

  function onUp(e: PointerEvent): void {
    chorded = null;
    feed((c) => machine.up(pointerOf(e), c));
  }

  function onLeave(e: PointerEvent): void {
    const kind = e.pointerType === 'mouse' ? 'mouse' : e.pointerType === 'pen' ? 'pen' : 'touch';
    feed(() => machine.leave({ kind }));
  }

  function onCancel(e: PointerEvent): void {
    feed((c) => machine.cancel(e.pointerId, c));
  }

  // Chrome lets go of the capture when another mouse button is let go during a press, with the primary still held,
  // and again on later moves. Those losses are not the gesture being taken away: the capture is put back and the drag
  // carries on. Any other lost capture takes the gesture away.
  function onLostCapture(e: PointerEvent): void {
    if (chorded === e.pointerId && (e.buttons & 1) !== 0 && machine.holding) {
      try {
        root.setPointerCapture(e.pointerId);
        return;
      } catch {
        // The browser no longer counts it as down: take the gesture away as for any lost capture.
      }
    }
    onCancel(e);
  }

  // No browser menu while a pointer is held on the track (a long press with a finger, a right click during a drag):
  // it would end the drag. A right click at rest still gets the menu.
  function onMenu(e: Event): void {
    if (machine.holding) e.preventDefault();
  }

  function onWheel(e: WheelEvent): void {
    e.preventDefault();
    const w = {
      x: localX(e),
      t: e.timeStamp,
      deltaX: e.deltaX,
      deltaY: e.deltaY,
      deltaMode: e.deltaMode,
      ctrlKey: e.ctrlKey,
      shiftKey: e.shiftKey,
    };
    feed((c) => machine.wheel(w, c));
  }

  // Safari reports a trackpad pinch as gesture events with a scale, not as a wheel with Ctrl.
  type ScaleEvent = Event & { scale?: number; clientX?: number };

  function onScaleStart(e: ScaleEvent): void {
    e.preventDefault();
    const x = typeof e.clientX === 'number' ? localX({ clientX: e.clientX }) : root.clientWidth / 2;
    feed((c) => machine.scaleStart(x, c));
  }

  function onScale(e: ScaleEvent): void {
    e.preventDefault();
    const scale = e.scale;
    if (typeof scale === 'number' && scale > 0) feed((c) => machine.scale(scale, c));
  }

  function onScaleEnd(e: ScaleEvent): void {
    e.preventDefault();
    feed(() => machine.scaleEnd());
  }

  // A new now or new coverage may move the limit an edge pan stopped at.
  $effect(() => {
    void nowUs;
    void coverage;
    untrack(() => feed((c) => machine.surroundings(performance.now(), c)));
  });

  // A view the parent puts in place during a gesture ends it at once, not only at the next input. A new view or width
  // under a resting mouse moves the time under it.
  $effect(() => {
    void view;
    void width;
    untrack(() => {
      yieldToParent();
      if (machine.hover) feed((c) => machine.rehover(c));
    });
  });

  $effect(() => {
    const motion = matchMedia('(prefers-reduced-motion: reduce)');
    reducedMotion = motion.matches;
    const onMotion = () => {
      reducedMotion = motion.matches;
    };
    motion.addEventListener('change', onMotion);

    const el = root;
    // Wheel and gesture events are listened to here, not as attributes, so they are not passive and can stop the page
    // scrolling and zooming.
    const active = { passive: false } as const;
    el.addEventListener('pointerdown', onDown);
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', onUp);
    el.addEventListener('pointercancel', onCancel);
    el.addEventListener('pointerleave', onLeave);
    el.addEventListener('lostpointercapture', onLostCapture);
    el.addEventListener('contextmenu', onMenu);
    el.addEventListener('wheel', onWheel, active);
    el.addEventListener('gesturestart', onScaleStart, active);
    el.addEventListener('gesturechange', onScale, active);
    el.addEventListener('gestureend', onScaleEnd, active);

    return () => {
      motion.removeEventListener('change', onMotion);
      el.removeEventListener('pointerdown', onDown);
      el.removeEventListener('pointermove', onMove);
      el.removeEventListener('pointerup', onUp);
      el.removeEventListener('pointercancel', onCancel);
      el.removeEventListener('pointerleave', onLeave);
      el.removeEventListener('lostpointercapture', onLostCapture);
      el.removeEventListener('contextmenu', onMenu);
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('gesturestart', onScaleStart);
      el.removeEventListener('gesturechange', onScale);
      el.removeEventListener('gestureend', onScaleEnd);
      // Removed while a mouse hovers: the parent hears the hover end.
      if (machine.dispose().reports.length > 0) onhover?.(null);
      hover = null;
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = 0;
      clearTimeout(timer);
      timer = undefined;
      timerDue = null;
      watch(false);
      wrote = null;
      // Removed in the middle of a gesture: the parent's bound flag must not stay set.
      busy = false;
    };
  });
</script>

<div class="sw-gestures" data-knob={knob} data-busy={busy} data-over-event={overEvent} bind:this={root}>
  <TimelineTrack
    bind:this={track}
    bind:width
    {view}
    {coverage}
    {nowUs}
    {pointer}
    live={live && !scrubbing}
    {knob}
    hoverX={hover?.x ?? null}
    {events}
    {selectedEventId}
    {plainMotion}
    {label}
    {ondraw}
  />
</div>

<style>
  .sw-gestures {
    min-width: 0;
    touch-action: pan-y;
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
    cursor: grab;
  }

  .sw-gestures[data-over-event='true'] {
    cursor: pointer;
  }

  .sw-gestures[data-busy='true'] {
    cursor: grabbing;
  }
</style>
