<!--
  The timeline track with gestures and the preview card ("Dragging: preview card, jump on release"
  and "The preview card keeps one size"): the one piece a camera view places. It is GestureTrack.svelte
  with the card above it; a screen that wants the track without the card uses GestureTrack, and one that wants no
  gestures either (the all-cameras timeline's rows) uses TimelineTrack.

  The parent gives what GestureTrack takes (the view, bound; the coverage history, which carries the server's time
  zone; now; the pointer kind; whether it is live) plus the card's `size` (normal, or compact for the phone landscape
  overlay), optionally `picture`, a snippet that draws the card's frame (given a CardPicture: the frame's time or null,
  whether the card is up, its size), and optionally `keyPictureTimeUs`, the time of the picture it can show. It
  receives what GestureTrack reports: `onscrub`, `oncommit`, `onlive`, `onhover`, and `busy` and `width`, bound.
  Optionally it takes `still`, the stored still the parent has for the card's time over a gap, and reports
  `onstill`: the card's time whenever the card is up over a gap (null otherwise), for the parent to find the still.

  The card is up from the first scrub report of a drag, a glide or a wheel pan until that gesture ends (a commit,
  going live, or taken away), centred over the playhead's column; and, with a mouse, once the pointer has rested on
  the track for 120 ms, centred over the pointer, until the hover ends. It is kept inside the track's width by half
  its own width. Its content comes from the timeline model (previewCardAt) and changes at most once an animation
  frame, only where it differs; its position is a transform set through the Web Animations API, so it lays nothing
  out and leaves no style attribute; nothing in it is made or removed while it is up, and it never causes the track
  to draw. It fades in and out as the prototype does, and not under prefers-reduced-motion.

  The card is drawn above the track's top edge, outside this component's box. A parent must leave room for it there
  and must not clip it: no `overflow` other than visible, no `contain: paint` and no `clip-path` on any element
  between this component and the area the card covers. The card sits at z-index 25 in the nearest stacking context
  around this component; to draw over the picture, the parent's dock must not make a stacking context below the
  picture's (or must make one above it). The card is hidden from assistive technology and takes no pointer events.
