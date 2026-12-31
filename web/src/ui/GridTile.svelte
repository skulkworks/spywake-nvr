<script lang="ts">
  // One camera in the grid: a link to its view, placed absolutely at the box the grid model gave it.
  // The picture sits under the name and, when the camera isn't live, its state in words. Live activity can add a class chip and outline.
  import { untrack } from 'svelte';
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import type { CatalogCamera } from './cameras';
  import type { FramePosition } from './grid';
  import type { GridPictures } from './grid-pictures';
  import type { PlacedTile } from './grid-screen';
  import type { GridArchive, GridArchiveStreams } from './grid-archive';
  import GridRecordedPicture from './GridRecordedPicture.svelte';
  import { applePlatform, pressModifiers } from './picture-gestures';
  import { keepZoom, type Selection } from './picture-zoom';
  import { navigate } from './router';
  import type { ViewFigures } from './readout';
  import { ACTIVITY_COLOUR, activitySpoken, activityWords, type TileActivity } from './tile-activity';
  import type { SavedPicture } from './saved-pictures';
  import { pageVisible } from './page-visible';
  import { partBox, pictureBox, shownPart, tilePlace } from './tile-picture';
  import { TileSelect } from './tile-select';
  import { DETAIL_WIDTH_PX, PATIENCE_MS, type TileState } from './tile-state';
  import type { TileArrange } from './grid-arrange';
  import type { TextConfig, TextFrame } from '../lib/sw/text-overlay-format';
  import type { StreamsHealth } from './grid-pictures';
  import { ICONS } from './grid-icons';
  import { isTalking } from './talk';
  import { everyLook, TILE_TEXT_BAND, TileText, tileTextArea } from './tile-text';

  let { camera, box, href, numberKey, state: tileState, archive, timeUs, playing, player, keepFrame, scrubbing, subSize, showRecordedStream, timeZone, streams, stale, activity, pictures, minShown, pictured, saved, savedOld, readout, frame, aspect, lit, arrange, text = null, health, clockOffsetMs = 0, talker = null }: {
    camera: CatalogCamera;
    box: PlacedTile;
    href: string | null;
    archive: GridArchive | null;
    timeUs: number | null;
    playing: boolean;
    player: boolean;
    keepFrame: boolean;
    scrubbing: boolean;
    subSize?: { width?: number | null; height?: number | null };
    showRecordedStream: boolean;
    timeZone: string;
    streams: GridArchiveStreams | 'waiting' | 'denied';
    /** The key that opens this camera (1 to 9, 0), shown while hovering; null after the tenth tile. */
    numberKey: string | null;
    /** Null while not signed in (behind the sheet): no dot, no words, no sheen. */
    state: TileState | null;
    /** The server is out of reach: the last picture stays, dimmed and grey; `state` gives its age. */
    stale: boolean;
    /** What is seen on the camera now; null when nothing is, or while the setting is off or not signed in. */
    activity: TileActivity | null;
    /** The grid's live pictures; null while not signed in, when the tile has no canvas at all. */
    pictures: GridPictures | null;
    /** The least of either side of the picture in view (`leastShownIn`): 1 shows it whole, 0 covers the tile. */
    minShown: number;
    /** Whether this camera's first picture has been drawn: the canvas shows from then on and the sheen goes. */
    pictured: boolean;
    /** The picture shown until the live one is there: the last of this page, or the server's recent frame. */
    saved: SavedPicture | null;
    /** It is too old to stand for the camera: dimmed and grey. */
    savedOld: boolean;
    /** The performance readout's figures while it is on and this tile is playing; null for no panel at all. */
    readout: ViewFigures | null;
    /** The saved frame position, for a tile whose picture is cropped; null when none is saved (centred). */
    frame: FramePosition | null;
    /** The picture's proportions (width ÷ height). */
    aspect?: number;
    /** The pointer is over this camera's row in the all-cameras timeline: the tile lights up. */
    lit: boolean;
    /** While the grid is arranged: the tile never opens, and shows its grip and size button (`TileArrange`). */
    arrange: TileArrange | null;
    /** The camera's text, or null while it isn't shown on this device. */
    text?: TextConfig | null;
    /** The camera's streams, for what its text says of them. */
    health?: StreamsHealth;
    /** The server's clock minus this device's. */
    clockOffsetMs?: number;
    /** Who is talking through this camera now; null when nobody is, at a recorded time and while arranging. */
    talker?: string | null;
  } = $props();

  // A tile is made for one camera and kept for it (the grid's tiles are keyed by ID), so the ID never changes here.
  const id = untrack(() => camera.id);
  // Where the whole picture goes: the tile's own box, fitted inside it, or for a framed span or in Fill covering it at the
  // frame position, however far it reaches outside. The stream is chosen by this size, after filling.
  const picture = $derived(pictureBox(box.w, box.h, { cs: box.cs, rs: box.rs }, frame, aspect, minShown));
  // The part of it in view, null for all of it. The canvas holds that part alone, so it is never larger than the tile; the
  // boxes keep their labels inside it and put a notch on its edge for an object outside it.
  const part = $derived(shownPart(picture, box.w, box.h));
  const canvasBox = $derived(partBox(picture, part));
  const place = $derived(tilePlace(picture, part, devicePixelRatio.current ?? 1));
  const framing = $derived(arrange?.framing === true);
  $effect(() => { pictures?.setPlace(id, place, framing); });

  // The canvas is handed to this tile's live view once, when it is placed; the view lives until the canvas goes.
  // Nothing here is followed: a rename, a new box or new health never hands it over again.
  function attachPicture(canvas: HTMLCanvasElement) {
    return untrack(() => {
      const tile = canvas.closest('a.tile');
      return tile ? pictures?.attach(id, canvas, tile) : undefined;
    });
  }

  // Where the part it holds belongs in the picture as placed now, stretched into it as the live one is.
  const savedBox = $derived(saved && partBox(picture, saved.view));
  function drawSaved({ bitmap }: SavedPicture) {
    return (canvas: HTMLCanvasElement) => {
      canvas.width = bitmap.width;
      canvas.height = bitmap.height;
      canvas.getContext('2d')?.drawImage(bitmap, 0, 0);
    };
  }

  // Live video has kept this tile waiting.
  let waited = $state(false);
  const waits = $derived(saved !== null && !pictured && tileState?.tone === 'live' && pageVisible());
  $effect(() => {
    if (!waits) return;
    const timer = setTimeout(() => { waited = true; }, PATIENCE_MS);
    return () => { clearTimeout(timer); waited = false; };
  });
  const status = $derived(tileState && (tileState.tone !== 'live' || (tileState.detail !== null && (box.w >= DETAIL_WIDTH_PX || waited))) ? tileState : null);
  /** Its state in words stands at the foot. Not while arranging: the tile's buttons need the room. */
  const stateWords = $derived(status !== null && (status.chip !== null || status.detail !== null) && !arrange);
  // A live tile has no mark; a screen reader hears "Live", or that its picture is only a still (`waitingTile`).
  const label = $derived([camera.name, tileState?.spoken, talker && isTalking(talker), activity && activitySpoken(activity)].filter(Boolean).join(', '));
  // The class chip's word: below 220 px the dot alone, as every chip on a tile.
  const activityText = $derived(activity ? activityWords(activity, box.w) : null);

  // The camera's text, over whichever picture the tile shows, clear of what else stands on it. Not while arranging, whose
  // buttons are there. With it on a picture the tile has no name of its own at its foot, whatever the text says: the owner's
  // text may go down to the edge (29 December 2026).
  let marks = $state(0);
  let statusHeight = $state(0);
  let recordedMarked = $state(false);
  let recordedPicture = $state.raw<ReturnType<typeof GridRecordedPicture>>();
  let written = $state(false);
  let under = $state(0);
  const recorded = $derived(timeUs !== null);
  const textArea = $derived(tileTextArea(picture, box.w, box.h, Math.max(readout ? marks + 8 : 0, recorded && recordedMarked ? TILE_TEXT_BAND : 0),
    stateWords || talker ? statusHeight + 8 : 0));
  function textFrame(): TextFrame | null {
    if (timeUs !== null) {
      const frame = recordedPicture?.onScreen();
      const probe = frame?.stream && health?.[frame.stream].probe;
      return !frame ? null : { pts: frame.at, stream: frame.stream, recorded: frame.stream !== undefined,
        width: probe?.width ?? undefined, height: probe?.height ?? undefined, fps: probe?.fps ?? undefined };
    }
    if (saved) return { pts: (saved.atMs + clockOffsetMs) * 1000 };
    const live = pictured ? pictures?.textFrame(id) ?? null : null;
    return live && { ...live, recorded: !!live.stream && health?.[live.stream].recording === true };
  }
  function attachText(canvas: HTMLCanvasElement) {
    const drawing = new TileText(canvas);
    let blank = 0;
    const look = () => untrack(() => {
      const frame = textFrame();
      drawing.draw(text, frame, textArea, devicePixelRatio.current ?? 1);
      // From one picture to another there can be none for a moment: the name doesn't flash up for that.
      blank = frame ? 0 : blank + 1;
      written = frame !== null || written && blank < 4;
      ({ under } = drawing);
    });
    // Twice a second, whatever arrives meanwhile, and not in a hidden tab.
    $effect(() => { if (pageVisible()) return everyLook(look); });
    // At once when what it says or where it goes is set anew, or another kind of picture is shown.
    $effect(() => {
      void [text, textArea, devicePixelRatio.current, pictured, saved, recorded];
      look();
    });
    return () => { written = false; under = 0; };
  }

  // While arranging the tile follows the pointer when dragged, and is never a link.
  const left = $derived(arrange?.dragAt ? arrange.dragAt.x : box.x);
  const top = $derived(arrange?.dragAt ? arrange.dragAt.y : box.y);
  const arrangeLabel = $derived(arrange ? `${camera.name}, ${arrange.size}${arrange.framed ? ', framed' : ''}` : null);

  // A link opens with Enter by itself; Space opens it too, as on a button.
  function onKeydown(event: KeyboardEvent) {
    if (arrange || timeUs !== null) return;
    if (event.key !== ' ' || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.repeat || event.isComposing || !href) return;
    event.preventDefault();
    navigate(href);
  }

  // A mouse drag selects the part of the picture the camera opens zoomed to; a plain click is still the link's own.
  const select = new TileSelect();
  const apple = applePlatform();
  let selection = $state.raw<Selection | null>(null);
  let pressed = $state(false);
  function tilePointer(event: PointerEvent & { currentTarget: HTMLElement }) {
    const tile = event.currentTarget.getBoundingClientRect();
    return { id: event.pointerId, x: event.clientX - tile.left, y: event.clientY - tile.top, kind: event.pointerType, button: event.button, ...pressModifiers(event, apple) };
  }
  function dropSelection() {
    select.cancel();
    selection = null;
    pressed = false;
  }
  function onSelectDown(event: PointerEvent & { currentTarget: HTMLElement }) {
    if (arrange || !href || !select.down(tilePointer(event))) return;
    pressed = true;
    // The drag goes on outside the tile, and the click of a press that slipped off it is still this tile's.
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* a pointer no longer down */ }
  }
  function onSelectUp(event: PointerEvent & { currentTarget: HTMLElement }) {
    const selected = select.up(tilePointer(event), { picture, part });
    dropSelection();
    if (!selected || !href) return;
    keepZoom(id, selected);
    navigate(href);
  }
  $effect(() => { if (arrange || !href) untrack(dropSelection); });
  // Esc is the drag's before it is the grid's (which closes the timeline with it).
  $effect(() => {
    if (!pressed) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || !select.escape()) return;
      event.preventDefault();
      event.stopPropagation();
      selection = null;
    };
    window.addEventListener('keydown', onEscape, true);
    return () => window.removeEventListener('keydown', onEscape, true);
  });
