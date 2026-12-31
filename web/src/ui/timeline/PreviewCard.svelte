<!--
  The preview card ("The preview card keeps one size"): draws the card's content from
  the timeline model (PreviewCardData, from buildPreviewCard or previewCardAt) in fixed slots at one fixed size.

  Its box and the box of every part inside it come from the tokens in tokens.css and never from what it shows: the
  picture slot, row 1 (state dot, label, time) and row 2 (the class icons, if any, then the detail) each have a set height; every text is one line, cut with an ellipsis, and keeps its height when empty.
  The time's width is the
  server's time format's, so it never follows the time shown.
  `size` picks the normal card (184 × 150) or the compact one for the phone landscape overlay (156 × 134).

  The picture slot shows what the model's `picture` says: a message, a spinner for a day loading,
  a frame (over an event or a pill, on its class icon, which shows while there is no picture), or a stored still over a gap, drawn by the same snippet, with its words ("Still · 11:43:10") in a
  chip at the slot's foot. For a frame the parent passes `picture`, a snippet given a CardPicture (the frame's time, or null while
  the slot shows anything else; whether the card is up; its size); without one the slot shows a quiet placeholder. The
  frame's element keeps the slot's size whatever the slot shows. Every element is made once: changing what the card shows changes text and attributes only, so a
  card that follows a drag creates and destroys nothing, and a card that is down (`up` false) animates nothing. The card is a visual aid that repeats what the status time
  says: it is hidden from assistive technology and never takes pointer events.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { EventClass } from './events';
  import type { PreviewCardData } from './card';
  import { timeFormat } from '../time-format';
  import { cardPicture, type CardPicture, type CardSize } from './card-place';

  interface Props {
    data: PreviewCardData;
    size?: CardSize;
    /** The playhead is snapped to a footage start: the card's edge says so, as the knob does. */
    snapped?: boolean;
    /**
     * Draws the picture slot's frame. Given the frame's time (null while the slot shows anything else), whether the
     * card is up, and its size. What it draws is laid out at the slot's size for as long as the card exists, shown or
     * not, so a canvas placed there never sees a size of zero.
     */
    picture?: Snippet<[CardPicture]>;
    /** The card is up. Down (faded out, kept for the next time), nothing in it animates. */
    up?: boolean;
  }

  let { data, size = 'normal', snapped = false, picture, up = true }: Props = $props();

  const message = $derived(data.picture.kind === 'message' ? data.picture.text : '');
  const still = $derived(data.picture.kind === 'still' ? data.picture.text : '');
  /** The time before its seconds, they, and what follows ("10:58", ":48", " PM"). */
  const time = $derived(/^(\d+:\d+)(:\d+)(.*)$/.exec(data.timeText)?.slice(1) ?? [data.timeText, '', '']);
  type IconSlot = EventClass | 'none';
  const icon = (i: number): IconSlot => data.classIcons[i] ?? 'none';
  /** The class of an event or of a pill's events, drawn behind the picture: what the slot shows while there is none. */
  const behind = $derived<IconSlot>(data.state === 'event' || data.state === 'cluster' ? icon(0) : 'none');
  const pictureInput = $derived(cardPicture(data.picture, up, size, behind !== 'none'));
</script>

