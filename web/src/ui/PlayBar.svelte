<!--
  The play bar over a camera's recorded picture while the timeline is off: play or pause, for
  a clip with an end the time into it, its line and its length, and Go live. The rules are in play-bar.ts, and what each
  control does is the camera screen's, the same as the timeline's own. The playhead is followed in here, frame by frame
  while it plays, so only the bar is drawn again as it moves.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { goLiveLabel } from './camera-dock';
  import { passFocus } from './pass-focus';
  import { BAR_CORNER_PX, BAR_HEIGHT_PX, BAR_INSET_PX, BAR_KEY_STEP_S, BAR_MAX_WIDTH_PX, BAR_TOUCH_HEIGHT_PX, BAR_WORDS, clipColour, clipPosition, clipTime, liveWordsFit, smoothUs, type Clip } from './play-bar';

  interface Props {
    shown: boolean;
    /** There is footage to play: without it Go live stands alone. */
    playable: boolean;
    motion: 'fade' | 'none';
    touch: boolean;
    /** The event opened, while the playhead is in it. Without an end yet it has no line. */
    clip: Clip | null;
    /** The clip stopped at its end: the line is full, and play plays it again. */
    ended: boolean;
    playheadUs: number;
    playing: boolean;
    /** Play's speed: 1 is normal. */
    rate: number;
    goLiveCount: number;
    onplay: () => void;
    ongolive: () => void;
    /** The line under a drag, in seconds from the clip's start; `onsettle` as it is let go, or a key moves it. */
    onscrub: (seconds: number) => void;
    onsettle: (seconds: number) => void;
  }
  let { shown, playable, motion, touch, clip, ended, playheadUs, playing, rate, goLiveCount, onplay, ongolive, onscrub, onsettle }: Props = $props();

  const length = $derived(clip && clip.endUs !== null ? (clip.endUs - clip.startUs) / 1_000_000 : null);
  let drag = $state<{ id: number; seconds: number; playing: boolean } | null>(null);
  // While the line is dragged the button stays as it was: it plays on afterwards.
  const plays = $derived(drag ? drag.playing : playing);
  const moving = $derived(playing && shown && length !== null && !ended && drag === null);

  let drawnUs = $state(untrack(() => playheadUs));
  let heard = { us: 0, ms: 0 };
  $effect(() => {
    heard = { us: playheadUs, ms: performance.now() };
    if (!moving) drawnUs = playheadUs;
  });
  $effect(() => {
    if (!moving) return;
    const perSecond = rate;
    let frame = requestAnimationFrame(function step() {
      drawnUs = smoothUs({ heardUs: heard.us, heardMs: heard.ms, nowMs: performance.now(), rate: perSecond, drawnUs });
      frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  });
  const seconds = $derived(length === null || clip === null ? 0 : drag ? drag.seconds : ended ? length : (drawnUs - clip.startUs) / 1_000_000);
  const position = $derived(clipPosition(seconds, length ?? 0));
  // The line moves with every frame, what is written and read out once a second.
  const written = $derived(Math.floor(position.elapsed));

  // Go live gives up its words, and the 6 px beside them, before the line gets too short.
  let lineWidth = $state(0);
  let wordsWidth = $state(0);
  let words = $state(true);
  $effect(() => { words = length === null || lineWidth === 0 || liveWordsFit(lineWidth, wordsWidth + 6, words); });

  function secondsAt(event: PointerEvent): number {
    const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
    return Math.min(1, Math.max(0, (event.clientX - box.left) / Math.max(1, box.width))) * (length ?? 0);
  }
  function onDown(event: PointerEvent) {
    if (event.button !== 0 || drag || length === null) return;
    // A press leaves the keyboard's focus where it was, as on the timeline.
    event.preventDefault();
    try { (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId); } catch { /* a pointer no longer down */ }
    drag = { id: event.pointerId, seconds: secondsAt(event), playing };
    onscrub(drag.seconds);
  }
  function onMove(event: PointerEvent) {
    if (drag?.id !== event.pointerId) return;
    const at = secondsAt(event);
    if (at === drag.seconds) return;
    drag = { ...drag, seconds: at };
    onscrub(at);
  }
  /** Let go, or taken away: it stays where it was last. */
  function drop() {
    if (!drag) return;
    const at = drag.seconds;
    drag = null;
    onsettle(at);
  }
  const onEnd = (event: PointerEvent) => { if (drag?.id === event.pointerId) drop(); };
  // The line taken away under a drag (the timeline came up): it is let go.
  const dropped = () => () => untrack(drop);

  function onKey(event: KeyboardEvent) {
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || length === null) return;
    const to = event.key === 'ArrowRight' || event.key === 'ArrowUp' ? position.elapsed + BAR_KEY_STEP_S
      : event.key === 'ArrowLeft' || event.key === 'ArrowDown' ? position.elapsed - BAR_KEY_STEP_S
      : event.key === 'Home' ? 0 : event.key === 'End' ? length : null;
    if (to === null) return;
    event.preventDefault();
    event.stopPropagation();
    if (!drag) onsettle(Math.min(length, Math.max(0, to)));
  }
</script>

<div
  class="play-bar"
  class:clip={length !== null}
  class:touch
  class:hidden={!shown}
  data-motion={motion}
  data-play-bar={shown ? 'shown' : 'hidden'}
  inert={!shown}
  style:--bar-h="{touch ? BAR_TOUCH_HEIGHT_PX : BAR_HEIGHT_PX}px"
  style:--bar-inset="{BAR_INSET_PX}px"
  style:--bar-corner="{BAR_CORNER_PX}px"
  style:--bar-max="{BAR_MAX_WIDTH_PX}px"
>
  {#if playable}
    <button type="button" class="btn play" data-bar-play={plays ? 'pause' : 'play'} aria-label={plays ? BAR_WORDS.pause : ended ? BAR_WORDS.again : BAR_WORDS.play}
      title="{ended && !plays ? BAR_WORDS.again : 'Play or pause'} (Space)" use:passFocus={['[data-camera-dock] [data-play]', '[data-timeline-button]']} onclick={onplay}>
      {#if plays}
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><rect x="5.5" y="4.5" width="3" height="11" rx="1" /><rect x="11.5" y="4.5" width="3" height="11" rx="1" /></svg>
      {:else}
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M6.5 4.5v11l9-5.5z" /></svg>
      {/if}
    </button>
  {/if}
  {#if clip && length !== null}
    <span class="time at" style:min-width="{clipTime(length).length}ch" data-bar-time>{clipTime(written)}</span>
    <div
      class="line"
      role="slider"
      tabindex="0"
      aria-label={BAR_WORDS.line}
      aria-valuemin={0}
      aria-valuemax={Math.floor(length)}
      aria-valuenow={written}
      aria-valuetext={clipPosition(written, length).value}
      data-bar-line
      bind:clientWidth={lineWidth}
      style:--at={position.fraction}
      style:--clip-colour={clipColour(clip.classes)}
      use:passFocus={['[data-camera-dock] [data-track-slider]', '[data-bar-play]', '[data-timeline-button]']}
      {@attach dropped}
      onpointerdown={onDown}
      onpointermove={onMove}
      onpointerup={onEnd}
      onpointercancel={onEnd}
      onlostpointercapture={onEnd}
      onkeydown={onKey}
    ><span class="rail"><span class="done"></span></span><span class="knob"></span></div>
    <span class="time" data-bar-length>{clipTime(length)}</span>
  {/if}
  <button type="button" class="btn go-live" data-picture-go-live use:passFocus={['[data-timeline-button]']} title="Go live (G)" aria-label={goLiveLabel(goLiveCount)} onclick={ongolive}>
    <span class="dot" aria-hidden="true"></span><span class="words" class:away={!words} bind:offsetWidth={wordsWidth}>{BAR_WORDS.live}</span>{#if goLiveCount > 0}<span class="badge" data-go-live-badge><span class="sep">{' · '}</span>{goLiveCount}</span>{/if}
  </button>
</div>

<style>
  .play-bar {
    --side-left: max(var(--bar-inset), env(safe-area-inset-left));
    --side-right: max(var(--bar-inset), env(safe-area-inset-right));
    position: absolute;
    z-index: 3;
    right: var(--side-right);
    bottom: max(var(--bar-inset), env(safe-area-inset-bottom));
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    max-width: calc(100% - var(--side-left) - var(--side-right));
    height: var(--bar-h);
    padding: 0 7px;
    border-radius: var(--bar-corner);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    border: 1px solid var(--sw-hairline);
    box-shadow: var(--sw-shadow-panel);
    color: var(--sw-text);
    cursor: default;
    transition: opacity var(--sw-t-reveal) var(--sw-ease-out);
  }

  .play-bar.touch {
    padding: 0 3px;
  }

  /* With a clip, as wide as the picture allows, and in its middle. */
  .play-bar.clip {
    left: var(--side-left);
    max-width: var(--bar-max);
    margin: 0 auto;
  }

  .play-bar.hidden {
    opacity: 0;
    pointer-events: none;
  }

  .play-bar[data-motion='none'] {
    transition: none;
  }

  /* The timeline's own buttons (CameraDock.svelte). */
  .btn {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    white-space: nowrap;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .btn:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .play {
    width: 52px;
    padding: 0;
  }

  .touch .btn {
    min-height: var(--sw-hit-touch);
    min-width: var(--sw-hit-touch);
  }

  .touch .play {
    width: var(--sw-hit-touch);
  }

  .ic {
    width: 21px;
    height: 21px;
    flex: none;
    fill: currentColor;
  }

  .time {
    flex: none;
    font-size: var(--sw-size-small);
    font-variant-numeric: tabular-nums;
    color: var(--sw-text-2);
  }

  .time.at {
    text-align: right;
    color: var(--sw-text);
  }

  /* The line, and all of the bar's height around it to press. */
  .line {
    position: relative;
    flex: 1 1 0;
    min-width: 40px;
    height: 100%;
    /* The knob keeps inside at both ends. */
    margin: 0 var(--sw-3);
    cursor: pointer;
    touch-action: none;
  }

  .rail {
    position: absolute;
    top: 50%;
    left: 0;
    right: 0;
    height: 4px;
    margin-top: -2px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-hairline-strong);
    overflow: hidden;
  }

  .done {
    position: absolute;
    inset: 0;
    transform: scaleX(var(--at));
    transform-origin: left;
    background: var(--clip-colour);
  }

  .knob {
    position: absolute;
    top: 50%;
    left: calc(var(--at) * 100%);
    width: var(--sw-playhead-knob);
    height: var(--sw-playhead-knob);
    border-radius: 50%;
    background: var(--sw-playhead);
    box-shadow: 0 0 0 1px var(--sw-playhead-ring);
    transform: translate(-50%, -50%);
  }

  .line:is(:hover, :focus-visible) .knob {
    width: var(--sw-playhead-knob-pressed);
    height: var(--sw-playhead-knob-pressed);
  }

  .go-live {
    position: relative;
    background: transparent;
    color: var(--sw-live-text);
    box-shadow: inset 0 0 0 1px var(--sw-live-ring);
  }

  .go-live:is(:hover, :focus-visible) {
    background: var(--sw-live-wash);
  }

  .dot {
    width: 7px;
    height: 7px;
    flex: none;
    border-radius: 50%;
    background: currentColor;
  }

  .words {
    display: inline-block;
  }

  /* Given up, and still measured. */
  .words.away {
    position: absolute;
    visibility: hidden;
  }

  .badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 18px;
    height: 18px;
    padding: 0 5px;
    margin-left: 2px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-live);
    color: var(--sw-video);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-bold);
    font-variant-numeric: tabular-nums;
  }

  .badge .sep {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  @media (prefers-reduced-motion: reduce) {
    .play-bar {
      transition: none;
    }
  }
</style>