-->
<script lang="ts">
  import { untrack, type Snippet } from 'svelte';
  import GestureTrack from './GestureTrack.svelte';
  import PreviewCard from './PreviewCard.svelte';
  import { previewCardAt, type CardInteraction, type CardStill, type PreviewCardData } from './card';
  import { cardLeft, FrameGate, HoverRest, type CardPicture, type CardSize } from './card-place';
  import type { CoverageHistory } from './coverage';
  import {
    eventAtScrubTime,
    hitTestTrackLayout,
    type ClusterPill,
    type PlainMotionSetting,
    type TimelineEvent,
    type TrackItemsLayout,
  } from './events';
  import type { PointerKind } from './sizes';
  import { shouldSnapToLive } from './snap';
  import { timeFormat, type TimeFormat } from '../time-format';
  import type { TrackDrawKind } from './track-redraw';
  import type { HoverPoint } from './track-gestures';
  import { playheadX, type TimelineView } from './view';

  const EMPTY_LAYOUT: TrackItemsLayout = { items: [], motionTicks: [] };

  interface Props {
    view: TimelineView;
    coverage: CoverageHistory;
    nowUs: number;
    pointer: PointerKind;
    live: boolean;
    /** Events drawn on the track and shown on the card when hovered or dragged over. */
    events: readonly TimelineEvent[];
    /** Selected event ID (drawn with a bracket in the head and highlighted mark). */
    selectedEventId: string | null;
    /** Plain motion setting: `'listed'` widens motion tick hit zones; `'faint'` (default) keeps them tight. */
    plainMotion: PlainMotionSetting;
    label?: string;
    width?: number;
    busy?: boolean;
    /** The normal card, or the compact one for the phone landscape overlay. */
    size?: CardSize;
    /** Draws the card's picture slot (see PreviewCard): given the frame's time or null, whether the card is up, and its size. */
    picture?: Snippet<[CardPicture]>;
    /**
     * The time of the picture the card can show for the time under it (the key picture before it), when the parent
     * knows it; a different second from that time puts "picture from" it in the card's detail.
     */
    keyPictureTimeUs: number | null;
    /** The stored still for the card over a gap: the answer to the last `onstill`, or null without stills. */
    still?: CardStill | null;
    /** The card is up over a gap at this time, or it is not (null): the parent finds the still for `still`. */
    onstill?: (timeUs: number | null) => void;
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
    size = 'normal',
    picture,
    keyPictureTimeUs,
    still = null,
    onstill,
    ondraw,
    onscrub,
    oncommit,
    onlive,
    oncancel,
    onpick,
    oncluster,
    onhover,
  }: Props = $props();

  let gestures: ReturnType<typeof GestureTrack> | undefined = $state();
  let layer: HTMLDivElement;

  /** Takes away any gesture under way; see GestureTrack.cancel. */
  export function cancel(): void {
    gestures?.cancel();
  }

  /** Draws the track again now; see TimelineTrack.redrawNow. */
  export function redrawNow(): number {
    return gestures?.redrawNow() ?? 0;
  }

  let scrub = $state.raw<{ timeUs: number; snapped: boolean; event?: TimelineEvent } | null>(null);
  let hover = $state.raw<HoverPoint | null>(null);
  let rested = $state(false);

  /**
   * Where the card should be and for what time, or null when it should be down. Cheap to work out on every pointer
   * move; the card's content is worked out from it in show(), at most once an animation frame.
   */
  interface Target {
    readonly interaction: CardInteraction;
    readonly timeUs: number;
    readonly anchorX: number;
    readonly trackWidth: number;
    readonly snapped: boolean;
    readonly snappedEvent: TimelineEvent | null;
    readonly view: TimelineView;
    readonly nowUs: number;
    readonly coverage: CoverageHistory;
    readonly events: readonly TimelineEvent[];
    readonly pointer: PointerKind;
    readonly keyPictureTimeUs: number | null;
    readonly still: CardStill | null;
    /** Here so a card that is up is worked out again when the time format changes. */
    readonly timeFormat: TimeFormat;
  }

  const target = $derived.by((): Target | null => {
    const w = width > 0 ? width : view.widthPx;
    const v = view.widthPx === w ? view : { ...view, widthPx: w };
    const around = { trackWidth: w, view: v, nowUs, coverage, events, pointer, keyPictureTimeUs, still, timeFormat: timeFormat() };
    if (scrub) {
      return {
        ...around,
        timeUs: scrub.timeUs,
        anchorX: playheadX(v),
        interaction: 'drag',
        snapped: scrub.snapped,
        snappedEvent: scrub.event ?? null,
      };
    }
    if (hover && rested) {
      return {
        ...around,
        timeUs: hover.timeUs,
        anchorX: hover.x,
        interaction: 'hover',
        snapped: false,
        snappedEvent: null,
      };
    }
    return null;
  });

  /** What the card shows: kept while it fades out, so it goes as it was. */
  interface Shown {
    readonly up: boolean;
    readonly data: PreviewCardData;
    readonly interaction: CardInteraction;
    readonly timeUs: number;
    readonly anchorX: number;
    readonly left: number;
    readonly snapped: boolean;
  }

  // Before the card has ever been up it shows no frame: the picture snippet is given no frame time until the first
  // card is worked out in show().
  const first = untrack(() => ({
    up: false,
    data: {
      ...previewCardAt({ history: coverage, timeUs: view.playheadUs, nowUs, view, interaction: 'drag', keyPictureTimeUs }),
      picture: { kind: 'message', text: '' },
    } satisfies PreviewCardData,
    interaction: 'drag' as CardInteraction,
    timeUs: view.playheadUs,
    anchorX: 0,
    left: 0,
    snapped: false,
  }));
  let shown = $state.raw<Shown>(first);

  /** The card's width in CSS pixels, from its token, read when the size changes. */
  let cardWidth = 0;
  let placedLeft: number | null = null;
  let placement: Animation | null = null;

  /** Puts the card's left edge at `left` with a transform held by a finished animation: no layout, no style attribute. */
  function place(left: number): void {
    if (left === placedLeft || !layer) return;
    placedLeft = left;
    const keyframes = [{ transform: `translate3d(${left}px, 0, 0)` }, { transform: `translate3d(${left}px, 0, 0)` }];
    if (placement?.effect instanceof KeyframeEffect) placement.effect.setKeyframes(keyframes);
    else placement = layer.animate(keyframes, { duration: 0, fill: 'forwards' });
  }

  /** The target last shown, so a change of card size can place it again. */
  let shownTarget: Target | null = null;

  /** The time last reported to `onstill`, so each is reported once. */
  let stillAsked: number | null = null;
  function askStill(timeUs: number | null): void {
    if (timeUs === stillAsked) return;
    stillAsked = timeUs;
    onstill?.(timeUs);
  }
  // Gone with the track (the panel closed under a card that stayed up): what the card asked for ends with it.
  $effect(() => () => askStill(null));

  function show(t: Target | null): void {
    shownTarget = t;
    if (!t) {
      askStill(null);
      if (shown.up) shown = { ...shown, up: false };
      return;
    }
    let cardTimeUs = t.timeUs;
    let event: TimelineEvent | null = null;
    let cluster: ClusterPill | null = null;
    if (t.events.length > 0) {
      const layout = gestures?.getLayout() ?? EMPTY_LAYOUT;
      if (t.interaction === 'hover') {
        const hit = hitTestTrackLayout(layout, t.anchorX);
        if (hit?.type === 'cluster') {
          cluster = hit;
          cardTimeUs = hit.startUs;
        } else if (hit !== null) {
          event = hit.event;
          cardTimeUs = hit.event.startUs;
        }
      } else if (!shouldSnapToLive(t.timeUs, t.nowUs, t.view.spanUs, t.view.widthPx)) {
        event = eventAtScrubTime(t.events, layout, t.timeUs, t.anchorX, t.nowUs, t.snappedEvent);
      }
    }
    const data = previewCardAt({
      history: t.coverage,
      timeUs: cardTimeUs,
      nowUs: t.nowUs,
      view: t.view,
      interaction: t.interaction,
      event,
      cluster,
      keyPictureTimeUs: t.keyPictureTimeUs,
      still: t.still,
    });
    askStill(data.state === 'gap' ? cardTimeUs : null);
    const left = cardLeft(t.anchorX, t.trackWidth, cardWidth);
    place(left);
    shown = { up: true, data, interaction: t.interaction, timeUs: cardTimeUs, anchorX: t.anchorX, left, snapped: t.snapped };
  }

  // The card follows at most once an animation frame. The document timeline's time is the same for everything
  // between two frames, so it tells whether this frame has already moved the card. Taking the card down waits for
  // nothing: a hidden tab runs no frames.
  const gate = new FrameGate<Target | null>(show, (t) => t === null);
  let frame = 0;
  const frameId = () => document.timeline?.currentTime ?? undefined;

  function keepFrame(): void {
    if (gate.wantsFrame) {
      if (frame === 0) frame = requestAnimationFrame(onFrame);
    } else if (frame !== 0) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
  }

  function onFrame(): void {
    frame = 0;
    gate.frame(frameId());
    keepFrame();
  }

  $effect(() => {
    const t = target;
    untrack(() => {
      gate.offer(t, frameId());
      keepFrame();
    });
  });

  // The hover rest: the card waits for the mouse to rest, then follows it.
  const rest = new HoverRest();
  let restTimer: ReturnType<typeof setTimeout> | undefined;
  let restDue: number | null = null;

  function syncRest(): void {
    rested = rest.shown;
    const due = rest.dueAtMs;
    if (due === restDue) return;
    clearTimeout(restTimer);
    restTimer = undefined;
    restDue = due;
    if (due !== null) {
      restTimer = setTimeout(() => {
        restTimer = undefined;
        restDue = null;
        // A timer can fire a fraction of a millisecond before the clock reaches its due time; it is due all the same.
        rest.timer(Math.max(performance.now(), due));
        syncRest();
      }, Math.max(0, due - performance.now()));
    }
  }

  function onHover(h: HoverPoint | null): void {
    hover = h;
    if (h) rest.move(h.x, performance.now());
    else rest.end();
    syncRest();
    onhover?.(h);
  }

  function onScrub(s: { timeUs: number; snapped: boolean; event?: TimelineEvent } | null): void {
    scrub = s;
    onscrub?.(s);
  }

  // The card's width follows the size chosen.
  $effect(() => {
    void size;
    untrack(() => {
      cardWidth = parseFloat(getComputedStyle(layer).getPropertyValue('--sw-card-w')) || 0;
      placedLeft = null;
      if (shown.up && shownTarget) show(shownTarget);
    });
  });

  $effect(() => {
    return () => {
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = 0;
      gate.reset();
      clearTimeout(restTimer);
      restTimer = undefined;
      restDue = null;
      rest.end();
      placement?.cancel();
      placement = null;
    };
  });
