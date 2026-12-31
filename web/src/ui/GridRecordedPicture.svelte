<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { Profile } from '../lib/sw/api';
  import { DecoderPressure } from '../lib/sw/stream-choice';
  import { betterStream, gridRecordedProfile, PICTURE_STAYS, type GridArchive, type GridArchiveStreams, type GridFrame, type GridRead, type GridStill } from './grid-archive';
  import GridTimedPicture from './GridTimedPicture.svelte';
  import { samePlace, type TilePlace } from '../lib/sw/decoder';
  import { partBox, type PictureBox } from './tile-picture';
  import { SEC_US } from './timeline/units';

  let { archive, id, timeUs, streams, playing, player, keepFrame, scrubbing, picture, place, timeZone, subSize, showStream, onmarked }: {
    archive: GridArchive;
    id: string;
    timeUs: number;
    streams: GridArchiveStreams | 'waiting' | 'denied';
    playing: boolean;
    player: boolean;
    keepFrame: boolean;
    scrubbing: boolean;
    subSize?: { width?: number | null; height?: number | null };
    showStream: boolean;
    /** Where the whole picture goes in the tile, and what the tile's canvas is to hold of it. */
    picture: PictureBox;
    place: TilePlace;
    timeZone: string;
    /** Whether something stands at the tile's top: the stream's name, or a still's time. */
    onmarked?: (marked: boolean) => void;
  } = $props();

  const SETTLE_MS = 250;
  const pressure = new DecoderPressure();
  let limited = $state(false);
  const sub = $derived(subSize?.width && subSize.height ? { width: subSize.width, height: subSize.height } : undefined);
  const profile = $derived(scrubbing || streams === 'denied' || streams === 'waiting' || (playing && !player) ? undefined
    : gridRecordedProfile(streams, place.picture, sub, limited));
  const seekKey = $derived(playing ? null : timeUs);
  /** One canvas and the recorded picture, or the playback, read onto it. */
  class Read {
    /** What the canvas holds: it follows the tile until `done`, and then stays as drawn. */
    place: TilePlace;
    /** Its lane is closed: nothing draws on the canvas again. */
    done = $state(false);
    /** The canvas may not hold all of `place`. */
    partial = false;
    lane?: GridRead;
    readonly abort = new AbortController();
    readonly profile: Profile;
    readonly at: number;
    readonly playing: boolean;
    readonly start?: GridFrame;
    /** It reads the picture on screen again, which stays if this one can't be had. */
    readonly again: boolean;
    constructor(profile: Profile, at: number, playing: boolean, place: TilePlace, start?: GridFrame, again = false) {
      this.place = $state.raw(place);
      this.profile = profile;
      this.at = at;
      this.playing = playing;
      this.start = start;
      this.again = again;
    }
  }
  let pending = $state.raw<Read | null>(null);
  let shown = $state.raw<{ read: Read; frame: GridFrame } | null>(null);
  let result = $state.raw<GridStill | null>(null);
  let backup = $state(false);
  const source = $derived(backup && streams === 'sub-main' && profile ? (profile === 'main' ? 'sub' : 'main') : profile);
  const displayed = $derived(shown && (!playing || shown.read !== pending || Math.abs(shown.frame.at - timeUs) <= SEC_US) ? shown : null);
  /** The time of the still shown where there is no footage, or null. */
  let stillAt: number | null = null;
  let stamped = $state(false);
  // Only when it changes: the picture itself is asked for (`onScreen`), so a playing tile tells nobody of each one.
  const marked = $derived(displayed ? showStream : stamped);
  $effect(() => { onmarked?.(marked); });
  $effect(() => () => onmarked?.(false));
  /** The picture on screen now, for the camera's text on it, or null for none. */
  export function onScreen(): { readonly at: number; readonly stream?: Profile } | null {
    return displayed ? { at: displayed.frame.at, stream: displayed.read.profile } : stillAt === null ? null : { at: stillAt };
  }
  const canvases = $derived([...new Set([shown?.read, pending].filter((read): read is Read => Boolean(read)))]);
  // A paused picture on screen whose lane is closed cannot be drawn again: it keeps its place in the whole picture, and only
  // a better one takes over from it (`betterStream`), read once the tile has settled. Not while another read is on its way,
  // which follows the tile itself. A stream that gave no picture isn't asked again: for this moment where it has no footage
  // (`place` null), for the same place otherwise.
  let refusals = $state.raw<readonly { stream: Profile; place: TilePlace | null }[]>([]);
  const reading = $derived(pending !== null && !pending.done);
  const again = $derived(!playing && !reading && profile && streams !== 'denied' && streams !== 'waiting' && shown?.read.done
    ? betterStream(shown.read, place, streams, profile,
      refusals.filter((refusal) => !refusal.place || samePlace(refusal.place, place)).map(({ stream }) => stream))
    : null);
  $effect(() => {
    void place;
    const stream = again;
    if (!stream) return;
    const timer = setTimeout(() => {
      if (shown) begin(new Read(stream, keepFrame ? shown.frame.at : shown.read.at, false, place, undefined, true));
    }, SETTLE_MS);
    return () => clearTimeout(timer);
  });
  const note = $derived(streams === 'denied' ? 'No playback access'
    : result?.kind === 'unavailable' ? 'Picture unavailable' : playing ? 'No picture near this time' : 'No footage here');

  $effect.pre(() => {
    void profile;
    void seekKey;
    backup = false;
  });
  $effect.pre(() => {
    void seekKey;
    refusals = [];
  });

  function begin(read: Read) {
    drop();
    pending = read;
  }
  function drop(leaving = false) {
    if (!pending) return;
    pending.abort.abort(!leaving && shown?.read === pending ? PICTURE_STAYS : undefined);
    pending.done = true;
    pending = null;
  }
  onDestroy(() => drop(true));

  $effect(() => {
    const at = seekKey ?? untrack(() => timeUs);
    const stream = source;
    const retain = keepFrame;
    untrack(() => {
      result = null;
      const previous = shown;
      if (!stream || (!playing && !retain && previous?.read.at !== at)) shown = null;
      if (!stream) {
        drop();
        return;
      }
      if (!playing && shown) {
        // The picture for this moment is there: whatever takes over from it is read above. A player stops at its last one.
        if (pending?.playing) drop();
        return;
      }
      const start = playing && previous?.read.profile === stream && (retain || !previous.read.playing)
        ? previous.frame : undefined;
      begin(new Read(stream, at, playing, place, start));
    });
  });

  // Before the canvas's box is drawn, so that the box and what the worker is told are of the same place.
  $effect.pre(() => {
    const now = place;
    const read = pending;
    untrack(() => {
      if (!read || read.done || read.place === now) return;
      read.place = now;
      read.lane?.place(now);
    });
  });

  function attach(canvas: HTMLCanvasElement, read: Read) {
    return untrack(() => {
      pressure.resetSample();
      read.lane = archive.read(canvas, id, read.profile, () => read.playing ? timeUs : read.at,
        read.playing, read.abort.signal, (still) => {
          if (still.kind !== 'picture' || !read.playing) read.done = true;
          if (still.kind === 'picture') {
            read.partial = still.partial === true;
            shown = { read, frame: still };
            return;
          }
          if (!read.playing) refusals = [...refusals, { stream: read.profile, place: still.kind === 'missing' ? null : read.place }];
          // The picture on screen could not be read again: it stays.
          if (read.again && shown) {
            if (pending === read) pending = null;
          }
          else if (read.profile === profile && streams === 'sub-main') backup = true;
          else {
            shown = null;
            result = still;
          }
        }, (now, frames, misses) => {
          if (streams === 'sub-main' && (read.profile === 'main' || limited) && pressure.observe(now, frames, misses)) {
            limited = pressure.limited;
          }
        }, () => read.place, read.start, picture.width * picture.height);
    });
  }
