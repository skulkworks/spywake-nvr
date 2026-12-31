<!--
  A camera's picture in Settings, as an image from this origin, refreshed every
  `every` milliseconds while it is up (0: once). It never opens live video.

  It is the camera's recent frame (`GET /cameras/{id}/frame`, loaded as an image): a
  picture from the camera's own video, the newest key picture of a stream that is sending, whether or not the camera
  is analysed. Nothing is asked for until the camera's health says the frame's stream is live. Each refresh loads
  into an image of its own, out of sight, and replaces the picture only once it has loaded; at
  most one look is on its way, and one not answered within `LOOK_DEADLINE_MS` is given up, its late answer ignored. The
  page never keeps a picture it can't vouch for: while the connection is down, access is being checked or the tab is
  hidden (or after a mirror reset, until the grants are read again), when the camera is Disabled or a look finds no
  frame (or fails), and when a shown frame hasn't been replaced within `FRAME_TRUST_MS`, the box is the empty frame
  with words saying why (`camera-frame.ts`), never an older picture. A thumbnail looked up once asks again after an answer without a frame,
  and again whenever its stream's state changes. A server on a computer with no decoder has no frames (no
  `cameras.frame`): the box is empty, with `empty` as its words when given.

  A thumbnail fills a 16:9 box, cropped. With `whole` (the zones and masks group and editor, where outlines are
  fractions of the camera's whole frame) the box takes the picture's proportions instead and the picture fills it
  exactly, never cropped: the camera's picture proportions (`display_aspect`, its own or the defaults', as the server
  uses them) when it has them, otherwise the picture's own width and height once it loads; the empty frame stays
  16:9. The box is as wide as it can be, and never taller than `--still-max-height` (from the page, 100vh when unset).
  What is drawn over it (`children`) covers the same box.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { itemIn } from '../mirror-items';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import {
    FRAME_TRUST_MS, LOOK_DEADLINE_MS, NO_FRAME_WORDS, frameStream, frameWanted, nextLook, noFrameWords, pausedWords, thumbnailAccess,
  } from './camera-frame';

  let { cameraId, disabled = false, every = 0, empty = null, whole = false, children }: {
    cameraId: string;
    disabled?: boolean;
    every?: number;
    /** The whole frame, in its own proportions, never cropped (outlines are drawn over it). */
    whole?: boolean;
    /**
     * Words in the empty frame in place of a Disabled camera's own; `''` leaves its frame without words (a row being
     * removed). On a server without frames, the words in every empty frame.
     */
    empty?: string | null;
    /** Drawn over the picture (or the empty frame), in its coordinates: zones and masks. */
    children?: import('svelte').Snippet;
  } = $props();

  /**
   * A thumbnail looked up once asks again this much after an answer without a frame, at most this many times in a row,
   * on the list and on a camera's page alike.
   */
  const RETRY_MS = 10_000;
  const RETRIES = 3;

  const session = useSession();
  const { recorder, connection, access, grants, health } = session;
  const frames = $derived($recorder?.info.capabilities.includes('cameras.frame') ?? false);
  let stopped = false;
  onDestroy(() => {
    stopped = true;
    clearTimeout(frameTimer);
    clearTimeout(trustTimer);
    clearTimeout(lookTimer);
  });

  /** Why the page can't vouch for a frame just now (connection, access, a hidden tab), or null. */
  const pausedWhy = $derived(pausedWords($connection.down, thumbnailAccess($access, $grants.ready), pageVisible()));

  // The frame. Each look is an image of its own, its address stamped new so the browser asks again (the server
  // decodes each key picture once, however many look): the one shown (`ready`) and at most one loading out of sight,
  // which takes its place only once it has loaded.
  type Picture = { src: string; ready: boolean };
  let pictures = $state<Picture[]>([]);
  let lastLook = 0;
  let frameOf: string | null = null;
  /**
   * Why no frame is shown: `waiting` for the first answer (no words), `missing` when the last look had none or the
   * camera is Disabled or its stream isn't live (its health says why), `stale` when the shown one was not replaced in
   * time.
   */
  let frameWhy = $state<'waiting' | 'missing' | 'stale'>('waiting');
  const shown = $derived(pictures.some((picture) => picture.ready));
  /** Hides a shown frame that isn't replaced within `FRAME_TRUST_MS`. */
  let trustTimer: ReturnType<typeof setTimeout> | undefined;
  /** Gives up the look on its way at `LOOK_DEADLINE_MS`. */
  let lookTimer: ReturnType<typeof setTimeout> | undefined;
  /** No frame in sight or on its way. */
  function dropFrames() {
    pictures = [];
    clearTimeout(trustTimer);
    clearTimeout(lookTimer);
  }
  /** Looks in a row without a frame, for the list's retries; a new look after this many is asked for again. */
  let frameMissed = 0;
  let frameLooks = $state(0);
  let frameTimer: ReturnType<typeof setTimeout> | undefined;
  /**
   * The state of the stream the frame comes from (null until the camera's health arrives). The frame is asked for only
   * while it is live, and again whenever it changes (the camera starts sending again), even by a thumbnail that had
   * stopped asking.
   */
  const streamState = $derived.by(() => {
    const now = $health.get(cameraId);
    return now ? frameStream(now).state : null;
  });

  $effect(() => {
    const id = cameraId;
    void frameLooks;
    clearTimeout(frameTimer);
    if (!frames) {
      dropFrames();
      return;
    }
    // Another camera's frame is never shown, not even while this one's is on its way.
    if (frameOf !== id) {
      frameOf = id;
      dropFrames();
      frameWhy = 'waiting';
      frameMissed = 0;
    }
    // A Disabled camera, or one whose stream isn't live (or not yet known to be), has no frame to ask for: the words
    // say why.
    if (!frameWanted(disabled, streamState)) {
      dropFrames();
      frameWhy = 'missing';
      return;
    }
    // While the page can't vouch for a picture none is kept, and none asked for; it asks again once it can.
    if (pausedWhy) {
      dropFrames();
      frameWhy = 'waiting';
      return;
    }
    // At most one look on its way: one still loading is kept rather than doubled (a browser doesn't cancel an image's
    // request when the image goes, and the server holds a look up to 5 s while its key picture is decoded, so looks
    // started on every change would fill the browser's few connections to the server). It has its deadline.
    if (untrack(() => pictures.some((picture) => !picture.ready))) return () => clearTimeout(frameTimer);
    lastLook = Math.max(Date.now(), lastLook + 1);
    const src = `/v0/cameras/${encodeURIComponent(id)}/frame?look=${lastLook}`;
    // The shown frame stays (until its trust runs out) beside the look loading out of sight.
    untrack(() => { pictures = [...pictures.filter((picture) => picture.ready), { src, ready: false }]; });
    clearTimeout(lookTimer);
    lookTimer = setTimeout(() => { if (!stopped) lookExpired(src); }, LOOK_DEADLINE_MS);
    return () => clearTimeout(frameTimer);
  });

  /** A look not answered by its deadline: given up (a late answer is ignored), and the next follows on the cadence. */
  function lookExpired(src: string) {
    if (!pictures.some((picture) => picture.src === src && !picture.ready)) return;
    pictures = pictures.filter((picture) => picture.src !== src);
    lookAgain(false);
  }

  /** A look's image loaded: it replaces the shown frame, trusted for `FRAME_TRUST_MS`. */
  function frameLoaded(src: string, event: Event) {
    if (!pictures.some((picture) => picture.src === src)) return;
    clearTimeout(lookTimer);
    pictures = [{ src, ready: true }];
    clearTimeout(trustTimer);
    trustTimer = setTimeout(() => {
      if (stopped) return;
      pictures = pictures.filter((picture) => !picture.ready);
      frameWhy = 'stale';
    }, FRAME_TRUST_MS);
    measure(event);
    lookAgain(true);
  }

  /** A look found no frame (409 no_frame or camera_disabled), failed, or gave an image the browser could not draw. */
  function frameFailed(src: string) {
    if (!pictures.some((picture) => picture.src === src)) return;
    dropFrames();
    frameWhy = 'missing';
    lookAgain(false);
  }

  /** After a look's answer: the next look, when there is one (`nextLook`). */
  function lookAgain(gotFrame: boolean) {
    frameMissed = gotFrame ? 0 : frameMissed + 1;
    const wait = nextLook(every, gotFrame, frameMissed, RETRY_MS, RETRIES);
    clearTimeout(frameTimer);
    if (wait !== null) frameTimer = setTimeout(() => { if (!stopped) frameLooks++; }, wait);
  }

  /**
   * The empty frame's words. A Disabled camera's (the caller's, when given); why the page can't vouch
   * for a picture; nothing while the first look is on its way; that the shown one wasn't replaced in time; or why
   * there is no frame, from the camera's health. On a server without frames, the caller's.
   */
  const words = $derived.by(() => {
    if (!frames) return empty;
    if (shown) return null;
    if (disabled) return empty ?? NO_FRAME_WORDS.disabled;
    if (pausedWhy) return pausedWhy;
    if (frameWhy === 'waiting') return null;
    if (frameWhy === 'stale') return NO_FRAME_WORDS.stale;
    return noFrameWords(false, $health.get(cameraId));
  });

  // The whole frame's proportions: the camera's picture proportions when it has them, else the picture's own.
  const { entries } = session;
  /** The camera's `display_aspect` as the server uses it: its own value, else the defaults' (null: none set). */
  const aspect = $derived.by((): string | null => {
    if (!whole) return null;
    const own: unknown = itemIn($entries, 'camera_analysis', cameraId)?.value.display_aspect;
    if (typeof own === 'string') return own;
    const defaults: unknown = itemIn($entries, 'analysis')?.value.defaults.display_aspect;
    return typeof defaults === 'string' ? defaults : null;
  });
  /** The picture's own width over height, once it has loaded. */
  let natural = $state<number | null>(null);
  function measure(event: Event) {
    const img = event.currentTarget as HTMLImageElement;
    natural = img.naturalWidth > 0 && img.naturalHeight > 0 ? img.naturalWidth / img.naturalHeight : null;
  }
  const ratio = $derived.by(() => {
    const match = aspect ? /^(\d+):(\d+)$/.exec(aspect) : null;
    if (!shown) return 16 / 9;
    if (match && Number(match[1]) > 0 && Number(match[2]) > 0) return Number(match[1]) / Number(match[2]);
    return natural ?? 16 / 9;
  });