</script>

<a
  class="tile"
  class:waiting={tileState?.awaitsPicture === true && !pictured && !saved}
  class:stale
  class:dim={tileState?.tone === 'bad' || stale}
  data-stale={stale ? '' : undefined}
  class:lit
  class:arranging={arrange !== null}
  class:framed={arrange?.framed}
  class:dragging={arrange?.dragging}
  class:framing={arrange?.framing}
  class:chosen={arrange?.chosen}
  data-chosen={arrange?.chosen ? '' : undefined}
  class:target={arrange?.target}
  data-overview-lit={lit ? '' : undefined}
  href={arrange ? undefined : (href ?? undefined)}
  role={arrange ? 'group' : undefined}
  tabindex={arrange ? 0 : undefined}
  aria-label={arrangeLabel ?? label}
  aria-describedby={archive && timeUs !== null ? `grid-footage-${id}` : undefined}
  aria-keyshortcuts={arrange ? undefined : (numberKey ?? undefined)}
  draggable="false"
  onkeydown={onKeydown}
  onpointerdown={onSelectDown}
  onpointermove={(event) => { if (pressed) selection = select.move(tilePointer(event), { picture, part }); }}
  onpointerup={onSelectUp}
  onpointercancel={dropSelection}
  onlostpointercapture={dropSelection}
  onclick={(event) => { if (select.swallows(event)) event.preventDefault(); }}
  data-camera={camera.id}
  data-span="{box.cs}×{box.rs}"
  data-tone={tileState?.tone}
  data-activity={activity?.cls}
  style:left="{left}px"
  style:top="{top}px"
  style:width="{box.w}px"
  style:height="{box.h}px"