{#snippet classIcon(cls: IconSlot)}
  <svg class="icon" data-cls={cls} viewBox="0 0 20 20" aria-hidden="true" focusable="false">
    <g data-glyph="person"><circle cx="10" cy="5.5" r="2.5" /><path d="M5.5 17v-3.5a4.5 4.5 0 0 1 9 0V17" /></g>
    <g data-glyph="vehicle"
      ><path d="M3 13.5V11l2-4h10l2 4v2.5z" /><circle cx="6.5" cy="14" r="1.5" /><circle cx="13.5" cy="14" r="1.5" /></g
    >
    <g data-glyph="animal"
      ><circle cx="6" cy="7" r="1.6" /><circle cx="10" cy="5.2" r="1.6" /><circle cx="14" cy="7" r="1.6" /><path
        d="M6.5 14.5c0-2.5 1.6-4.5 3.5-4.5s3.5 2 3.5 4.5c0 1.6-1.6 1.8-3.5 1.8s-3.5-.2-3.5-1.8z"
      /></g
    >
    <g data-glyph="camera"
      ><rect x="2.5" y="5.5" width="11" height="9" rx="2" /><path d="M13.5 9l4-2.5v7l-4-2.5" /></g
    >
    <g data-glyph="unknown"
      ><circle cx="10" cy="10" r="6" /><path d="M8.4 8.2a1.7 1.7 0 0 1 3.2.8c0 1.2-1.6 1.5-1.6 2.5" /><circle
        cx="10"
        cy="14"
        r="0.5"
      /></g
    >
    <g data-glyph="left_object"><rect x="4" y="6" width="12" height="10" rx="1.5" /><path d="M4 9.5h12M10 6v3.5" /></g>
    <g data-glyph="motion"><path d="M3 10h2.5l2-4.5 3 9 2-4.5H17" /></g>
  </svg>
{/snippet}

<div class="sw-card" data-card-size={size} data-state={data.state} data-snapped={snapped} data-up={up} data-time-format={timeFormat()} aria-hidden="true">
  <div class="pic" data-part="picture" data-picture={data.picture.kind}>
    <div class="behind" data-part="behind">{@render classIcon(behind)}</div>
    <div class="frame">
      {#if picture}
        {@render picture(pictureInput)}
      {:else}
        <svg class="placeholder" viewBox="0 0 20 20" aria-hidden="true" focusable="false">
          <rect x="2.5" y="5.5" width="11" height="9" rx="2" /><path d="M13.5 9l4-2.5v7l-4-2.5" />
        </svg>
      {/if}
    </div>
    <span class="message">{message}</span>
    <span class="spinner"></span>
    <span class="still sw-num" data-part="still" data-still={still ? 'shown' : 'none'}>{still}</span>
  </div>
  <div class="row1" data-part="row1">
    <span class="dot" data-part="dot" data-dot={data.stateDot}></span>
    <span class="label" data-part="label">{data.label}</span>
    <span class="time sw-num" data-part="time">{time[0]}<span class="seconds">{time[1]}</span>{time[2]}</span>
  </div>
  <div class="row2" data-part="row2">
    <span class="icons" data-part="icons" data-icons={data.classIcons.length}>{@render classIcon(icon(0))}{@render classIcon(icon(1))}{@render classIcon(icon(2))}</span>
    <span class="detail sw-num" data-part="detail">{data.detail}</span>
  </div>
</div>

<style>
  .sw-card {
    box-sizing: border-box;
    width: var(--sw-card-w);
    height: var(--sw-card-h);
    padding: var(--sw-card-pad);
    /* Nothing inside can change the card's size or reach outside it. */
    contain: strict;
    overflow: hidden;
    pointer-events: none;
    user-select: none;
    -webkit-user-select: none;
    border-radius: var(--sw-r-card);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline-strong);
    color: var(--sw-text);
    font-family: var(--sw-font);
  }

  .sw-card[data-snapped='true'] {
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1.5px var(--sw-accent);
  }

  .pic {
    position: relative;
    width: var(--sw-card-pic-w);
    height: var(--sw-card-pic-h);
    overflow: hidden;
    border-radius: var(--sw-card-pic-r);
    background: var(--sw-well);
  }

  .pic > * {
    display: none;
  }

  /* The frame is always laid out at the slot's size; while something else has the slot it is only not seen. */
  .pic > .frame {
    display: block;
    visibility: hidden;
  }

  .sw-card:is([data-state='event'], [data-state='cluster']) .pic[data-picture='frame'] > .behind {
    display: grid;
    place-items: center;
  }

  .behind .icon {
    width: 40px;
    height: 40px;
    stroke-width: 1.2;
  }

  .behind,
  .frame,
  .message {
    position: absolute;
    inset: 0;
  }

  .pic[data-picture='frame'] > .frame,
  .pic[data-picture='still'] > .frame {
    visibility: visible;
  }

  /* A still's words sit in a chip at the slot's foot, one line, inside the slot whatever their length. */
  .pic[data-picture='still'] > .still[data-still='shown'] {
    display: block;
  }

  .still {
    position: absolute;
    left: var(--sw-1);
    bottom: var(--sw-1);
    max-width: calc(100% - 2 * var(--sw-1));
    box-sizing: border-box;
    height: var(--sw-card-text-h);
    padding: 0 var(--sw-2);
    overflow: hidden;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    font-size: var(--sw-size-chip);
    line-height: var(--sw-card-text-h);
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .pic[data-picture='message'] > .message,
  .pic[data-picture='loading'] > .spinner {
    display: block;
  }

  .frame > :global(*) {
    display: block;
    width: 100%;
    height: 100%;
  }

  /* Likewise the card's own placeholder, for a card without the screen's picture. */
  .sw-card:is([data-state='event'], [data-state='cluster']) .frame > .placeholder {
    display: none;
  }

  .frame > .placeholder {
    width: var(--sw-6);
    height: var(--sw-6);
    margin: calc((var(--sw-card-pic-h) - var(--sw-6)) / 2) auto 0;
    fill: none;
    stroke: var(--sw-text-3);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
    opacity: 0.6;
  }

  .message {
    overflow: hidden;
    padding: 0 var(--sw-2);
    line-height: var(--sw-card-pic-h);
    text-align: center;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .message {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .sw-card[data-card-size='compact'] .message {
    font-size: var(--sw-size-chip);
  }

  .spinner {
    position: absolute;
    left: 50%;
    top: 50%;
    box-sizing: border-box;
    width: var(--sw-card-spinner);
    height: var(--sw-card-spinner);
    margin: calc(var(--sw-card-spinner) / -2);
    border: 2px solid var(--sw-hairline-strong);
    border-top-color: var(--sw-text);
    border-radius: 50%;
  }

  /* The spinner turns only while the card is up: a card gone down from a day loading leaves nothing running. */
  .sw-card[data-up='true'] .spinner {
    animation: sw-card-spin 0.8s linear infinite;
  }

  @keyframes sw-card-spin {
    to {
      transform: rotate(360deg);
    }
  }

  .row1,
  .row2 {
    display: flex;
    align-items: center;
    gap: var(--sw-card-inline-gap);
    overflow: hidden;
    white-space: nowrap;
  }

  .row1 {
    height: var(--sw-card-row1-h);
    margin-top: var(--sw-card-row1-gap);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
  }

  .row2 {
    height: var(--sw-card-row2-h);
    margin-top: var(--sw-card-row2-gap);
    font-size: var(--sw-size-chip);
    color: var(--sw-text-2);
  }

  .label,
  .time,
  .detail {
    display: block;
    height: var(--sw-card-text-h);
    overflow: hidden;
    line-height: var(--sw-card-text-h);
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .label {
    flex: 1 1 0;
    min-width: 0;
  }

  /* The words are whole: where they and the icons don't both fit, the last icons go (they wrap out of sight). */
  .detail {
    flex: none;
    max-width: 100%;
  }

  .time {
    flex: none;
    width: var(--sw-card-time-w);
    text-align: right;
  }

  /* What it is comes before the seconds in the compact card, whose dock has them in its own time. Neither it nor a time
     with AM or PM leaves room for the dot: the icons, or the words, say the same. */
  .sw-card[data-card-size='compact'] .seconds,
  .sw-card[data-card-size='compact'] .dot,
  .sw-card[data-time-format='12h'] .dot {
    display: none;
  }

  .sw-card[data-card-size='compact'] .time {
    width: var(--sw-card-time-w-short);
  }

  .sw-card[data-time-format='12h'] .time {
    width: var(--sw-card-time-w-12h);
  }

  .sw-card[data-card-size='compact'][data-time-format='12h'] .time {
    width: var(--sw-card-time-w-short-12h);
  }

  .sw-card[data-time-format='12h'] .row1 {
    gap: 2px;
  }

  .sw-card[data-time-format='12h']:is([data-state='event'], [data-state='cluster']) .label {
    font-size: var(--sw-size-chip);
  }

  .sw-card[data-card-size='compact'][data-time-format='12h']:is([data-state='event'], [data-state='cluster']) .label {
    font-size: var(--sw-size-micro);
  }

  .dot {
    flex: none;
    width: var(--sw-card-dot);
    height: var(--sw-card-dot);
    border-radius: 50%;
    background: transparent;
  }

  .dot[data-dot='recorded'] {
    background: var(--sw-text-3);
  }
  .dot[data-dot='sub'] {
    background: var(--sw-slow);
  }
  .dot[data-dot='live'] {
    background: var(--sw-live);
  }
  .dot[data-dot='person'] {
    background: var(--sw-person);
  }
  .dot[data-dot='vehicle'] {
    background: var(--sw-vehicle);
  }
  .dot[data-dot='animal'] {
    background: var(--sw-animal);
  }
  .dot[data-dot='camera'] {
    background: var(--sw-camera);
  }
  .dot[data-dot='left_object'] {
    background: var(--sw-left-object);
  }
  .dot[data-dot='unknown'] {
    background: var(--sw-unknown);
  }
  .dot[data-dot='motion'] {
    background: var(--sw-motion);
  }

  .sw-card[data-state='live'] .label {
    color: var(--sw-live);
  }

  .sw-card[data-state='gap'] .label,
  .sw-card[data-state='future'] .label,
  .sw-card[data-state='before-oldest'] .label,
  .sw-card[data-state='no-footage'] .label {
    color: var(--sw-text-3);
  }

  .icons {
    flex: 0 1 auto;
    min-width: 0;
    display: flex;
    flex-wrap: wrap;
    overflow: hidden;
    gap: var(--sw-card-icon-gap);
    height: var(--sw-card-icon);
  }

  .icons[data-icons='0'],
  .icon[data-cls='none'] {
    display: none;
  }

  .icon {
    flex: none;
    display: block;
    width: var(--sw-card-icon);
    height: var(--sw-card-icon);
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .icon g {
    display: none;
  }

  .icon[data-cls='person'] {
    color: var(--sw-person);
  }
  .icon[data-cls='vehicle'] {
    color: var(--sw-vehicle);
  }
  .icon[data-cls='animal'] {
    color: var(--sw-animal);
  }
  .icon[data-cls='camera'] {
    color: var(--sw-camera);
  }
  .icon[data-cls='left_object'] {
    color: var(--sw-left-object);
  }
  .icon[data-cls='unknown'] {
    color: var(--sw-unknown);
  }
  .icon[data-cls='motion'] {
    color: var(--sw-motion);
  }

  .icon[data-cls='person'] [data-glyph='person'],
  .icon[data-cls='vehicle'] [data-glyph='vehicle'],
  .icon[data-cls='animal'] [data-glyph='animal'],
  .icon[data-cls='camera'] [data-glyph='camera'],
  .icon[data-cls='left_object'] [data-glyph='left_object'],
  .icon[data-cls='unknown'] [data-glyph='unknown'],
  .icon[data-cls='motion'] [data-glyph='motion'] {
    display: inline;
  }

  @media (prefers-reduced-motion: reduce) {
    .sw-card[data-up='true'] .spinner {
      animation: none;
    }
  }
</style>
