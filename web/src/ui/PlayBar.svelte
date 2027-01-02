<!--
  The play bar over a camera's picture while the timeline is off: play or pause, for a clip with an end the time into it,
  its line and its length, then Snapshot, Save, Send a link and Go live. Live it has those three buttons alone. What is in
  it and when are in play-bar.ts, and what each control does is the camera screen's, the same as the timeline's own. The playhead is followed in here, frame by frame
  while it plays, so only the bar is drawn again as it moves.
-->
<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { goLiveLabel } from './camera-dock';
  import type { SaveOffer } from './camera-save';
  import { ICONS } from './grid-icons';
  import { passFocus } from './pass-focus';
  import {
    BAR_CORNER_PX, BAR_HEIGHT_PX, BAR_INSET_PX, BAR_KEY_STEP_S, BAR_MAX_WIDTH_PX, BAR_MIN_LINE_PX, BAR_TOUCH_HEIGHT_PX, BAR_WORDS, barGivesUp, clipColour, clipPosition, clipTime, smoothUs,
    type BarPart, type Clip,
  } from './play-bar';
  import SaveMenu from './SaveMenu.svelte';

  interface Props {
    shown: boolean;
    /** What is in it (`barParts`). */
    parts: readonly BarPart[];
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
    /** What the Save menu offers, and Send a link beside it. */
    saving: SaveOffer;
    /** The Save menu is open. */
    saveOpen: boolean;
    /** A snapshot is under way. */
    snapshotBusy: boolean;
    /** Snapshot, with its button. */
    onsnapshot: (from: HTMLElement) => void;
    /** Esc with the Save menu open asks the screen first: true when it used the key. */
    onescape: () => boolean;
    onplay: () => void;
    ongolive: () => void;
    /** The line under a drag, in seconds from the clip's start; `onsettle` as it is let go, or a key moves it. */
    onscrub: (seconds: number) => void;
    onsettle: (seconds: number) => void;
  }
  let {
    shown, parts, motion, touch, clip, ended, playheadUs, playing, rate, goLiveCount, saving, saveOpen = $bindable(), snapshotBusy, onsnapshot, onescape, onplay, ongolive, onscrub, onsettle,
  }: Props = $props();

  let saveMenu: ReturnType<typeof SaveMenu> | undefined = $state();
  /** E: the Save menu. */
  export const openSave = (): void => saveMenu?.openSave();
  /** A key pressed with the Save menu open and the focus outside it. False when it isn't open. */
  export const menuKey = (event: KeyboardEvent): boolean => saveMenu?.menuKey(event) ?? false;

  /** A bar with no more room than this has less between its parts. */
  const TIGHT_PX = 420;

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

  // Short of room it gives up what `BAR_GIVES_UP` names, in that order, before the line gets too short or, without one,
  // before it reaches the picture's other side.
  let bar: HTMLElement | undefined = $state();
  let room = $state(0);
  let wordsWidth = $state(0);
  let given = $state(0);
  /** A phone's width: less between its parts. */
  const tight = $derived(room > 0 && room <= TIGHT_PX);
  $effect(() => {
    void [room, parts, length, goLiveCount, touch, tight, wordsWidth];
    // Measured once all of that is drawn.
    void tick().then(fit);
  });
  function fit() {
    if (!bar || room === 0) return;
    const has = (part: BarPart) => parts.includes(part);
    const px = (value: string) => parseFloat(value) || 0;
    const wide = (each: Element) => {
      const { marginLeft, marginRight } = getComputedStyle(each);
      return (each as HTMLElement).offsetWidth + px(marginLeft) + px(marginRight);
    };
    const css = getComputedStyle(bar), gap = px(css.columnGap);
    // What every part needs, whether it is there at the moment or not: what has gone is as wide as its neighbours.
    const one = (selector: string) => bar!.querySelector(selector);
    const save = one('[data-save]'), time = one('[data-bar-time]'), line = one('[data-bar-line]'), live = one('[data-picture-go-live]');
    const button = has('save') && save ? wide(save) + gap : 0;
    const gains = { words: 0, link: has('link') ? button : 0, snapshot: has('snapshot') ? button : 0, length: time ? (time as HTMLElement).offsetWidth + gap : 0 };
    let used = px(css.paddingLeft) + px(css.paddingRight) + 2 * bar.clientLeft - gap + button;
    for (const each of [one('[data-bar-play]'), time]) if (each) used += wide(each) + gap;
    if (line) used += wide(line) - (line as HTMLElement).offsetWidth + gap;
    if (live) {
      const own = getComputedStyle(live), between = px(own.columnGap), rest = [...live.children].filter((each) => !each.matches('[data-live-words]'));
      const without = rest.reduce((sum, each) => sum + wide(each) + between, px(own.paddingLeft) + px(own.paddingRight) - between);
      const least = Math.max(without, px(own.minWidth));
      gains.words = without + between + wordsWidth - least;
      used += least + gap;
    }
    const all = gains.words + gains.link + gains.snapshot + gains.length;
    // Without a line there is only the picture's width to keep to.
    given = barGivesUp(Math.min(room, line ? BAR_MAX_WIDTH_PX : Infinity) - used - all + (line ? 0 : BAR_MIN_LINE_PX), gains);
  }
  const words = $derived(given < 1);
  const inBar = (part: BarPart) => parts.includes(part) && !(part === 'link' && given >= 2) && !(part === 'snapshot' && given >= 3) && !(part === 'length' && given >= 4);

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