</script>

{#if streams !== 'denied' && streams !== 'waiting' && displayed === null && (playing || !profile || result)}
  <GridTimedPicture {archive} {id} {timeUs} {playing} {scrubbing} {picture} {timeZone} fallback={note}
    onpicture={(at, stamp) => { stillAt = at; stamped = stamp; }} />
{:else if streams === 'denied'}
  <span class="note" id="grid-footage-{id}">{note}</span>
{/if}
{#if showStream && displayed}
  <span class="stream" data-readout-profile={displayed.read.profile}>{displayed.read.profile === 'main' ? 'Main' : 'Sub'}</span>
{/if}
{#each canvases as read (read)}
  {@const box = partBox(picture, read.place.view)}
  <canvas
    class:shown={displayed?.read === read}
    {@attach (canvas) => attach(canvas, read)}
    style:left="{box.left}px"
    style:top="{box.top}px"
    style:width="{box.width}px"
    style:height="{box.height}px"
    data-grid-player={playing && pending === read ? read.profile : undefined}
    data-recorded-picture={displayed?.read === read ? displayed.frame.at : undefined}
    aria-hidden="true"
  ></canvas>
{/each}

<style>
  canvas {
    position: absolute;
    display: block;
    object-fit: cover;
    visibility: hidden;
    pointer-events: none;
  }

  canvas.shown { visibility: visible; }

  .stream {
    position: absolute;
    z-index: 1;
    top: 5px;
    right: 5px;
    padding: 3px 5px;
    border-radius: 4px;
    background: #000b;
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
  }

  .note {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: var(--sw-text-3);
    font-size: var(--sw-size-caption);
  }
</style>
