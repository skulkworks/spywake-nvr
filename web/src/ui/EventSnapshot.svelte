<!--
  An event of a Disabled camera, shown without playback: its snapshot, the whole picture
  drawn whole, with the event's headline and time. The picture is asked for at the width its box needs in device
  pixels (`largeSnapshotWidth`): on a server with snapshots.main, past the snapshot's own 640 that makes and serves its
  main-stream rendition. While the server says it is being made, the snapshot's own picture is drawn and the
  rendition is asked for again a few times (`renditionRetryMs`), the picture on screen kept until the sharper one is
  decoded; an ask again that fails for now (no answer, 429, a server error) keeps the tries going (`renditionRetryAfter`). With no snapshot kept, or one whose
  picture answers 404, the class symbol stands in with "No picture was kept for this event." A picture the server
  cannot give now (a 503 while its store is away, no answer) says "Picture not available right now" and is asked for
  again: after a backoff, at the next change of health the mirror brings, and with Try again. An
  event that is no longer kept (`gone`) shows only "This event is no longer kept." Used by the disabled page and by
  the events browser's player.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import type { IncidentItem } from '../lib/sw/api';
  import { decodeBitmap, snapshotFetcher } from './events/thumbs';
  import { foundLaterLine } from './events/found-later';
  import { eventHeadline } from './events/list-model';
  import { classParents } from './events/filter';
  import ClassGlyph from './ClassGlyph.svelte';
  import {
    EVENT_GONE, eventPart, largeSnapshotWidth, NO_PICTURE, PICTURE_UNAVAILABLE, pictureBoxWidth, renditionRetryAfter, renditionRetryMs, SNAPSHOT_MAIN_CAPABILITY,
    snapshotFailure, snapshotRetryMs, type SnapshotState,
  } from './camera-page';
  import { useSession } from './session-context';
  import { testHook } from '../test-hooks';
  import StillCanvas from './StillCanvas.svelte';
  import type { StillBitmap } from './stills';
  import { classNames } from './tile-activity';
  import { primaryEventClass } from './timeline/track-events';
  import { formatDayLabel, formatTime } from './timeline/timezone';
  import { passFocus } from './pass-focus';

  let { item, lookup, showHeader = true }: {
    /** The event, once looked up. */
    item: IncidentItem | null;
    /** Where its lookup is: not asked, under way, found, or answered 404 (no longer kept). */
    lookup: 'idle' | 'loading' | 'found' | 'missing';
    /** The headline and time over the picture (the events player has its own header). */
    showHeader?: boolean;
  } = $props();

  const session = useSession();
  const recorder = session.recorder;
  const zones = session.zones;
  const health = session.health;

  let bitmap = $state.raw<StillBitmap | null>(null);
  let snapshot = $state<SnapshotState>('none');
  /** Raised to ask for the picture again; and how many times in a row the server could not give it. */
  let attempt = $state(0);
  let failures = 0;
  let shownFor: string | null = null;
  function retry() {
    // Not `disabled` meanwhile, which would drop the keyboard's focus.
    if (snapshot === 'retrying') return;
    attempt++;
  }

  /** The width the event's part has, and so the picture's box (`pictureBoxWidth`), in CSS px. */
  let available = $state(0);
  let windowHeight = $state(0);
  const main = $derived($recorder?.info.capabilities.includes(SNAPSHOT_MAIN_CAPABILITY) ?? false);
  const ask = $derived(item?.snapshot
    ? largeSnapshotWidth(item.snapshot.widths, pictureBoxWidth(available, windowHeight), window.devicePixelRatio || 1, main)
    : null);
  /** The widest settled width drawn for this snapshot (`pending` fallbacks only count as their own drawn width). */
  let drawnAsk = 0;
  let pending = $state(false);
  /** Whether a rendition retry fetch is currently in flight for this snapshot. */
  let retryingRendition = false;
  let renditionTries = 0;
  /** Raised to ask again for a rendition being made. */
  let again = $state(0);

  /** Shows `next` (or nothing) and closes what it replaces, once the canvas has the new one. */
  function show(next: StillBitmap | null) {
    const old = untrack(() => bitmap);
    bitmap = next;
    if (old && old !== next) old.close?.();
  }
  // Gone from the page: the picture on screen is closed.
  $effect(() => () => untrack(() => bitmap)?.close?.());

  $effect(() => {
    void attempt;
    void again;
    const ref = item?.snapshot ?? null;
    const width = ask;
    const same = (ref?.id ?? null) === shownFor;
    if (!same) {
      shownFor = ref?.id ?? null;
      failures = 0;
      renditionTries = 0;
      drawnAsk = 0;
      pending = false;
      retryingRendition = false;
    }
    if (!ref) {
      show(null);
      snapshot = 'none';
      return;
    }
    // A picture of this snapshot on screen stays there while a wider one is asked for; one as wide as asked is kept.
    // The rendition retry state belongs to the snapshot while it still needs a rendition, not to one requested width:
    // resizing during a held retry keeps the remaining retries and asks again at the new width.
    const drawn = same && untrack(() => bitmap) !== null;
    const wants = width ?? Infinity;
    if (drawn && drawnAsk >= wants) {
      retryingRendition = false;
      if (untrack(() => pending)) pending = false;
      return;
    }
    if (drawn && untrack(() => pending)) return;
    if (!drawn) {
      show(null);
      snapshot = same && untrack(() => snapshot) === 'unavailable' ? 'retrying' : 'loading';
    }
    let gone = false;
    let made: StillBitmap | null = null;
    const fetchSnapshot = snapshotFetcher(location.origin);
    void (async () => {
      try {
        const reply = await fetchSnapshot(ref.id, width ?? 1920, null);
        if (gone) return;
        if (!reply.ok) {
          if (!drawn) snapshot = snapshotFailure(reply.status);
          // An ask for a rendition being made that failed for now: the next try comes at its time,
          // the picture on screen kept.
          else {
            const retryable = (retryingRendition || drawnAsk < wants) && renditionRetryAfter(reply.status);
            retryingRendition = false;
            if (retryable) {
              const more = renditionRetryMs(renditionTries) !== null;
              pending = more;
              if (!more) drawnAsk = Infinity;
            } else {
              pending = false;
              drawnAsk = Infinity;
            }
          }
          return;
        }
        made = await decodeBitmap(reply.blob) as StillBitmap;
        if (gone) {
          made.close?.();
          return;
        }
        show(made);
        const madeWidth = made.width;
        made = null;
        snapshot = 'drawn';
        failures = 0;
        retryingRendition = false;
        if (reply.rendition === 'pending') {
          drawnAsk = Math.max(drawnAsk, madeWidth);
          const more = renditionRetryMs(renditionTries) !== null;
          pending = more;
          if (!more) drawnAsk = Infinity;
        } else {
          drawnAsk = Math.max(drawnAsk, wants, madeWidth);
          pending = false;
        }
      } catch {
        if (gone) return;
        if (!drawn) snapshot = snapshotFailure(null);
        else {
          const retryable = retryingRendition || drawnAsk < wants;
          retryingRendition = false;
          if (retryable) {
            const more = renditionRetryMs(renditionTries) !== null;
            pending = more;
            if (!more) drawnAsk = Infinity;
          }
        }
      }
    })();
    return () => {
      gone = true;
      made?.close?.();
    };
  });

  // The rendition being made: asked for again a few times, further apart, with the snapshot's own picture shown.
  $effect(() => {
    if (!pending) return;
    const delay = renditionRetryMs(renditionTries);
    if (delay === null) return;
    const timer = setTimeout(() => {
      renditionTries++;
      pending = false;
      retryingRendition = true;
      again++;
    }, delay);
    return () => clearTimeout(timer);
  });

  // The specs' view of the picture on screen: its decoded width, and whether its rendition is still being made.
  $effect(() => {
    const drawn = { width: bitmap?.width ?? 0, pending };
    if (__SW_TEST_HOOKS__) return testHook('swEventSnapshot', drawn);
  });

  // Not available now: asked for again after a backoff, or sooner when the mirror brings a change of health (a store
  // back, say), at most once every 2 s.
  $effect(() => {
    if (snapshot !== 'unavailable') return;
    const timer = setTimeout(retry, snapshotRetryMs(failures));
    failures++;
    const since = Date.now();
    let first = true;
    const unsubscribe = health.subscribe(() => {
      if (first) {
        first = false;
        return;
      }
      if (Date.now() - since >= 2_000) retry();
    });
    return () => {
      clearTimeout(timer);
      unsubscribe();
    };
  });

  const part = $derived(eventPart(lookup, snapshot));
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const names = $derived(classNames($recorder?.info.classes));
  const parents = $derived(classParents($recorder?.info.classes));
  const headline = $derived(item ? eventHeadline(item, names, parents, $zones) : '');
  const when = $derived(item ? `${formatDayLabel(item.start_us, session.serverNowUs(), timeZone)} ${formatTime(item.start_us, timeZone)}` : '');
  const foundLater = $derived(item ? foundLaterLine([item], timeZone) : null);
  const cls = $derived(item ? primaryEventClass(item, parents, names) : 'unknown');