</script>

<div class="sw-preview-track">
  <GestureTrack
    bind:this={gestures}
    bind:view
    bind:width
    bind:busy
    {coverage}
    {nowUs}
    {pointer}
    {live}
    {events}
    {selectedEventId}
    {plainMotion}
    {label}
    {ondraw}
    onscrub={onScrub}
    {oncommit}
    {onlive}
    {oncancel}
    {onpick}
    {oncluster}
    onhover={onHover}
  />
  <div
    class="sw-card-layer"
    bind:this={layer}
    aria-hidden="true"
    data-card-size={size}
    data-card-up={shown.up}
    data-card-state={shown.data.state}
    data-card-interaction={shown.interaction}
    data-card-time-us={shown.timeUs}
    data-card-snapped={shown.snapped}
    data-card-anchor-x={shown.anchorX}
    data-card-left={shown.left}
  >
    <PreviewCard data={shown.data} {size} snapped={shown.snapped} {picture} up={shown.up} />
  </div>
</div>

<style>
  .sw-preview-track {
    position: relative;
    min-width: 0;
  }

  .sw-card-layer {
    position: absolute;
    left: 0;
    bottom: calc(100% + var(--sw-card-lift));
    z-index: 25;
    pointer-events: none;
    opacity: 0;
    transition: opacity var(--sw-t-micro) var(--sw-ease-out);
    will-change: transform, opacity;
  }

  .sw-card-layer[data-card-up='true'] {
    opacity: 1;
  }

  @media (prefers-reduced-motion: reduce) {
    .sw-card-layer {
      transition: none;
    }
  }
</style>