<!-- How wide the bar can be. -->
<span class="room" aria-hidden="true" style:--bar-inset="{BAR_INSET_PX}px" bind:clientWidth={room}></span>
<div
  bind:this={bar}
  class="play-bar"
  class:clip={length !== null}
  class:touch
  class:tight
  class:hidden={!shown}
  data-motion={motion}
  data-play-bar={shown ? 'shown' : 'hidden'}
  inert={!shown}
  style:--bar-h="{touch ? BAR_TOUCH_HEIGHT_PX : BAR_HEIGHT_PX}px"
  style:--bar-inset="{BAR_INSET_PX}px"
  style:--bar-corner="{BAR_CORNER_PX}px"
  style:--bar-max="{BAR_MAX_WIDTH_PX}px"
>
  {#if inBar('play')}
    <button type="button" class="btn play" data-bar-play={plays ? 'pause' : 'play'} aria-label={plays ? BAR_WORDS.pause : ended ? BAR_WORDS.again : BAR_WORDS.play}
      title="{ended && !plays ? BAR_WORDS.again : 'Play or pause'} (Space)" use:passFocus={['[data-camera-dock] [data-play]', '[data-timeline-button]']} onclick={onplay}>
      {#if plays}
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><rect x="5.5" y="4.5" width="3" height="11" rx="1" /><rect x="11.5" y="4.5" width="3" height="11" rx="1" /></svg>
      {:else}
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M6.5 4.5v11l9-5.5z" /></svg>
      {/if}
    </button>
  {/if}
  {#if clip && length !== null && inBar('line')}
    <span class="time at" style:--figures="{clipTime(length).length}ch" data-bar-time>{clipTime(written)}</span>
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
    {#if inBar('length')}<span class="time" data-bar-length>{clipTime(length)}</span>{/if}
  {/if}
  {#if inBar('snapshot')}
    <button type="button" class="btn tool" data-snapshot aria-label={BAR_WORDS.snapshot} title="Snapshot of the picture on screen (S)" use:passFocus={['[data-camera-dock] [data-snapshot]', '[data-play-bar] [data-save]', '[data-timeline-button]']}
      disabled={!saving.canSnapshot} aria-busy={snapshotBusy} onclick={(event) => onsnapshot(event.currentTarget)}>
      <svg class="ic drawn" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.snapshot} /></svg>
    </button>
  {/if}
  {#if inBar('save')}
    <SaveMenu bind:this={saveMenu} bind:open={saveOpen} {saving} off={false} within={bar} {onescape}>
      {#snippet button(attributes)}
        <button type="button" class="btn tool" {...attributes} use:passFocus={['[data-camera-dock] [data-save]', '[data-timeline-button]']}>
          <svg class="ic drawn" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.save} /></svg>
        </button>
      {/snippet}
    </SaveMenu>
  {/if}
  {#if inBar('link')}
    <button type="button" class="btn tool" data-send-clip aria-label={BAR_WORDS.link} title={BAR_WORDS.link} use:passFocus={['[data-save]', '[data-timeline-button]']} onclick={() => saving.onsendlink?.()}>
      <svg class="ic drawn" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.link} /></svg>
    </button>
  {/if}
  {#if inBar('live')}
    <button type="button" class="btn go-live" data-picture-go-live use:passFocus={['[data-timeline-button]']} title="Go live (G)" aria-label={goLiveLabel(goLiveCount)} onclick={ongolive}>
      <span class="dot" aria-hidden="true"></span><span class="words" data-live-words class:away={!words} bind:offsetWidth={wordsWidth}>{BAR_WORDS.live}</span>{#if goLiveCount > 0}<span class="badge" data-go-live-badge><span class="sep">{' · '}</span>{goLiveCount}</span>{/if}
    </button>
  {/if}
</div>

<style>
  .room {
    position: absolute;
    right: max(var(--bar-inset), env(safe-area-inset-right));
    bottom: 0;
    left: max(var(--bar-inset), env(safe-area-inset-left));
    visibility: hidden;
    pointer-events: none;
  }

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

  /* Snapshot, Save and Send a link: as large as Play, drawn as in the timeline's row. */
  .tool {
    width: 52px;
    padding: 0;
    background: transparent;
    color: var(--sw-text-2);
  }

  .tool:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .btn:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  .tight .tool {
    width: 38px;
  }

  .touch :is(.play, .tool) {
    width: var(--sw-hit-touch);
  }

  .play-bar.tight {
    gap: var(--sw-1);
  }

  .tight .go-live {
    padding: 0 var(--sw-3);
  }


  .ic {
    width: 21px;
    height: 21px;
    flex: none;
    fill: currentColor;
  }

  .ic.drawn {
    width: 20px;
    height: 20px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .time {
    flex: none;
    font-size: var(--sw-size-small);
    font-variant-numeric: tabular-nums;
    color: var(--sw-text-2);
  }

  .time.at {
    min-width: var(--figures);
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

  /* Without the room a colon doesn't need. */
  .tight .time.at {
    min-width: calc(var(--figures) - 0.6ch);
    margin-left: var(--sw-1);
  }

  .tight .line {
    margin: 0 var(--sw-2);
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