</script>

<span class="still" class:whole style:--ratio={whole ? ratio : undefined} data-camera-still={shown ? 'picture' : 'empty'} data-picture-from={frames ? 'frame' : 'none'} data-still-of={cameraId}>
  <span class="frame">
    <!-- A look on its way loads out of sight: it replaces the shown frame only once it has loaded. -->
    {#each pictures as picture (picture.src)}
      <img src={picture.src} alt="" draggable="false" class:waiting={!picture.ready} onerror={() => frameFailed(picture.src)}
        onload={(event) => frameLoaded(picture.src, event)} />
    {/each}
    {#if !shown && words}
      <span class="empty" data-still-empty>{words}</span>
    {/if}
  </span>
  {#if children}<span class="over">{@render children()}</span>{/if}
</span>

<style>
  .still {
    position: relative;
    display: block;
    aspect-ratio: 16 / 9;
    overflow: hidden;
    border-radius: inherit;
  }

  /* What is drawn over the whole frame may reach past it (a handle on a point at the edge). */
  .still.whole {
    overflow: visible;
    aspect-ratio: var(--ratio);
    width: min(100%, calc(var(--still-max-height, 100vh) * var(--ratio)));
    margin-inline: auto;
  }

  .frame {
    position: absolute;
    inset: 0;
    overflow: hidden;
    border-radius: inherit;
    background: #1a1c20;
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
    /* The words in the empty frame measure the frame: a list thumbnail is a few words wide. */
    container: still-frame / size;
  }

  img {
    position: absolute;
    inset: 0;
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  img.waiting {
    visibility: hidden;
  }

  /* The whole frame fills the box exactly: the box already has its proportions. */
  .whole img {
    object-fit: fill;
  }

  .empty {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sw-4);
    text-align: center;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  @container still-frame (width < 160px) {
    .empty {
      padding: 3px 4px;
      font-size: var(--sw-size-micro);
      line-height: 1.15;
    }
  }

  @container still-frame (width < 90px) {
    .empty {
      padding: 2px;
      font-size: 9px;
      line-height: 1.1;
    }
  }

  .over {
    position: absolute;
    inset: 0;
  }
</style>