</script>

<svelte:window bind:innerHeight={windowHeight} />

{#if part !== 'none'}
  <div class="event" data-disabled-event={part} bind:clientWidth={available}>
    {#if part === 'gone'}
      <p class="gone" data-event-gone>{EVENT_GONE}</p>
    {:else if item}
      {#if part === 'no-picture'}
        <div class="stand-in" data-event-no-picture>
          <ClassGlyph {cls} size={40} />
          <p>{NO_PICTURE}</p>
        </div>
      {:else if part === 'unavailable'}
        <div class="stand-in" data-event-picture-unavailable>
          <ClassGlyph {cls} size={40} />
          <p>{PICTURE_UNAVAILABLE}</p>
          <button type="button" class="btn" data-snapshot-retry aria-disabled={snapshot === 'retrying'}
            use:passFocus={['[data-player-previous]', '[data-player-next]', '[data-close-player]', '[data-see-events]', 'a.button']} onclick={retry}>Try again</button>
        </div>
      {:else}
        <div class="picture" class:shown={part === 'picture'} data-event-snapshot={item.snapshot?.id ?? ''}>
          <StillCanvas {bitmap} />
        </div>
      {/if}
      {#if showHeader}
        <p class="headline" data-event-headline>{headline}</p>
        <p class="when" data-event-when>{when}</p>
        {#if foundLater}<p class="when" data-event-found-later>{foundLater}</p>{/if}
      {/if}
    {/if}
  </div>
{/if}

<style>
  .event {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--sw-1);
    width: 100%;
  }

  .picture {
    width: 100%;
    max-width: 960px;
    aspect-ratio: 16 / 9;
    max-height: 50vh;
    background: #000;
    border-radius: var(--sw-r-card);
    overflow: hidden;
    opacity: 0;
    transition: opacity 160ms ease-out;
  }

  .picture.shown {
    opacity: 1;
  }

  .stand-in {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--sw-2);
    padding: var(--sw-4);
    color: var(--sw-text-2);
  }

  p {
    margin: 0;
  }

  .headline {
    margin-top: var(--sw-2);
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
  }

  .btn {
    min-height: var(--sw-hit-pointer);
    margin-top: var(--sw-2);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn[aria-disabled='true'] {
    opacity: 0.5;
    cursor: default;
  }

  .when,
  .gone {
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
  }

  @media (prefers-reduced-motion: reduce) {
    .picture {
      transition: none;
    }
  }
</style>