>
  <!-- `data-picture`: the whole picture's box in the tile (left, top, width, height), of which the canvas holds the part in view. -->
  <span class="frame" class:pictured={pictured || saved !== null || timeUs !== null} data-picture="{picture.left} {picture.top} {picture.width} {picture.height}">
    {#if timeUs !== null}
      {#if archive}
        <GridRecordedPicture {archive} {id} {timeUs} {playing} {player} {keepFrame} {scrubbing} {streams} {picture} {place} {timeZone} {subSize} showStream={showRecordedStream}
          bind:this={recordedPicture} onmarked={(marked) => { recordedMarked = marked; }} />
      {/if}
    {:else if pictures}
      {#key pictures}
        <canvas
          class:shown={pictured}
          aria-hidden="true"
          {@attach attachPicture}
          style:left="{canvasBox.left}px"
          style:top="{canvasBox.top}px"
          style:width="{canvasBox.width}px"
          style:height="{canvasBox.height}px"
        ></canvas>
      {/key}
    {/if}
    {#if saved && savedBox}
      {#key saved}
        <canvas
          class="saved"
          class:old={savedOld || stale || tileState?.tone === 'bad' || tileState?.tone === 'off'}
          aria-hidden="true"
          {@attach drawSaved(saved)}
          style:left="{savedBox.left}px"
          style:top="{savedBox.top}px"
          style:width="{savedBox.width}px"
          style:height="{savedBox.height}px"
        ></canvas>
      {/key}
    {/if}
  </span>
  {#if text && !arrange}
    <canvas class="text" aria-hidden="true" hidden data-tile-text {@attach attachText}></canvas>
  {/if}
  <!-- The tile's top edge, one row that shares its width: the class chip at the left, and at the right the number key
       or the readout's panel. The chip gives way (its word is cut short) so it never runs under the panel. -->
  <span class="top" bind:clientHeight={marks}>
  {#if activity}
    <!-- Not read out on its own: the tile's label names the event's class. Its slot is the room the key or the panel
         leaves, measured by the chip's own container rule. It comes and goes, so it is under the camera's text, which stays. -->
    <span class="chip-slot" style:margin-top={under > 0 ? `${Math.round(under) - 2}px` : null}>
      <span class="chip class-chip" data-activity-chip={activity.label} style:color={ACTIVITY_COLOUR[activity.cls]} aria-hidden="true">
        <span class="dot"></span>
        {#if activityText}<span class="words">{activityText}</span>{/if}
      </span>
    </span>
  {/if}
  {#if numberKey !== null && !readout && !(text && !arrange)}
    <span class="key" aria-hidden="true">{numberKey}</span>
  {/if}
  {#if readout}
    <!-- The readout's panel, in the corner the number key uses (it gives way): what plays and how well. Not read out:
         the tile's name stays its whole label, and figures changing once a second are not announced. -->
    <span
      class="readout"
      aria-hidden="true"
      title="{readout.exact} · {readout.why}"
      data-readout-size={readout.size}
      data-readout-codec={readout.codec}
      data-readout-profile={readout.profile}
      data-readout-reason={readout.reason}
      data-readout-fps={readout.values.fps}
      data-readout-mbps={readout.values.mbps}
      data-readout-late={readout.values.late}
      data-readout-dropped={readout.values.dropped}
    >
      <span class="readout-line"><span class="readout-what"><span class:warn={readout.fallback}>{readout.size}</span> · <span class:warn={readout.fallback}>{readout.profile === 'main' ? 'Main' : 'Sub'}</span> · {readout.codec}{' · '}</span>{readout.fps}</span>
      <span class="readout-line readout-flow">{readout.mbps} · <span class:warn={readout.lateWarn}>{readout.late}</span> · <span class:warn={readout.droppedWarn}>{readout.dropped}</span></span>
    </span>
  {/if}
  </span>
  {#if !written || stateWords || talker}
  <span class="foot">
    <!-- What stands over the name, measured for the camera's text to keep clear of it. -->
    {#if talker || stateWords}
    <span class="over" bind:clientHeight={statusHeight}>
    {#if talker}
      <span class="chip talk-chip" data-tile-talk aria-hidden="true"><svg viewBox="0 0 20 20"><path d={ICONS.talk} /></svg><span class="words">{isTalking(talker)}</span></span>
    {/if}
    {#if status && stateWords}
      <!-- What is wrong, in words: the chip at every width, how long from 240 px (at every width without a chip), since
           when and why from 320 px. Not while arranging: the tile's buttons need the room. -->
      <span class="status tone-{status.tone}" class:pulse={status.pulse} class:bare={!status.chip} title={status.spoken} aria-hidden="true">
        {#if status.chip}<span class="chip state-chip"><span class="dot"></span>{status.chip}</span>{/if}
        {#if status.detail}<span class="detail">{status.detail}{#if status.more}<span class="more">{status.more}</span>{/if}</span>{/if}
      </span>
    {/if}
    </span>
    {/if}
    {#if !written}<span class="name">{camera.name}</span>{/if}
  </span>
  {/if}
  {#if activity}
    <span class="activity" class:motion={activity.cls === 'motion'} data-activity-outline={activity.cls} style:--activity={ACTIVITY_COLOUR[activity.cls]} aria-hidden="true"></span>
  {/if}
  {#if arrange?.framed}
    <span class="frame-hint" aria-hidden="true">Drag the picture to frame it</span>
  {/if}
  {#if selection}
    <span
      class="zoom-selection"
      aria-hidden="true"
      data-zoom-selection
      style:left="{selection.left}px"
      style:top="{selection.top}px"
      style:width="{selection.width}px"
      style:height="{selection.height}px"
    ></span>
  {/if}
</a>
<!-- Arrange's controls sit over the tile, outside the link: a link holds no buttons. Only the buttons take pointers;
     the rest of the tile is the grid's to drag. -->
{#if arrange}
  <span
    class="arr"
    class:dragging={arrange.dragging}
    data-arrange-for={camera.id}
    style:left="{left}px"
    style:top="{top}px"
    style:width="{box.w}px"
    style:height="{box.h}px"
  >
    <button type="button" class="grip" title="Drag to move this camera" aria-label="Move {camera.name}" data-grip={camera.id}>
      <svg viewBox="0 0 20 20" aria-hidden="true">
        <circle cx="7.5" cy="5" r="1.2" /><circle cx="12.5" cy="5" r="1.2" /><circle cx="7.5" cy="10" r="1.2" />
        <circle cx="12.5" cy="10" r="1.2" /><circle cx="7.5" cy="15" r="1.2" /><circle cx="12.5" cy="15" r="1.2" />
      </svg>
    </button>
    <button
      type="button"
      class="size"
      title="Tile size (S)"
      aria-label="Tile size of {camera.name}: {arrange.size}"
      aria-haspopup="dialog"
      aria-expanded={arrange.picking}
      data-size={camera.id}
    >{arrange.size}</button>
  </span>
{/if}

<style>
  .tile {
    /* Named, so the rules below measure the tile and not the chip's own slot, which is a container too. */
    container: tile / size;
    position: absolute;
    display: block;
    overflow: hidden;
    background: var(--sw-video);
    color: var(--sw-text);
    text-decoration: none;
    touch-action: manipulation;
    /* A finger held on a tile opens Arrange, not the browser's link preview. */
    -webkit-touch-callout: none;
    /* A drag selects a part of the picture, not the words over it. */
    user-select: none;
    -webkit-user-select: none;
  }

  /* Its row in the all-cameras timeline is under the pointer: an orange line inside the edge, as in the
     Mac app, since a tile can end at the window's own edge. */
  .tile.lit::after {
    content: "";
    position: absolute;
    inset: 0;
    z-index: 3;
    box-shadow: inset 0 0 0 2px var(--sw-accent);
    pointer-events: none;
  }

  /* The live picture's place. Until its first picture, while one may still come, the frame shows the first-load
     sheen; behind the signed-out sheet, on a camera turned off and on a steady failure none is coming, so it stays
     still. */
  .frame {
    position: absolute;
    inset: 0;
    overflow: hidden;
    background: linear-gradient(100deg, var(--sw-raised) 30%, #262a30 50%, var(--sw-raised) 70%);
    background-size: 300% 100%;
    background-position: 50% 0;
  }

  .waiting .frame {
    animation: sheen 1.4s linear infinite;
  }

  /* Once the picture is up, whatever of the frame shows beside a fitted picture (4:3, 9:16, 21:9) is black. */
  .frame.pictured {
    background: var(--sw-video);
  }

  /* Hidden until its first picture: before that a new canvas is opaque black over the sheen. Never a target of
     its own: the tile is one link. */
  canvas {
    position: absolute;
    display: block;
    /* A new size reaches the canvas a frame or two after its box: until then the old drawing is not stretched. */
    object-fit: cover;
    opacity: 0;
    pointer-events: none;
  }

  canvas.shown {
    opacity: 1;
  }

  /* Over the live canvas until that shows, in the same place. */
  canvas.saved {
    object-fit: fill;
    opacity: 1;
  }

  canvas.text {
    opacity: 1;
  }

  canvas.text[hidden] {
    display: none;
  }

  /* An offline camera's last picture, a saved one older than five minutes, and every last picture while the server is out of reach: without
     colour, at 45% over the black behind it. */
  .dim canvas.shown,
  canvas.saved.old {
    filter: grayscale(1);
    opacity: 0.45;
  }

  @keyframes sheen {
    from { background-position: 100% 0; }
    to { background-position: 0 0; }
  }

  /* The top row: 6 px from the top, left and right edges, clear of the activity outline inside the edge. */
  .top {
    position: absolute;
    top: var(--sw-readout-inset);
    left: var(--sw-3);
    right: var(--sw-readout-inset);
    display: flex;
    align-items: flex-start;
    gap: var(--sw-2);
  }

  /* The number key that opens this camera, shown while a mouse is over the tile: 7 px from the top, 8 px from the right. */
  .key {
    flex: none;
    margin: 1px 2px 0 auto;
    display: none;
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-semibold);
    color: rgba(255, 255, 255, 0.45);
  }

  .tile:is(:hover, :focus-visible) .key {
    display: block;
  }

  /* The readout's panel: two lines at most, tabular figures, on a quiet backing legible over any picture. */
  .readout {
    flex: none;
    margin-left: auto;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    padding: var(--sw-1) var(--sw-3);
    border-radius: var(--sw-r-tile);
    background: var(--sw-readout-backing);
    color: var(--sw-text);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-medium);
    line-height: var(--sw-readout-line);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .readout-line {
    display: block;
  }

  .readout .warn {
    color: var(--sw-slow);
  }

  .foot {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 10px var(--sw-3) 4px;
    background: var(--sw-scrim);
  }

  /* The backing reaches over the words above the name. */
  .foot:has(.over) {
    padding-top: 28px;
  }

  .over {
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 3px;
  }

  .name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
  }

  .status {
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 3px;
  }

  .detail {
    display: none;
    max-width: 100%;
    overflow: hidden;
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    text-shadow: 0 0 3px var(--sw-video);
  }

  .more {
    display: none;
  }

  /* Without a chip these words are all there is: they stay at every width, on one line. */
  .bare .detail {
    display: block;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  @container tile (width >= 240px) {
    .status:not(.bare) .detail {
      display: -webkit-box;
      -webkit-box-orient: vertical;
      -webkit-line-clamp: 2;
      line-clamp: 2;
    }
  }

  /* On a low tile the words keep clear of its top row (26 px): on one line, then the chip alone, then beside the name. */
  @container tile (height < 112px) {
    .status:not(.bare) .detail {
      -webkit-line-clamp: 1;
      line-clamp: 1;
    }
  }

  @container tile (height < 92px) {
    .status:not(.bare) .detail {
      display: none;
    }
  }

  @container tile (height < 76px) {
    .foot,
    .foot:has(.over) {
      flex-direction: row;
      align-items: center;
      gap: var(--sw-3);
      padding-top: 10px;
    }

    .over:not(:has(.bare)) {
      flex: none;
    }
  }

  @container tile (width >= 320px) {
    .more {
      display: inline;
    }
  }

  /* Chips: 20 px, 11 px bold uppercase with 0.06 em tracking, a dot in the state colour, on glass over the picture. */
  .chip {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    height: 20px;
    padding: 0 7px;
    border-radius: var(--sw-r-pill);
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    background: var(--sw-glass);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  /* The state's chip, in the state's colour: the words as they are, on a backing the picture doesn't show through. */
  .state-chip {
    font-weight: var(--sw-weight-semibold);
    letter-spacing: 0;
    text-transform: none;
    background: var(--sw-glass-strong);
    backdrop-filter: none;
    -webkit-backdrop-filter: none;
  }

  /* Somebody is talking through the camera: as its state is said, and as the camera's own page says it. */
  .talk-chip {
    max-width: 100%;
    box-sizing: border-box;
    font-weight: var(--sw-weight-semibold);
    letter-spacing: 0;
    text-transform: none;
    background: var(--sw-glass-strong);
    backdrop-filter: none;
    -webkit-backdrop-filter: none;
  }

  .talk-chip .words {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .talk-chip svg {
    flex: none;
    width: 13px;
    height: 13px;
    fill: none;
    stroke: var(--sw-accent);
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
  }

  /* The class of the event going on, at the start of the top row. Its slot takes all the room the key or the panel
     leaves; the chip in it is as wide as it needs, up to that room, and its word is cut short with an ellipsis when it
     does not fit. Below 58 px of room (7 px padding each side, the 7 px dot, the 4 px gap and 33 px, about two letters
     and the ellipsis at 11 px) the chip keeps its dot alone, as below 220 px of tile width, never a sliver of word. */
  .chip-slot {
    flex: 1 1 0;
    min-width: 0;
    display: flex;
    container: chip / inline-size;
  }

  .class-chip {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
  }

  .class-chip .words {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  @container chip (width < 58px) {
    .class-chip .words {
      display: none;
    }
  }

  /* The outline while something is seen: a line in the class colour just inside the tile's edge, with a dark halo on
     both sides so it reads over snow, sky and headlights. Inside the edge, so the 2 px gap
     between tiles stays as it is; over everything else on the tile, and never a target of its own. */
  .activity {
    position: absolute;
    inset: 0;
    pointer-events: none;
    outline: var(--sw-tile-activity-line) solid var(--activity);
    outline-offset: calc(-1 * (var(--sw-tile-activity-line) + var(--sw-tile-activity-halo)));
    box-shadow: inset 0 0 0 calc(var(--sw-tile-activity-line) + 2 * var(--sw-tile-activity-halo)) var(--sw-box-halo);
  }

  /* Plain motion: the same place and halo, a thinner line in the neutral motion colour. */
  .activity.motion {
    outline-width: var(--sw-tile-motion-line);
    outline-offset: calc(-1 * (var(--sw-tile-motion-line) + var(--sw-tile-activity-halo)));
    box-shadow: inset 0 0 0 calc(var(--sw-tile-motion-line) + 2 * var(--sw-tile-activity-halo)) var(--sw-box-halo);
  }

  .tone-slow { color: var(--sw-slow); }
  .tone-bad { color: var(--sw-bad); }
  .tone-off { color: var(--sw-text-3); }

  .status.pulse .dot {
    animation: pulse 1.6s ease-in-out infinite;
  }

  @keyframes pulse {
    50% { opacity: 0.35; }
  }

  /* Below 220 px the activity chip keeps just its dot. */
  @container tile (width < 220px) {
    .words {
      display: none;
    }

    .chip {
      padding: 0 6px;
    }
  }

  /* Below 220 px the panel keeps its first line; below 180 px only the pictures a second. */
  @container tile (width < 220px) {
    .readout-flow {
      display: none;
    }
  }

  @container tile (width < 180px) {
    .readout-what {
      display: none;
    }
  }

  /* Arrange: the tile is no link; the others move aside live as a dragged one passes over them. A thin rim marks
     each tile, the chips at the top give way to the grip and size button, and the name moves clear of the grip. */
  .tile.arranging {
    cursor: default;
    transition: left var(--sw-t-reveal) var(--sw-ease-out), top var(--sw-t-reveal) var(--sw-ease-out),
      width var(--sw-t-reveal) var(--sw-ease-out), height var(--sw-t-reveal) var(--sw-ease-out);
    -webkit-touch-callout: none;
  }

  .tile.arranging::before {
    content: "";
    position: absolute;
    inset: 0;
    z-index: 3;
    box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.28);
    pointer-events: none;
  }

  .tile.arranging .top {
    display: none;
  }

  .tile.arranging .foot {
    padding-left: 46px;
  }

  /* A framed tile's picture is dragged to frame it, with a mouse, or with a finger once the tile is chosen; a finger on
     any other tile scrolls the grid. */
  .tile.arranging.framed {
    cursor: move;
  }

  .tile.arranging.framed.chosen {
    touch-action: none;
  }

  .tile.dragging {
    z-index: 20;
    transition: none;
    opacity: 0.92;
    box-shadow: 0 18px 50px rgba(0, 0, 0, 0.6), 0 0 0 2px var(--sw-accent);
    cursor: grabbing;
  }

  .tile.framing {
    transition: none;
  }

  .tile.target::after {
    content: "";
    position: absolute;
    inset: 0;
    z-index: 3;
    box-shadow: inset 0 0 0 2px var(--sw-accent);
    background: rgba(255, 116, 0, 0.1);
    pointer-events: none;
  }

  .frame-hint {
    position: absolute;
    left: 50%;
    top: 50%;
    z-index: 2;
    transform: translate(-50%, -50%);
    padding: 5px 10px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass);
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
    white-space: nowrap;
    pointer-events: none;
    opacity: 0;
    transition: opacity var(--sw-t-micro);
  }

  .tile.framed:hover .frame-hint,
  .tile.framing .frame-hint {
    opacity: 1;
  }

  @media (hover: none) {
    .tile.framed.chosen .frame-hint {
      opacity: 0.85;
    }
  }

  .arr {
    position: absolute;
    z-index: 4;
    pointer-events: none;
    transition: left var(--sw-t-reveal) var(--sw-ease-out), top var(--sw-t-reveal) var(--sw-ease-out),
      width var(--sw-t-reveal) var(--sw-ease-out), height var(--sw-t-reveal) var(--sw-ease-out);
  }

  .arr.dragging {
    z-index: 21;
    transition: none;
  }

  .grip,
  .size {
    position: absolute;
    top: 6px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: 32px;
    min-width: 32px;
    padding: 0 8px;
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    pointer-events: auto;
    cursor: pointer;
  }

  .grip {
    left: 6px;
    padding: 0;
    cursor: grab;
    touch-action: none;
  }

  .grip svg {
    width: 16px;
    height: 16px;
    fill: currentColor;
  }

  .size {
    right: 6px;
    touch-action: manipulation;
  }

  :is(.grip, .size):is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .arr.dragging .grip {
    cursor: grabbing;
  }

  @media (pointer: coarse) {
    .grip,
    .size {
      height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }

    .tile.arranging .foot {
      padding-left: 56px;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .waiting .frame,
    .status.pulse .dot {
      animation: none;
    }

    .tile.arranging,
    .arr {
      transition: none;
    }
  }
</style>
