<!--
  One event row, the same in the camera's events list and on the Events screen, as in the native apps: a
  picture cut to the subject with the length on it (88 × 50; 80 × 45 in a camera's own list), the title with the start
  time at the right, then the camera with "Now" and "3 clips" at the right (a grouped row: one camera's incidents
  less than a minute apart, with the whole span). Chips name only the classes the title leaves out: on a line of their
  own, or in a camera's own list in the camera's place. The thumbnail is
  the row's best snapshot at the stored width that fits the slot in device pixels (its subject crop when it has one,
  16:9 like the slot, so it fills it; the whole picture when it has none or the server turns the crop down),
  fetched once the row is near the view of the list that scrolls (`data-thumb-root`) and kept in the session's
  ThumbnailCache by snapshot ID, crop and width; it is drawn on a canvas (the page's policy allows no blob or data images), again when the slot's size or the
  device pixel ratio changes, and the class symbol stays until it is drawn or when there is none.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import ClassGlyph from './ClassGlyph.svelte';
  import type { OpenRowMenu } from './EventRowMenu.svelte';
  import { activeDurationText, browserRowName, clipsText, type EventRow } from './events';
  import { untitledTags } from './events/browser';
  import { thumbChoice, type ThumbCrop, type ThumbnailCache, type ThumbPicture } from './events/thumbs';

  interface Props {
    row: EventRow;
    selected: boolean;
    /** The row is in its camera's own list, which names no camera: a smaller picture, and the chips in the name's place. */
    own?: boolean;
    /** Server time for an active event's counting length. */
    nowUs: number;
    /** Shown under the title; none on a single camera's list. */
    cameraName?: string | null;
    /** The camera is Disabled: a muted Disabled chip after its name, and "camera disabled" at the end of the row's name. */
    cameraDisabled?: boolean;
    /** The event's day under its time, in a list that isn't in order of time (what a search found). */
    day?: string | null;
    /** A line under the row's others: where the row is all an event has of its details. */
    note?: string | null;
    thumbs: ThumbnailCache | null;
    onpick: (row: EventRow) => void;
    /** Double-click: the browser opens the camera view. */
    onopen?: (row: EventRow) => void;
    /** A right click, or the menu key: the list opens the row's menu there. */
    onmenu?: (menu: OpenRowMenu) => void;
  }

  let { row, selected, own = false, nowUs, cameraName = null, cameraDisabled = false, day = null, note = null, thumbs, onpick, onopen, onmenu }: Props = $props();

  let slot: HTMLSpanElement;
  let canvas: HTMLCanvasElement;
  type ThumbState = 'none' | 'waiting' | 'loading' | 'shown' | 'missing';
  let thumbState = $state<ThumbState>('none');
  let askedWidth = $state(0);
  let askedCrop = $state<ThumbCrop>(null);
  /** Counts crops the server turned down for this row: each asks again, for the whole picture. */
  let cropRefused = $state(0);
  /** The row has come within 240 px of its list's view (it stays so: a picture asked for is kept). */
  let near = $state(false);
  /** The slot's drawn size in CSS pixels (it has no border or padding), and the screen's device pixels per CSS pixel: a change draws again. One observer and one media query for every row. */
  let slotBox = $state.raw<DOMRectReadOnly>();
  const slotWidth = $derived(slotBox?.width ?? 0);
  const slotHeight = $derived(slotBox?.height ?? 0);
  const ratio = $derived(devicePixelRatio.current || 1);

  // The best snapshot among the row's clips (`groupSnapshot`).
  const snapshot = $derived(row.snapshot);
  // A mirror update gives the row a new object with the same snapshot: only a new snapshot loads again.
  const snapshotKey = $derived(snapshot ? `${snapshot.id}|${snapshot.widths.join(',')}|${snapshot.subject?.widths.join(',') ?? ''}` : '');

  // Near the view: the root is the list that scrolls (`data-thumb-root`), so the margin reaches past its clipped edge,
  // not the window's. Only rows near the list's view ask: a page of 100 rows does not mean 100 requests at once.
  $effect(() => {
    const root = slot.closest<HTMLElement>('[data-thumb-root]');
    const watch = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      watch.disconnect();
      near = true;
    }, { root, rootMargin: '240px 0px' });
    watch.observe(slot);
    return () => watch.disconnect();
  });

  function draw(picture: ThumbPicture, drawnWidth: number, drawnHeight: number, scale: number): boolean {
    const width = Math.max(1, Math.round(drawnWidth * scale));
    const height = Math.max(1, Math.round(drawnHeight * scale));
    canvas.width = width;
    canvas.height = height;
    const context = canvas.getContext('2d');
    if (!context) return false;
    // Cover the slot from the picture's middle, never stretched: a subject crop is 16:9 within a pixel and fills it
    // whole; a whole picture of another aspect loses a little at two edges.
    const fit = Math.max(width / picture.width, height / picture.height);
    const sw = width / fit;
    const sh = height / fit;
    try {
      context.drawImage(picture as unknown as CanvasImageSource, (picture.width - sw) / 2, (picture.height - sh) / 2, sw, sh, 0, 0, width, height);
      return true;
    } catch {
      return false;
    }
  }

  // Asks for the picture once the row is near, at the stored width for the slot's size in device pixels, and draws it
  // again whenever that size or the ratio changes (from the cache when it is there).
  $effect(() => {
    void snapshotKey;
    void cropRefused;
    const snap = untrack(() => snapshot);
    const cache = thumbs;
    if (!snap || !cache) {
      thumbState = 'none';
      return;
    }
    // A better snapshot for an active event replaces the one shown when it is drawn, not before.
    if (!near || slotWidth <= 0) {
      if (untrack(() => thumbState) !== 'shown') thumbState = 'waiting';
      return;
    }
    const drawnWidth = slotWidth;
    const drawnHeight = slotHeight;
    const scale = ratio;
    // The subject crop when the snapshot has one, unless the server turned it down: then the whole picture.
    let ask = thumbChoice(snap, drawnWidth, scale);
    if (ask.crop && cache.missing(snap.id, ask.width, ask.crop)) ask = thumbChoice(snap, drawnWidth, scale, true);
    const { width, crop } = ask;
    askedWidth = width;
    askedCrop = crop;
    const ready = cache.peek(snap.id, width, crop);
    if (ready) {
      thumbState = draw(ready, drawnWidth, drawnHeight, scale) ? 'shown' : 'missing';
      return;
    }
    if (cache.missing(snap.id, width, crop)) {
      thumbState = 'missing';
      return;
    }
    if (untrack(() => thumbState) !== 'shown') thumbState = 'loading';
    let gone = false;
    void cache.get(snap.id, width, crop, untrack(() => row.cameraId)).then((picture) => {
      if (gone) return;
      if (!picture && crop && cache.missing(snap.id, width, crop)) {
        cropRefused++;
        return;
      }
      thumbState = picture && draw(picture, drawnWidth, drawnHeight, scale) ? 'shown' : 'missing';
    });
    return () => { gone = true; };
  });

  // A finger held still gives this event too where the browser has it, and a finger that scrolls doesn't, so nothing here holds up scrolling.
  function openMenu(event: MouseEvent & { currentTarget: HTMLElement }) {
    if (!onmenu) return;
    event.preventDefault();
    const box = event.currentTarget.getBoundingClientRect();
    // From the keyboard there is no place: then it opens on the row.
    const at = event.clientX === 0 && event.clientY === 0 ? { x: box.left + box.width / 2, y: box.top + box.height / 2 } : { x: event.clientX, y: event.clientY };
    onmenu({ id: row.id, at, opener: event.currentTarget });
  }

  const durationText = $derived(row.active ? activeDurationText(row.startUs, nowUs) : row.durationText);
  const clips = $derived(clipsText(row));
  const chips = $derived(untitledTags(row));
</script>

{#snippet chipList()}
  <span class="tags" data-row-tags>
    {#each chips as tag, idx (`${tag.cls}-${tag.label}-${idx}`)}
      <span class="tag cls-{tag.cls}"><i aria-hidden="true"></i>{tag.label}</span>
    {/each}
  </span>
{/snippet}

<button
  type="button"
  class="ev"
  class:own
  class:selected
  class:fresh={row.fresh}
  data-event-row={row.id}
  data-camera={row.cameraId}
  data-selected={selected ? 'true' : 'false'}
  data-active={row.active ? 'true' : 'false'}
  data-fresh={row.fresh ? 'true' : 'false'}
  data-clips={row.clipCount}
  aria-pressed={selected}
  data-camera-disabled={cameraDisabled ? 'true' : undefined}
  aria-label={`${browserRowName(row, cameraName, cameraDisabled)}${day ? `, ${day}` : ''}${note ? `. ${note}` : ''}`}
  onclick={() => onpick(row)}
  ondblclick={onopen ? () => onopen(row) : undefined}
  oncontextmenu={openMenu}
>
  <span
    class="thumb"
    bind:this={slot}
    bind:contentRect={slotBox}
    aria-hidden="true"
    data-thumb={thumbState}
    data-thumb-snapshot={snapshot?.id ?? ''}
    data-thumb-width={askedWidth || ''}
    data-thumb-crop={askedCrop ?? ''}
  >
    <canvas class="pic" class:shown={thumbState === 'shown'} bind:this={canvas}></canvas>
    {#if thumbState !== 'shown'}<ClassGlyph cls={row.primaryClass} />{/if}
    <span class="dur" data-row-duration>{durationText}</span>
  </span>
  <span class="txt">
    <span class="line">
      <span class="hl" data-row-headline>{row.headline}</span>
      <span class="time" data-row-time>{row.timeText}</span>
    </span>
    {#if !own || chips.length || cameraDisabled || row.active || clips || day}
      <span class="line meta" data-row-meta>
        {#if !own}<span class="cam" data-row-camera>{cameraName ?? ''}</span>{:else if chips.length}{@render chipList()}{/if}
        {#if cameraDisabled}<span class="off-chip" data-row-disabled>Disabled</span>{/if}
        {#if row.active || clips || day}
          <span class="end">
            {#if row.active}<span class="now" data-row-now><i aria-hidden="true"></i>Now</span>{/if}
            {#if clips}<span data-row-clips>{clips}</span>{/if}
            {#if day}<span data-row-day>{day}</span>{/if}
          </span>
        {/if}
      </span>
    {/if}
    {#if !own && chips.length}{@render chipList()}{/if}
    {#if note}<span class="note" data-row-note>{note}</span>{/if}
  </span>
</button>

<style>
  .ev {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 10px;
    align-items: center;
    width: 100%;
    padding: var(--sw-3) var(--sw-5) var(--sw-3) 10px;
    border: 0;
    border-left: 2px solid transparent;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .ev:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .ev.selected {
    background: var(--sw-accent-tint);
    border-left-color: var(--sw-accent);
  }

  .ev.selected:is(:hover, :focus-visible) { background: var(--sw-accent-tint-hover); }

  .ev.fresh {
    animation: sw-ev-new var(--sw-t-new-wash) var(--sw-ease-out);
  }

  @keyframes sw-ev-new {
    from { background: var(--sw-ev-new-wash); }
  }

  .thumb {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    width: var(--sw-ev-thumb-w);
    height: var(--sw-ev-thumb-h);
    flex: none;
    border-radius: 6px;
    overflow: hidden;
    background: var(--sw-raised);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .ev.own .thumb {
    width: var(--sw-ev-thumb-w-own);
    height: var(--sw-ev-thumb-h-own);
  }

  .pic {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    opacity: 0;
    transition: opacity var(--sw-t-micro) var(--sw-ease-out);
  }

  .pic.shown {
    opacity: 1;
  }

  .dur {
    position: absolute;
    right: 3px;
    bottom: 3px;
    padding: 0 4px;
    border-radius: 3px;
    background: var(--sw-ev-dur-bg);
    color: var(--sw-text);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    line-height: 15px;
  }

  .txt {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 2px;
  }

  .line {
    display: flex;
    align-items: baseline;
    gap: var(--sw-4);
    min-width: 0;
  }

  .hl,
  .cam {
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .hl {
    flex: 1;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .time {
    flex: none;
    font-size: var(--sw-size-caption);
    color: var(--sw-text);
    font-variant-numeric: tabular-nums;
  }

  .meta {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  .note {
    font-size: var(--sw-size-caption);
    line-height: 1.35;
    color: var(--sw-text-2);
  }

  .end {
    flex: none;
    display: inline-flex;
    gap: var(--sw-4);
    margin-left: auto;
    white-space: nowrap;
  }

  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-2);
    min-width: 0;
  }

  .tag,
  .now {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .tag {
    padding: 0 5px;
    border-radius: 4px;
    background: color-mix(in srgb, currentColor 16%, transparent);
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-semibold);
    line-height: 17px;
  }

  /* The Disabled camera's chip: neutral, in the muted text colour, never a class colour. */
  .off-chip {
    flex: none;
    padding: 0 5px;
    border: 1px solid var(--sw-hairline-strong);
    border-radius: 4px;
    color: var(--sw-text-3);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-semibold);
    line-height: 14px;
  }

  .tag i,
  .now i {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }

  .now {
    color: var(--sw-live);
    font-weight: var(--sw-weight-semibold);
  }

  .now i {
    animation: sw-now-pulse var(--sw-t-now-pulse) ease-in-out infinite;
  }

  @keyframes sw-now-pulse {
    50% { opacity: 0.35; }
  }

  .cls-person { color: var(--sw-person); }
  .cls-vehicle { color: var(--sw-vehicle); }
  .cls-animal { color: var(--sw-animal); }
  .cls-camera { color: var(--sw-camera); }
  .cls-left_object { color: var(--sw-left-object); }
  .cls-motion { color: var(--sw-motion); }
  .cls-unknown { color: var(--sw-unknown); }

  @media (prefers-reduced-motion: reduce) {
    .ev.fresh,
    .now i {
      animation: none;
    }
  }
</style>
