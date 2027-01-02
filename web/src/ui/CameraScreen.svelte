<script module lang="ts">
  import { mediaCensus, mediaWaitingForSlot, watchSlotWait } from '../lib/sw/media-proxy';
  import { testHook, testShared, testSwitch } from '../test-hooks';
  import { watchHistory } from './camera-history';
  import { currentRoute } from './router';

  // History is followed from the app's first moment, before any navigation, so back knows where the person came from.
  // The media worker's census of lanes and decoders is read by tests on any screen (`window.swMediaCensus`), so a test
  // can tell that leaving the camera screen leaves none of its lanes behind; nothing on the page reads it.
  if (typeof window !== 'undefined') {
    watchHistory(currentRoute);
    if (__SW_TEST_HOOKS__) testHook('swMediaCensus', mediaCensus);
  }
</script>

<script lang="ts">
  // The camera screen at `/camera/<id>`: one camera's live picture, the whole picture as large as the window allows,
  // centred on black, with an overlay along the top (back, name, state, stream, the tools) that fades when idle. The
  // timeline and the camera's events come up and go down on their own: the timeline's dock (T, its button, or a finger's
  // tap on the picture) under the picture, or floating over its lower edge on a phone held sideways; the events (V, or
  // their button) in a column on the right. Where there is no room for a column (the stacked layout) the events are the
  // list under the dock and come with it. Each is a flag in the address (`panel=1`, `events=1`), written in place. How
  // they work is in `camera-panel.ts` and
  // `camera-dock.ts`; the dock is CameraDock.svelte; the coverage it draws comes from one CameraCoverage, made when
  // either first comes up and kept until the screen goes. One live view
  // (`CameraPicture`) is made once health for this sign-in has arrived and the camera may send a picture, and closed
  // when the screen goes, the session ends or another camera is opened (the frame makes a new screen per camera).
  // Away from live the timeline drives the picture: a recorded lane of the main stream on a second canvas over
  // the live one (camera-playback.ts says which lanes are open in each state), and the preview card's pictures from a
  // lane of the sub stream while the playhead is dragged (camera-card.ts).
  import { flushSync, onMount, tick, untrack, type Snippet } from 'svelte';
  import { ArchiveClient } from '../lib/sw/archive';
  import { cameraTextConfig, TEXT_OVERLAYS } from '../lib/sw/text-overlay-format';
  import { fontsComing } from '../lib/sw/text-font';
  import { savedSize, snapshotOf } from '../lib/sw/snapshot';
  import { LiveClient } from '../lib/sw/live';
  import { AreaMovement, MOVEMENT_CLOSED, NO_MOVEMENT } from './area-movement';
  import { AREA_CAPABILITY, AreaDraw, areaGoesOn, areaHold, areaQuery, AREA_REACH, OUTLINE_KEY, type PicturePlace } from './area-search';
  import AreaOverlay from './AreaOverlay.svelte';
  import OtherMovement from './OtherMovement.svelte';
  import CameraDock from './CameraDock.svelte';
  import CameraReadout from './CameraReadout.svelte';
  import PlayBar from './PlayBar.svelte';
  import { BAR_HEIGHT_PX, BAR_INSET_PX, BAR_TOUCH_HEIGHT_PX, barHere, barParts, BarShowing, clipWith, openClip, outOfClip, stopsAtEnd, type Clip } from './play-bar';
  import CameraTitleBar from './CameraTitleBar.svelte';
  import CameraTools from './CameraTools.svelte';
  import CameraEventsList from './CameraEventsList.svelte';
  import CameraSwitcher from './CameraSwitcher.svelte';
  import { clipHasShortMainWithSub, followPin, footageCovers, handOver, LATE_MAIN_US, neighbour, recordedStreamAt, streamFootageCovers, SwipeWatch, switchTarget, takeHandover, type TimePin } from './camera-switcher';
  import { CardPictures, type CardView } from './camera-card';
  import {
    dockNote, dockStatus, nowTickDelayMs, overlayChip, recordingOf, type DockTimeline, type Release,
  } from './camera-dock';
  import { CameraScale } from './camera-scale';
  import { previousScreen } from './camera-history';
  import { CHIPS_GAP_PX, chipsPlace, controlsInUse, OVERLAY_IDLE_MS, OverlayIdle, overlayIdleMs, overPicture, stateBadge, textClears, type ChipsPlace, type OverlayView } from './camera-overlay';
  import { streamFor } from './tile-state';
  import {
    addressWithEvents, addressWithPanel, dockArrangement, EVENTS_DRAWER_CLOSE_PX, EVENTS_WIDTH_TOLERANCE_PX, eventsDrawerHandleText, eventsInRoute, overlayPinned, PANEL_IN_MS,
    PANEL_OUT_MS, PanelMotion, panelInRoute, panelOnOpening, alwaysWhole, panelLayoutFor, phonePortraitFor, switchedWithPanel, TAP_SLOP_PX, tapAction, TapWatch, titleBarFor, useEventsDrawer, type PanelPhase,
  } from './camera-panel';
  import { CameraPicture, NO_PICTURE, type CameraPictureReadout } from './camera-picture';
  import { CameraPlayback, laneRange, NORMAL_RATE, playbackMessage, type PlaybackView } from './camera-playback';
  import {
    CLIP_LENGTHS, TOO_LONG_TEXT, clipLengthState, eventItemText, eventSaveState, eventSaveTarget, download, rangeSaveState, refusal, rowEvent, saveBlob, saveClip, saveEvent as saveEventParts,
    snapshotFileName, snapshotItems, type EventPart, type ExportAbility, type ExportAnswer, type RowSpan, type SaveOffer, type SaveOutcome, type SavedEvent, type SavePick, type SaveTarget,
  } from './camera-save';
  import { sendsLinks, type ClipSource } from './clip-links';
  import SendLinkSheet from './SendLinkSheet.svelte';
  import { calendarOutcome, jumpOutcome, keyPicturesOnly, knownOldest, speedLabel, stepSpeed, transportKey, transportKeyAllowed, type Jump, type JumpOutcome } from './camera-transport';
  import type { IncidentItem, Info, Point, Range } from '../lib/sw/api';
  import { collectEventRegions, eventRegionIdentity } from '../lib/sw/event-regions';
  import { clockText } from './time-format';
  import { formatTime, localDayKeyOf, type LocalDayKey } from './timeline/timezone';
  import { pendingPartsFor, type PartSubject, type PendingPart } from './pending-parts';
  import { applePlatform, PictureGestures, pressModifiers } from './picture-gestures';
  import { ENHANCE, ENHANCE_CAPABILITY, ENHANCE_CHIPS, ENHANCE_SENT_CAPABILITY, enhancedFile, enhancedFileName, enhancedSize, Enhancer, insidePicture, LARGEST_PART, mainRecorded, offersEnhance, sending, sourceSize, type EnhanceView } from './enhance';
  import EnhancedPicture from './EnhancedPicture.svelte';
  import {
    clampZoom, DOUBLE_TAP_ZOOM, doubleTapZoom, forgetZoom, isZoomed, keepZoom, keptZoom, KEY_ZOOM_STEP, zoomAround, levelLabel, MAX_LEVEL, SELECT_START_PX, UNZOOMED, viewOf,
    wheelFactor, wheelPixels, ZoomAnnouncer, zoomShown, ZoomTaps, zoomToPoint, type BoxPoint, type Selection, type Zoom, type ZoomAsked, type ZoomPoint,
  } from './picture-zoom';
  import { ScrollOn } from './tile-wheel';
  import { areaPart, backAction, backTarget, cameraForNumberKey, fitPicture, gridOrder, keyAction, leaveOnce, mainAspect, pictureInArea, placeInArea, screenAspect, screenState, streamLabel, zoomHandHeld } from './camera-screen';
  import { cameraLists, listOrder, type CameraLists } from './camera-list';
  import {
    CameraEventsList as CameraEventsListModel,
    isLeftObjectKind,
    listFilterFor,
    type Arrivals,
    type EventRow,
    type StepSelectionAnchor,
  } from './events';
  import { addressWithEvent, eventInRoute, eventTarget, LEFT_OBJECT_US, linkedPick, markTarget, pickBounds, rowBoundsFor, rowTarget, type EventTarget as OpenedEvent } from './camera-event-route';
  import { areaFilterFor } from './events/list-model';
  import { EventLookup, LOOKUP_IDLE, lookupPending, type LookupState } from './event-lookup';
  import { becameHidden, HIDDEN_MOTION_NOTE, viewingKnown } from './viewing-rules';
  import { thumbnailsFor } from './event-thumbs';
  import { ASPECT, type SavedLayout } from './grid';
  import { lastGridOrder } from './grid-drawn';
  import { fitBar, runsOver } from './bar-fit';
  import { ICONS } from './grid-icons';
  import { readoutSwitch } from './grid-readout';
  import { realClock, type Clock } from './grid-pictures';
  import { drawnClock, gridKeyAllowed, nextTick, parseSaved, readSavedLayout } from './grid-screen';
  import { formatRoute, navigate, replace, subscribeRoute, type Route } from './router';
  import { detectionBanner } from './events/browser';
  import { SEARCH_CAPABILITY, similarOff } from './events/search';
  import { healthArrived } from './session';
  import BoxesMenu from './BoxesMenu.svelte';
  import SoundMenu from './SoundMenu.svelte';
  import CameraTalk from './CameraTalk.svelte';
  import { SOUND_MUTED, TALK_CAPABILITY, TALK_GONE, talkingAllowed, talkOffered } from './talk';
  import StreamChip from './StreamChip.svelte';
  import { readStreamPin, streamNoteWords, unplayableWords, writeStreamPin, type KeptNote, type NoteAction } from './stream-note';
  import { boxesChip } from './boxes';
  import { findBoxEvent } from './box-event';
  import { BoxHover, boxesDrawable, type BoxLane } from './box-hover';
  import { CameraEar } from './camera-ear';
  import { faultWords, hearingAllowed, SOUND_CAPABILITY, soundButton } from './camera-sound';
  import { hearing } from '../lib/sw/hearing';
  import { nothingToSave, RECORDED_SOUND_CAPABILITY, saveSound, someIn, soundsOf } from './recorded-sound';
  import { deviceName } from './device-name';
  import { BoxPresses, playbackAllowed, pressOutcome, pressScene as pressSceneOf } from './box-press';
  import { deviceSettings } from './device-settings';
  import { coveredByLayer, holdTab, inertOutside, menuOpen } from './modal-focus';
  import { sameFields } from '../lib/sw/same';
  import { sameView } from '../lib/sw/decoder';
  import { linesOf, type TextInsets } from '../lib/sw/text-overlays';
  import type { Rect } from '../lib/sw/box-paint';
  import { BADGE_GAP, badgesEnd, TOOLS_HEIGHT_PX, underCorner } from './tile-text';
  import { pageVisible } from './page-visible';
  import { useSession } from './session-context';
  import { coverageAtTime, coverageInRange, prepareCoverageHistory, type CoverageHistory } from './timeline/coverage';
  import { ownSpan } from './timeline/own-span';
  import { SEC_US } from './timeline/units';
  import { tryFocus } from './timeline/popover';
  import { StepOrigin, StepQueue, stepBreak as stepAcrossBreaks, stepEvent as stepAcrossEvents } from './timeline/steps';
  import { resetZoomSpanUs, zoomInSpanUs, zoomOutSpanUs } from './timeline/zoom';
  import { fullScreenAvailable, openKeysSheet, toggleFullScreen } from './keys';
  import { moreItems } from './camera-more';
  import GapStillPicture from './GapStillPicture.svelte';
  import StillCanvas from './StillCanvas.svelte';
  import {
    decodeStill, GapStill, StillAsker, StillStore, TimedStillController, stillAnnouncement, stillAsk, stillChipTime, stillFetcher, stillFileName, stillSavedText, stillStopOf,
    timedGapTargetOf, timedStillFetcher, timedStillListFetcher, timesFetcher,
    type GapStillView, type StillView, type TimedScrubState,
  } from './stills';
  import type { CardPicture } from './timeline/card-place';
  import { CameraCoverage, type CoverageStatus } from './timeline/coverage-loader';
  import type { ClusterPill, PlainMotionSetting, TimelineEvent } from './timeline/events';
  import { isPlainMotion } from './timeline/events';
  import type { PointerKind } from './timeline/sizes';
  import { incidentToTimelineEvent, TrackEvents } from './timeline/track-events';
  import type { TimelineView } from './timeline/view';

  /** The app's own title (index.html), back when the screen goes. */
  const APP_TITLE = 'Spywake';

  /**
   * `embed`: the camera view embedded in the events browser's player. The panel is always up, without the
   * camera's own events list (the browser's list is beside it), the back link or the timeline button; the address,
   * the document's title and focus are the browser's; only Space and , . reach the picture from the keyboard; and the
   * event is opened whenever `pick` changes (a second pick of the same row restarts it). `onpicked`: an event the
   * embedded screen opened itself (a mark on its track), already playing, for the browser to select without opening
   * it again. `embed.row`: the row the browser's header shows, which its Save event button saves (`saveShownEvent`),
   * whatever the player has picked since (a mark the list does not hold shows in the header only once it is looked
   * up). `eventSave` (bindable): whether that row can be saved now, for the button. `embed.tracks`: the event's tracks
   * by ID, whose boxes the player draws in full, any other track's faint and unlabelled. `embed.atUs`:
   * where to start in the event instead of its first picture (the player of a camera made active again goes back to
   * the time it showed when the camera was disabled), and `embed.paused` stays paused there if
   * it was. `ear`: the player's choice of sound, which stays from one camera's event to another's. `resume`: the same for the camera page made again when its camera is active again, for the event the
   * address names.
   */
  type CameraEmbed = { readonly event: OpenedEvent; readonly pick: number; readonly row?: RowSpan | null; readonly tracks?: readonly string[]; readonly item?: IncidentItem | null; readonly atUs?: number | null; readonly paused?: boolean };
  type Resume = { readonly eventId: string; readonly atUs: number; readonly playing: boolean };
  /** `off`: why the row cannot be saved now (its footage gone, too long), or null. */
  type EventSaveState = { readonly available: boolean; readonly off: string | null; readonly busy: boolean };
  let { id, plainMotion, embed = null, resume = null, ear: playersEar, onpicked, eventSave = $bindable() }: {
    id: string; plainMotion: PlainMotionSetting; embed?: CameraEmbed | null; resume?: Resume | null; ear?: CameraEar; onpicked?: (event: OpenedEvent) => void;
    eventSave?: EventSaveState;
  } = $props();
  // The frame makes a new screen for each camera, so the ID never changes here; nor does being embedded.
  const cameraId = untrack(() => id);
  const embedded = untrack(() => embed !== null);

  const session = useSession();
  const recorder = session.recorder;
  const catalog = session.catalog;
  const viewing = session.viewing;
  const health = session.health;
  const connection = session.connection;
  const footage = session.footage;
  const zones = session.zones;
  const sessionEvents = session.events;
  const resnapshots = session.resnapshots;

  let root: HTMLElement;
  let stage: HTMLElement;
  let viewport = $state({
    width: typeof window === 'undefined' ? 0 : window.innerWidth,
    height: typeof window === 'undefined' ? 0 : window.innerHeight,
  });
  let area = $state({ width: 0, height: 0 });
  let ratio = $state(window.devicePixelRatio || 1);

  const camera = $derived(($catalog ?? []).find((entry) => entry.id === cameraId));
  const signedIn = $derived($session.phase === 'signed-in');
  const visible = $derived(pageVisible());

  // Health as drawn and the time it is drawn against: as on the grid, neither moves while the tab is hidden, and the
  // time moves at most once a second, so a counting duration changes no faster than that.
  let drawnHealth = $state.raw(untrack(() => $health));
  let now = $state(Date.now());
  $effect(() => {
    const latest = $health;
    if (!visible) return;
    untrack(() => {
      drawnHealth = latest;
      now = drawnClock(now, Date.now());
    });
  });
  const cameraHealth = $derived(drawnHealth.get(cameraId));

  // What the view tells the screen: changes a few times in its life, never per picture.
  let report = $state.raw(NO_PICTURE);

  // Counted for tests on the page (`window.swCameraTimelineCounters`, kept across screens): the coverage loaders, their
  // requests and timers, the screen's own timers (the clock tick, the screen's state, the overlay's idle time and
  // the panel's motion), so a test can tell that leaving leaves none of them pending, and the seeks sent to the
  // recorded lane, so a test can tell how many an action caused; and how often the ⋯ menu's entries were made.
  type TimelineCounters = {
    loadersMade: number; loadersDisposed: number; requestsStarted: number; requestsSettled: number; requestsAborted: number;
    timersAlive: number; screenTimersAlive: number; seeksSent: number; menusMade: number;
  };
  const newCounters = (): TimelineCounters => ({
    loadersMade: 0, loadersDisposed: 0, requestsStarted: 0, requestsSettled: 0, requestsAborted: 0, timersAlive: 0, screenTimersAlive: 0,
    seeksSent: 0, menusMade: 0,
  });
  // Only the test build counts them, on the window; every count below is under the same flag.
  const counters = __SW_TEST_HOOKS__ ? testShared('swCameraTimelineCounters', newCounters) : newCounters();
  if (__SW_TEST_HOOKS__) {
    counters.screenTimersAlive ??= 0;
    counters.seeksSent ??= 0;
    counters.menusMade ??= 0;
  }
  /** A real clock whose pending timers are counted by `count` (+1 when set, -1 when run or cancelled). */
  function countedClock(count: (delta: number) => void): Clock {
    return {
      now: () => performance.now(),
      after: (ms, run) => {
        let pending = true;
        count(1);
        const timer = setTimeout(() => {
          if (pending) { pending = false; count(-1); }
          run();
        }, ms);
        return () => {
          if (!pending) return;
          pending = false;
          count(-1);
          clearTimeout(timer);
        };
      },
    };
  }
  const screenClock = __SW_TEST_HOOKS__ ? countedClock((d) => { counters.screenTimersAlive += d; }) : realClock;

  // Whether this window waits for a media slot (too many windows): the screen says so rather than "Connecting…".
  let waitingForSlot = $state(mediaWaitingForSlot());
  $effect(() => watchSlotWait(() => { waitingForSlot = mediaWaitingForSlot(); }));

  // (A closure: `picture` is declared further down.)
  const screen = $derived.by(() => screenState({
    signedIn, catalogLoaded: $catalog !== null, camera, health: cameraHealth, now, timeZone: $recorder?.info.timezone ?? 'UTC',
    offsetMs: session.clockOffsetMs(), pictured: report.pictured, arriving: report.arriving, drawnAt: picture?.lastDrawnAt() ?? null,
    unplayable: report.unplayable ? unplayableWords(report.unplayable) : null, waitingForSlot,
  }));
  $effect(() => {
    if (!visible || screen.changesAt === null) return;
    const target = nextTick(screen.changesAt, now);
    return screenClock.after(Math.max(0, target - Date.now()), () => { now = Math.max(Date.now(), target); });
  });

  const live = $derived(screen.kind === 'live');
  // Whether the camera's stream is live at the server, from health: a picture not yet drawn here does not change it.
  // Null while that is not known: no health yet, or the server still connecting (a camera that is not recorded is
  // only fetched while someone watches it, so it connects as this screen opens).
  const streamLive = $derived.by(() => {
    const state = cameraHealth === undefined ? null : streamFor(cameraHealth).state;
    return state === null || state === 'connecting' ? null : state === 'live';
  });
  const name = $derived(camera ? camera.name : null);
  // The pointer, which the track is sized for and which tells a tablet from a computer.
  const coarseQuery = window.matchMedia('(pointer: coarse)');
  let pointer = $state<PointerKind>(coarseQuery.matches ? 'touch' : 'mouse');
  $effect(() => {
    const onPointerKind = () => { pointer = coarseQuery.matches ? 'touch' : 'mouse'; };
    coarseQuery.addEventListener('change', onPointerKind);
    return () => coarseQuery.removeEventListener('change', onPointerKind);
  });

  // How the picture fits: `cover` is 1 for Fill, which covers the area with no limit to what it cuts off, and 0 for the
  // whole picture, which a phone or tablet held upright always shows. It moves over 180 ms when the choice changes, as the Mac app's does,
  // and at once when anything else does (a phone turned). `fitted` is the whole picture's box, which the zoom and the
  // hands work in; the canvas covers only what the area shows of it (`inArea`) and draws that part, so it is never
  // larger than the area. The stream is chosen by the whole picture's size as drawn.
  const FIT_MOVE_MS = 180;
  const cameraFit = $derived($deviceSettings.cameraFit);
  const upright = $derived(alwaysWhole(viewport.width, viewport.height, pointer === 'touch'));
  const coverGoal = $derived(cameraFit === 'fill' && !upright ? 1 : 0);
  let cover = $state(untrack(() => coverGoal));
  let fitChosen = untrack(() => cameraFit);
  $effect(() => {
    const to = coverGoal, move = cameraFit !== fitChosen && !motionQuery.matches;
    fitChosen = cameraFit;
    const from = untrack(() => cover), start = performance.now();
    if (!move) {
      cover = to;
      return;
    }
    let frame = requestAnimationFrame(function step(now) {
      const t = Math.min(1, Math.max(0, now - start) / FIT_MOVE_MS);
      cover = from + (to - from) * t;
      if (t < 1) frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  });
  const fitted = $derived(fitPicture(area.width, area.height, screenAspect(cameraHealth, report.size), ratio, cover));
  /** The area as fractions of the picture's box: what Fill leaves in view, or the room a zoomed picture grows into. */
  const part = $derived(areaPart(fitted, area.width, area.height, ratio));
  // Where the move between Fill and Whole is going, not each step of it: the stream is chosen once.
  const pictureGoal = $derived(fitPicture(area.width, area.height, screenAspect(cameraHealth, report.size), ratio, coverGoal).device);
  /** What the canvas holds now, told to the live view and the recorded lane as one, so nothing is drawn with parts of two. */
  const canvasPlace = () => placeInArea(inArea, viewOf(zoom, inArea.part), pictureGoal, ratio);
  function tellPlace() {
    const place = canvasPlace();
    picture?.place(place);
    recordedClient?.place(place);
  }
  // At once, not in the next animation frame as a zoom is: the canvas takes its new size in this one.
  $effect(() => {
    void [inArea, pictureGoal, ratio, picture];
    untrack(tellPlace);
  });

  // The picture's zoom: asked for by the hands and kept while this screen shows this camera, shown
  // within its limits (a part selected on a grid tile is kept as asked, and follows the picture's box). The media worker draws the part shown on the live and the
  // recorded lane, at most once per animation frame; once a zoom has been still for `ZOOM_SETTLE_MS` the live lane's
  // stream is chosen for it and the live region says the level.
  const ZOOM_SETTLE_MS = 400;
  let zoomAsked = $state.raw<ZoomAsked>(keptZoom(cameraId));
  const zoom = $derived(zoomShown(zoomAsked, MAX_LEVEL, part, 'point' in zoomAsked ? pointerIn(zoomAsked) : null));
  const pictureZoomed = $derived(isZoomed(zoom));
  // The same object while the canvas stays where it is: a new one is told to the worker at once.
  let lastInArea: ReturnType<typeof pictureInArea> | null = null;
  const inArea = $derived.by(() => {
    const next = pictureInArea(fitted, area.width, area.height, ratio, zoom.level);
    if (!lastInArea || !sameFields(lastInArea.canvas, next.canvas) || !sameView(lastInArea.part, next.part)) lastInArea = next;
    return lastInArea;
  });
  let selection = $state.raw<Selection | null>(null);
  let handMoving = $state(false);
  let announcement = $state('');
  const words = new ZoomAnnouncer(untrack(() => zoom));
  let viewFrame = 0;
  let cancelSettle: (() => void) | undefined;
  /** The recorded lane's client while it is open, told the zoom too, and asked for Snapshot's picture. */
  let recordedClient = $state.raw<ArchiveClient | null>(null);
  /** "4K", "HD" or "SD" for the recorded lane's picture, by its size; null before it has one. */
  let recordedStream = $state<'4K' | 'HD' | 'SD' | null>(null);
  /** The stream the recorded lane plays, while it is open. */
  let recordedProfile = $state<'main' | 'sub' | null>(null);
  /** The recorded picture's own size, in pixels. */
  let recordedSize = $state.raw<{ width: number; height: number } | null>(null);

  /** At once, as in the Mac app: a zoom never moves there over several frames. */
  function setZoom(next: Zoom) {
    zoomAsked = clampZoom(next, MAX_LEVEL, part);
    keepZoom(cameraId, zoomAsked);
  }
  function resetZoom() {
    cancelPendingTap();
    setZoom(UNZOOMED);
  }
  // Each new zoom shown goes to the worker in the next animation frame; a still one is settled after a moment.
  $effect(() => {
    const shown = zoom;
    untrack(() => {
      // Going into a zoom or out of it is said at once, however soon the other follows.
      const now = words.shown(shown);
      if (now !== null) announcement = now;
      viewFrame ||= requestAnimationFrame(() => {
        viewFrame = 0;
        tellPlace();
      });
      cancelSettle?.();
      cancelSettle = screenClock.after(ZOOM_SETTLE_MS, () => {
        cancelSettle = undefined;
        // The zoom is the screen's alone: it never changes the stream the picture comes from, so the level is not given to the stream choice and nothing waits for another stream.
        // The level, said when it changes, not for a move at the same level.
        const settled = words.settled(shown);
        if (settled !== null) announcement = settled;
      });
    });
  });
  $effect(() => () => {
    if (viewFrame) cancelAnimationFrame(viewFrame);
    cancelSettle?.();
    // Closed because the view changed (to the grid, another camera): the zoom goes with it. Closed in place (a sign-in
    // drawn over the same address), it is kept for the screen that comes back.
    const route = currentRoute();
    if (route.screen !== 'camera' || route.id !== cameraId) forgetZoom();
  });

  /** The picture's box in the window, or null before it has a size. */
  function pictureBox() {
    if (!stage || !(fitted.width > 0) || !(fitted.height > 0)) return null;
    const rect = stage.getBoundingClientRect();
    return { left: rect.left + fitted.left, top: rect.top + fitted.top, width: fitted.width, height: fitted.height };
  }
  /** Where the pointer of a scroll that opened this screen is in the picture's box, kept to what shows of it; null before it has a size. */
  function pointerIn({ x, y }: ZoomPoint): BoxPoint | null {
    const box = pictureBox();
    if (!box) return null;
    const rect = stage.getBoundingClientRect();
    const within = (at: number, start: number, length: number, from: number, to: number) =>
      (Math.min(to, start + length, Math.max(from, start, at)) - start) / length;
    return { x: within(x, box.left, box.width, rect.left, rect.right), y: within(y, box.top, box.height, rect.top, rect.bottom) };
  }
  // The ⌘ scroll over the grid tile that opened this screen goes on here as one movement: ahead of everything on the
  // screen (the dock can be under the pointer now), and towards the point it opened on, which the edges may have kept
  // from the pointer so far.
  $effect(() => {
    const from = untrack(() => zoomAsked);
    if (!('point' in from)) return;
    const rest = new ScrollOn(from, performance.now());
    const onRest = (event: WheelEvent) => {
      if (!rest.takes({ x: event.clientX, y: event.clientY, zoomKey: event.ctrlKey || event.metaKey, t: event.timeStamp })) {
        stop();
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      const at = pointerIn(from);
      if (at) setZoom(zoomToPoint(zoom.level * wheelFactor(wheelPixels(event.deltaY, event.deltaMode, fitted.height)), from.point, at, MAX_LEVEL, part));
    };
    const stop = () => window.removeEventListener('wheel', onRest, { capture: true });
    window.addEventListener('wheel', onRest, { capture: true, passive: false });
    return stop;
  });
  const gestures = new PictureGestures({
    box: () => pictureBox(),
    zoom: () => zoom,
    max: () => MAX_LEVEL,
    part: () => part,
    set: (next) => {
      // A hand on the picture: a tap waiting to see if it is a double-tap is not one.
      cancelPendingTap();
      setZoom(next);
    },
    selection: (next) => { selection = next; },
    drawing: () => areaOn,
    moving: (moving) => { handMoving = moving; },
  });

  // The picture area's size, from its own box (never the window's), and the device pixel ratio: the canvas's box
  // follows both in the same frame, and the pipeline sizes the backing store from that box.
  $effect(() => {
    const observer = new ResizeObserver(([entry]) => {
      const { width, height } = entry.contentRect;
      if (width !== area.width || height !== area.height) area = { width, height };
    });
    observer.observe(stage);
    let query: MediaQueryList | undefined;
    const ratioChanged = () => {
      // The ratio is taken from the window and only written to `ratio`, never read from it: reading the state here
      // would make this effect depend on it, so each change of ratio would tear down and rebuild the size observer
      // and this watch. The fit reads `ratio`; the watch moves to the new ratio's media query.
      const next = window.devicePixelRatio || 1;
      ratio = next;
      query?.removeEventListener('change', ratioChanged);
      query = window.matchMedia(`(resolution: ${next}dppx)`);
      query.addEventListener('change', ratioChanged);
    };
    ratioChanged();
    return () => {
      observer.disconnect();
      query?.removeEventListener('change', ratioChanged);
    };
  });


  // The live view: only while signed in, once health for this sign-in has arrived, and only for a camera in the
  // catalog. Dropped with its canvas when the session ends (the page's media worker stops then) or the screen goes.
  let picture = $state.raw<CameraPicture | null>(null);
  /** The stream the owner kept from a note: for this camera on this device, or for this view. */
  let kept = $state<KeptNote | null>(null);
  // Whether the live view was opened with Tracks (`analysis.v1` in the `/info` it was made with): the Boxes button, B,
  // the chip and the recorded lanes opened on this screen follow it, not a later `/info`; detection gained or lost
  // mid-session takes effect at the next camera open.
  let viewHasTracks = $state(false);
  /** `/info` as the recorded lanes on this screen see it: Tracks as the camera opened with them, once its live view is made. */
  function laneInfo(info: Info): Info {
    if (picture === null || info.capabilities.includes('analysis.v1') === viewHasTracks) return info;
    const others = info.capabilities.filter((name) => name !== 'analysis.v1');
    return { ...info, capabilities: viewHasTracks ? [...others, 'analysis.v1'] : others };
  }
  // The canvas is placed once the camera may send a picture (turned on, not offline), and kept from then on.
  let streaming = $state(false);
  // Never for a Disabled camera: the page shows the disabled page instead (CameraPage.svelte), and the server refuses its video.
  const pictureReady = $derived(signedIn && healthArrived(drawnHealth) && camera !== undefined && camera.state !== 'disabled');
  $effect(() => {
    if (!pictureReady) return;
    const value = untrack(() => $recorder);
    if (!value) return;
    viewHasTracks = value.info.capabilities.includes('analysis.v1');
    // The stream the owner chose to keep for this camera on this device, from a note, asked for from the start.
    const pinned = readStreamPin(() => localStorage, value.info.id, cameraId);
    untrack(() => { kept = pinned ? { kind: 'kept', profile: pinned, remembered: true } : null; });
    const made = new CameraPicture(cameraId, {
      visible: untrack(() => visible),
      // Health as drawn when the view opens: a stream the server would refuse is never asked for. The last picture is
      // kept, so a change of zoom is drawn at once.
      open: (camera, canvas) => new LiveClient(session.client, value.info, [
        { cameraId: camera, canvas, health: untrack(() => drawnHealth.get(camera)?.streams), keepPicture: true, profile: pinned ?? undefined,
          place: untrack(canvasPlace) },
      ]),
      changed: (next) => { report = next; },
    });
    untrack(() => made.place(canvasPlace()));
    picture = made;
    // The view's own counters, read by tests: nothing on the page follows them per picture. And for tests, the boxes
    // the media worker last drew on the live or the recorded canvas (their places in the picture and on the canvas,
    // and whether their line's ink is there), never any pixel of the picture.
    const unhook = __SW_TEST_HOOKS__ ? [
      testHook('swCameraPicture', (): CameraPictureReadout & { pageWorkMs: number } => ({ ...made.readout(), pageWorkMs: made.pageWorkMs })),
      testHook('swCameraProbe', (lane: 'live' | 'recorded') =>
        lane === 'live' ? made.probe() : recordedClient?.probe() ?? Promise.resolve(null)),
    ] : [];
    return () => {
      made.dispose();
      for (const off of unhook) off();
      picture = null;
      kept = null;
      streaming = false;
      report = NO_PICTURE;
    };
  });
  $effect(() => { if (picture && screen.wantsStream) streaming = true; });
  $effect(() => { picture?.setVisible(visible); });
  $effect(() => { picture?.setHealth(cameraHealth?.streams); });

  function attachPicture(canvas: HTMLCanvasElement) {
    return untrack(() => picture?.attach(canvas));
  }

  // The overlay: shown, and how it changes. Its idle time can be shortened for tests by setting
  // `window.swTestOverlayIdleMs` before the page loads (a test switch; nothing sets it in the product).
  const idleMs = __SW_TEST_HOOKS__ ? overlayIdleMs(testSwitch('swTestOverlayIdleMs')) : OVERLAY_IDLE_MS;
  const motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  let overlay = $state<OverlayView>({ shown: true, motion: motionQuery.matches ? 'none' : 'fade' });
  // The focus can move while the screen is made or taken away, with no root to look in: nothing is in use then.
  const idle = new OverlayIdle((next) => { overlay = next; }, motionQuery.matches, screenClock, idleMs, () => (root ? controlsInUse(root, mouseOver) : false));
  /** The last pointer seen was a mouse or a pen, which rests where it is; a finger doesn't. */
  let pointing = false;
  /** It is over the picture, or over what lies on that. */
  let mouseOver = false;
  // With the timeline down, recorded footage lets them go while it plays, as live does, and paused once the mouse has
  // left the picture.
  $effect(() => { idle.set({ live: !timelineLive && !dockMounted ? playing : live, paused: barOn && !playing }); });
  /** The mouse left the picture, or the window: the buttons and the play bar go together, but for a menu that is open. */
  function mouseLeft() {
    if (!mouseOver) return;
    mouseOver = false;
    if (!idle.leave()) bar.tell('leave');
  }
  $effect(() => {
    const onMotion = () => idle.setReducedMotion(motionQuery.matches);
    const onActivity = (event: PointerEvent) => {
      pointing = event.pointerType !== 'touch';
      if (pointing && !overPicture(root, event.target)) return mouseLeft();
      mouseOver = pointing;
      idle.over();
      if (pointing && event.type === 'pointermove' && event.buttons === 0) bar.move(event.clientX, event.clientY);
    };
    // Out of the window there is no movement to hear.
    const onOut = (event: PointerEvent) => {
      if (event.pointerType !== 'touch' && event.relatedTarget === null && event.buttons === 0) mouseLeft();
    };
    motionQuery.addEventListener('change', onMotion);
    window.addEventListener('pointermove', onActivity, { passive: true });
    window.addEventListener('pointerdown', onActivity, { passive: true });
    document.addEventListener('pointerout', onOut, { passive: true });
    return () => {
      motionQuery.removeEventListener('change', onMotion);
      window.removeEventListener('pointermove', onActivity);
      window.removeEventListener('pointerdown', onActivity);
      document.removeEventListener('pointerout', onOut);
      idle.dispose();
    };
  });

  // A focus that moves into the controls or out of them: what holds the overlay up is looked at again (`controlsInUse`).
  function onFocusIn(event: FocusEvent) {
    if (drawerOpen && drawerPanel && event.target instanceof HTMLElement && drawerPanel.contains(event.target)) {
      lastDrawerFocus = event.target;
    }
    idle.look();
    bar.look();
  }
  /** The keyboard goes to the screen itself. */
  const focusScreen = () => root.closest<HTMLElement>('main[data-screen]')?.focus({ preventScroll: true });
  // What the overlay's row gives up, first to last, when it is short of room (`bar-fit.ts`): without
  // the bar over it its tools too (F and I still work, and Full screen is in the timeline's ⋯ menu); under the bar, where
  // the events can leave it 340 px, at last its one line.
  const ROW_STEPS = ['performance', 'full-screen', 'recorded', 'boxes-state', 'stream'];
  const ROW_STEPS_UNDER_BAR = ['recorded', 'boxes-state', 'stream', 'lines'];
  /** On a phone held upright a recording's day goes before the camera's name is cut short. */
  const ROW_STEPS_PHONE = ['recorded-day'];
  /** The least of a long camera's name that is still worth reading beside the tools, in CSS px; under the bar, all of it. */
  const NAME_MIN_PX = 88;
  let rowText = $state<HTMLElement>();
  $effect(() => {
    if (!overlayBar || !rowText) return;
    const row = overlayBar;
    const steps = phonePortrait ? ROW_STEPS_PHONE : hasBar ? ROW_STEPS_UNDER_BAR : ROW_STEPS, least = phonePortrait || hasBar ? Infinity : NAME_MIN_PX;
    const over = () => {
      const name = row.querySelector('#camera-name :is(.label, .plain)');
      return runsOver(row) || (name !== null && runsOver(name) && name.clientWidth < least);
    };
    const stop = fitBar(row, rowText, () => {
      const focused = document.activeElement;
      if (focused && row.contains(focused) && focused.getClientRects().length === 0) focusScreen();
    }, { steps, over });
    return () => {
      stop();
      delete row.dataset.fit;
    };
  });
  /** What hangs from a button over the picture stays under it, or closes when the button has gone. */
  function followButtons() {
    boxesMenuRef?.place();
    soundMenuRef?.place();
    switcher?.follow();
  }
  $effect(() => {
    void hasBar;
    void phonePortrait;
    untrack(followButtons);
  });
  /** The Boxes menu closed with nothing to give the focus back to: to the Boxes button there is now, else the screen. */
  let boxesMenuWasOpen = false;
  async function boxesMenuToggled(open: boolean) {
    const closed = boxesMenuWasOpen && !open;
    boxesMenuWasOpen = open;
    if (!closed) return;
    await tick();
    // Its link to Settings closes it too: the focus is the dialog's.
    if (currentRoute().screen === 'settings') return;
    const focused = document.activeElement;
    if (screenGone || (focused && focused !== document.body && focused.getClientRects().length > 0)) return;
    const button = root.querySelector<HTMLElement>('[data-boxes-button]');
    if (overlay.shown) button?.focus({ preventScroll: true });
    if (!button || document.activeElement !== button) focusScreen();
  }

  // A button clicked with the mouse keeps the focus and doesn't hold the overlay up. Once it has faded it gives the focus
  // back to the screen: Space there plays and pauses, and never presses a button nobody can see.
  $effect(() => {
    if (overlay.shown) return;
    const focused = document.activeElement;
    if (focused instanceof HTMLElement && root.contains(focused) && focused.closest('[data-camera-bar], .overlay')) {
      focusScreen();
      if (document.activeElement === focused) focused.blur();
    }
  });

  // The screen's own size gives the panel's layout (side, stacked or floating); the dock's own width gives its
  // arrangement (until it is first measured, the screen's). The dock's width is measured on a line of no height across
  // it and taken in the next frame: a new arrangement changes the sizes of the dock and its track, which would
  // otherwise be seen again in the observers' same pass. One observer watches both.
  let size = $state({ width: window.innerWidth, height: window.innerHeight });
  let dockWidth = $state(0);
  $effect(() => {
    let frame = 0;
    let nextSize = untrack(() => size);
    let nextDockWidth = untrack(() => dockWidth);
    let nextDockHeight = untrack(() => dockHeight);
    const schedule = () => {
      frame ||= requestAnimationFrame(() => {
        frame = 0;
        untrack(() => {
          if (nextSize.width !== size.width || nextSize.height !== size.height) size = nextSize;
          if (nextDockWidth !== dockWidth) dockWidth = nextDockWidth;
          if (nextDockHeight !== dockHeight) dockHeight = nextDockHeight;
        });
      });
    };
    const observer = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const { width, height } = entry.contentRect;
        if (entry.target === root) {
          nextSize = { width, height };
          schedule();
        } else if (entry.target === dockElement) {
          nextDockHeight = entry.borderBoxSize?.[0]?.blockSize ?? entry.target.getBoundingClientRect().height;
          schedule();
        } else {
          nextDockWidth = width;
          schedule();
        }
      }
    });
    observer.observe(root);
    observer.observe(dockElement);
    observer.observe(dockWidthLine);
    return () => {
      observer.disconnect();
      if (frame !== 0) cancelAnimationFrame(frame);
    };
  });
  $effect(() => {
    const onResize = () => {
      const width = window.innerWidth;
      const height = window.innerHeight;
      if (width !== viewport.width || height !== viewport.height) viewport = { width, height };
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  });
  const layout = $derived(panelLayoutFor(size.width, size.height));
  const phonePortrait = $derived(phonePortraitFor(viewport.width, viewport.height, embedded));
  /** The Mac app's bar over the picture, with its tabs and tools; without it the tools are in the overlay's row. */
  const hasBar = $derived(!embedded && titleBarFor(size.width, size.height));
  const arrangement = $derived(dockArrangement(layout, dockWidth > 0 ? dockWidth : size.width));

  // The panel is there for a camera in the catalog, signed in; the address may ask for it before the catalog is in.
  const panelAvailable = $derived(signedIn && camera !== undefined && camera.state !== 'disabled');

  // The timeline and the events follow the address: a tap, a key or a button writes `panel` or `events` in place, and the
  // address moves them. A camera opened with either opens with it up, at once.
  // On a phone held upright it opens with the timeline up, written to the address like any other coming up.
  const opensUp = !embedded && untrack(() => panelOnOpening(currentRoute(), cameraId, phonePortrait));
  let panelAsked = $state(embedded || opensUp);
  let eventsAsked = $state(!embedded && eventsInRoute(currentRoute(), cameraId));
  $effect(() => {
    if (embedded) return;
    if (opensUp && !panelInRoute(currentRoute(), cameraId)) untrack(() => {
      const address = addressWithPanel(currentRoute(), true);
      if (address !== null) replace(address);
    });
    return subscribeRoute((route) => {
      panelAsked = panelInRoute(route, cameraId);
      eventsAsked = eventsInRoute(route, cameraId);
    });
  });
  let phase = $state<PanelPhase>(untrack(() => (panelAsked ? 'up' : 'down')));
  /** The events column's own coming and going (the side layout). */
  let columnPhase = $state<PanelPhase>(untrack(() => (eventsAsked ? 'up' : 'down')));
  const motion = new PanelMotion((next) => { phase = next; }, untrack(() => panelAsked), motionQuery.matches, screenClock);
  const columnMotion = new PanelMotion((next) => { columnPhase = next; }, untrack(() => eventsAsked), motionQuery.matches, screenClock);
  $effect(() => {
    const asked = panelAsked, events = eventsAsked;
    untrack(() => {
      for (const [each, up] of [[motion, asked], [columnMotion, events]] as const) {
        // The preference as it is now, even if its change has not been told yet.
        each.setReducedMotion(motionQuery.matches);
        if (up) each.open(); else each.close();
      }
    });
  });
  $effect(() => {
    const onMotion = () => {
      motion.setReducedMotion(motionQuery.matches);
      columnMotion.setReducedMotion(motionQuery.matches);
      eventsList?.setReducedMotion(motionQuery.matches);
    };
    motionQuery.addEventListener('change', onMotion);
    return () => {
      motionQuery.removeEventListener('change', onMotion);
      motion.dispose();
      columnMotion.dispose();
    };
  });
  /** The dock is in its place: the panel is up, coming up or going down, and may be shown. */
  const dockMounted = $derived(panelAvailable && phase !== 'down');
  const panelUp = $derived(panelAvailable && (phase === 'up' || phase === 'opening'));
  /** The floating dock fades with the overlay; anywhere else it shows while it is in its place. */
  const dockShown = $derived(dockMounted && (layout !== 'floating' || overlay.shown));
  /** Analysis events exist for this sign-in (`analysis.v1` advertised). */
  const hasAnalysis = $derived($sessionEvents !== null);
  /** The events have a place of their own beside the picture, with their own button and key: the side layout. */
  const eventsColumn = $derived(panelAvailable && hasAnalysis && !embedded && layout === 'side');
  /** What the events region follows: itself as a column, the timeline as the list under the dock. */
  const eventsPhase = $derived(layout === 'side' ? columnPhase : phase);
  /** The events region is in its place: up, coming up or going down. None on a phone held sideways, nor without analysis. */
  const eventsMounted = $derived(panelAvailable && hasAnalysis && !embedded && layout !== 'floating' && eventsPhase !== 'down');
  const eventsAway = $derived(!eventsMounted || eventsPhase === 'closing');
  /** The events column is up, or coming up. */
  const eventsUp = $derived(eventsColumn && !eventsAway);

  let dockElement: HTMLElement;
  let dockHeight = $state(0);
  let eventsElement: HTMLElement;
  let dockWidthLine: HTMLElement;
  let dock: ReturnType<typeof CameraDock> | undefined = $state();
  let streamChipRef: ReturnType<typeof StreamChip> | undefined = $state();
  let boxesMenuRef: ReturnType<typeof BoxesMenu> | undefined = $state();
  let soundMenuRef: ReturnType<typeof SoundMenu> | undefined = $state();
  let talkRef: ReturnType<typeof CameraTalk> | undefined = $state();
  let timelineButton: HTMLButtonElement | undefined = $state();
  let eventsButton: HTMLButtonElement | undefined = $state();

  // Phone portrait alternative: when space left under the dock holds fewer than two full event rows (measured from
  // the rendered list once two rows exist, with ±8 px hysteresis), the picture centres above the dock and events live in
  // a 64%-height drawer whose handle sits under the dock.
  let measuredTwoRows = $state<{ heightPx: number; widthPx: number } | null>(null);
  let eventsDrawer = $state(false);
  let drawerDecided = false;
  let drawerHadMeasurement = false;
  $effect(() => {
    void cameraId;
    measuredTwoRows = null;
    drawerHadMeasurement = false;
  });
  let drawerOpen = $state(false);
  let drawerDragY = $state(0);
  let drawerDragging = $state(false);
  let drawerDrag: { id: number; startY: number } | null = null;
  let drawerHandle: HTMLButtonElement | undefined = $state();
  let drawerCloseHandle: HTMLButtonElement | undefined = $state();
  let drawerPanel: HTMLDivElement | undefined = $state();
  let lastDrawerFocus: HTMLElement | null = null;
  let releaseDrawerBackground = () => {};
  const allEventsHref = $derived(formatRoute({ screen: 'events', query: { cams: [cameraId] } }));
  function onDrawerLayer(node: HTMLElement) {
    const release = releaseDrawerBackground = inertOutside(node);
    return release;
  }
  function focusInDrawer() {
    if (!drawerPanel?.contains(lastDrawerFocus) || !tryFocus(lastDrawerFocus)) drawerCloseHandle?.focus({ preventScroll: true });
  }
  function restoreFocusAfterDrawer() {
    releaseDrawerBackground();
    const back = () => {
      const down = !panelUp || phase === 'closing';
      if (down) timelineButton?.focus({ preventScroll: true });
      return down || (eventsDrawer && tryFocus(drawerHandle));
    };
    if (!back()) void tick().then(() => { if (!back() && !dock?.focusFirstControl()) timelineButton?.focus({ preventScroll: true }); });
  }
  $effect(() => {
    if (!eventsDrawer || !eventsMounted || phase === 'closing') untrack(() => closeDrawer());
  });
  function openDrawer() {
    if (!eventsDrawer) return;
    drawerOpen = true;
    drawerDragY = 0;
    void tick().then(() => drawerCloseHandle?.focus({ preventScroll: true }));
  }
  function closeDrawer(refocus = true) {
    if (!drawerOpen) return;
    drawerOpen = false;
    drawerDragY = 0;
    drawerDragging = false;
    drawerDrag = null;
    lastDrawerFocus = null;
    if (refocus) restoreFocusAfterDrawer();
    else releaseDrawerBackground();
  }
  function onDrawerKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
        closeDrawer();
      }
      return;
    }
    if (drawerPanel && holdTab(drawerPanel, event)) event.stopPropagation();
  }
  function onDrawerHandleDown(event: PointerEvent) {
    if (event.button !== 0 || drawerDrag) return;
    drawerDrag = { id: event.pointerId, startY: event.clientY };
    drawerDragging = true;
    drawerDragY = 0;
    try { (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId); } catch { /* pointer gone */ }
  }
  function onDrawerHandleMove(event: PointerEvent) {
    if (!drawerDrag || drawerDrag.id !== event.pointerId) return;
    drawerDragY = Math.max(0, event.clientY - drawerDrag.startY);
  }
  function onDrawerHandleUp(event: PointerEvent) {
    if (!drawerDrag || drawerDrag.id !== event.pointerId) return;
    const dy = event.clientY - drawerDrag.startY;
    drawerDrag = null;
    drawerDragging = false;
    if (dy >= EVENTS_DRAWER_CLOSE_PX || Math.abs(dy) <= TAP_SLOP_PX) closeDrawer();
    else drawerDragY = 0;
  }
  function onDrawerHandleCancel(event: PointerEvent) {
    if (!drawerDrag || drawerDrag.id !== event.pointerId) return;
    drawerDrag = null;
    drawerDragging = false;
    drawerDragY = 0;
  }

  function setPanel(up: boolean) {
    if (embedded) return;
    if (!up && (dockElement?.contains(document.activeElement) || (layout !== 'side' && eventsElement?.contains(document.activeElement)))) {
      timelineButton?.focus({ preventScroll: true });
    }
    const address = addressWithPanel(currentRoute(), up);
    if (address !== null) replace(address);
  }
  function setEvents(up: boolean) {
    if (!up && eventsElement?.contains(document.activeElement)) eventsButton?.focus({ preventScroll: true });
    const address = addressWithEvents(currentRoute(), up);
    if (address !== null) replace(address);
  }
  const togglePanel = () => {
    areaOpened.panel = false;
    if (panelAvailable) setPanel(!panelUp);
  };
  // A control that moves a panel (its button, T, V, Esc) drops a picture tap still waiting for a second, so the tap
  // cannot undo it when its wait ends.
  const panelControl = (up: boolean) => {
    cancelPendingTap();
    areaOpened.panel = false;
    setPanel(up);
  };
  const eventsControl = (up: boolean) => {
    cancelPendingTap();
    areaOpened.events = false;
    setEvents(up);
  };
  const onTimelineButton = () => { if (panelAvailable) panelControl(!panelUp); };
  // Going into full screen is for the picture alone: the timeline and the events go down with it, as in the Mac app,
  // whichever control asked (F, the button, ⋯). Either can come up again there.
  let pageFull = $state(document.fullscreenElement !== null);
  $effect(() => {
    if (embedded) return;
    const changed = () => {
      pageFull = document.fullscreenElement !== null;
      if (!pageFull) return;
      if (panelAsked) panelControl(false);
      if (eventsAsked) eventsControl(false);
    };
    document.addEventListener('fullscreenchange', changed);
    return () => document.removeEventListener('fullscreenchange', changed);
  });

  // The dock comes up from below and goes down over the motion tokens' times, and so does the list under it; the events
  // column comes from the right. By the Web Animations API (nothing in a style attribute); under reduced motion the
  // phases skip the moves and nothing animates.
  function slide(element: HTMLElement | undefined, p: PanelPhase, from: string): Animation | null {
    if ((p !== 'opening' && p !== 'closing') || !element) return null;
    const easing = getComputedStyle(element).getPropertyValue('--sw-ease-out').trim() || 'ease-out';
    const away = { transform: from, opacity: 0 };
    const home = { transform: 'none', opacity: 1 };
    return p === 'opening'
      ? element.animate([away, home], { duration: PANEL_IN_MS, easing })
      : element.animate([home, away], { duration: PANEL_OUT_MS, easing, fill: 'forwards' });
  }
  $effect(() => {
    const p = phase;
    const move = untrack(() => slide(dockElement, p, 'translateY(100%)'));
    return () => move?.cancel();
  });
  $effect(() => {
    const p = eventsPhase;
    const move = untrack(() => (eventsMounted ? slide(eventsElement, p, layout === 'side' ? 'translateX(100%)' : 'translateY(100%)') : null));
    return () => move?.cancel();
  });

  // The dock is taken away while it goes down, while it is down and while the floating dock is faded: it takes no
  // input then (inert), a gesture under way on its track is taken back with nothing committed, and the pointer and
  // keyboard focus it held no longer hold the overlay.
  const dockAway = $derived(!dockShown || phase === 'closing');
  $effect(() => {
    if (!dockAway) return;
    untrack(() => {
      dock?.cancel();
      idle.look();
    });
  });

  // The overlay stays with the timeline or the events on a desktop and a phone held upright, and through any gesture on
  // the track.
  let busy = $state(false);
  $effect(() => { idle.set({ pinned: overlayPinned(layout, dockMounted || eventsMounted) }); });
  $effect(() => { idle.set({ busy }); });

  // A finger's tap on the picture (not a drag, a swipe or a pinch) brings the timeline up or takes it down; with the
  // buttons faded it only brings them back, and with recorded footage and no timeline it shows or hides the play bar
  // and the buttons. A mouse's click does nothing but on
  // a box, as in the Mac app (`tapAction`). Whether they were shown is taken as the press begins, before the window's
  // listener brings them back for it.
  //
  // The same presses drive the picture's zoom (`PictureGestures`): a drag selects, a pinch zooms, a zoomed picture
  // moves under a finger or ⌘/Ctrl + drag. With `DOUBLE_TAP_ZOOM` off, as it is, a tap acts at
  // once. With it on, a tap waits `DOUBLE_TAP_MS` before it acts, and a second tap within that
  // time and `DOUBLE_TAP_PX` is a double instead: zoomed, it resets the zoom; at 1×, it zooms to 2.5×
  // centred where it is. The first tap of a double never acts.
  const taps = new TapWatch();
  let shownAtPress = true;
  let barAtPress = false;
  let barMenuAtPress = false;
  const zoomTaps = new ZoomTaps((ms, run) => screenClock.after(ms, run));
  function cancelPendingTap() {
    zoomTaps.cancel();
  }
  $effect(() => () => cancelPendingTap());
  const onControl = (target: EventTarget | null) => target instanceof Element && target.closest('.overlay, [data-play-bar], a, button, input') !== null;
  // A mouse or pen press is a tap within the selection's threshold, so a press is either; a finger keeps
  // the tap's own slop.
  // On a Mac, Ctrl with the main button is a secondary click: no tap (as the right button) and no gesture.
  const apple = applePlatform();
  const tapPointer = (event: PointerEvent) => ({ id: event.pointerId, x: event.clientX, y: event.clientY, t: event.timeStamp,
    button: pressModifiers(event, apple).secondary ? 2 : event.button, slop: event.pointerType === 'touch' ? undefined : SELECT_START_PX });
  const gesturePointer = (event: PointerEvent) => ({
    id: event.pointerId, x: event.clientX, y: event.clientY, kind: event.pointerType, button: event.button, ...pressModifiers(event, apple),
  });
  // A sideways swipe with one finger on the picture at 1× goes to the previous or next camera in the grid's order.
  const swipe = new SwipeWatch();
  const swipePointer = (event: PointerEvent) => ({ id: event.pointerId, x: event.clientX, y: event.clientY, t: event.timeStamp });
  function onStageDown(event: PointerEvent) {
    if (event.pointerType !== 'touch') bar.at(event.clientX, event.clientY);
    if (onControl(event.target)) {
      taps.cancel();
      bar.tell('use');
      return;
    }
    // Another finger's press is part of the first one's gesture.
    if (event.isPrimary) barAtPress = barUp;
    bar.tell('press');
    if (event.pointerType === 'touch' && event.isPrimary && !embedded && !pictureZoomed && !areaOn) swipe.down(swipePointer(event));
    shownAtPress = overlay.shown;
    taps.down(tapPointer(event));
    const pressed = gesturePointer(event);
    const draws = areaOn && pressed.button === 0 && !pressed.modifier && !pressed.secondary && areaDraw.down(areaPointer(event), !gestures.busy);
    if (gestures.down(pressed) || draws) {
      try { stage.setPointerCapture(event.pointerId); } catch { /* a pointer no longer down */ }
    }
  }
  function onStageUp(event: PointerEvent) {
    if (event.pointerType !== 'touch') bar.at(event.clientX, event.clientY);
    gestures.up(gesturePointer(event));
    bar.tell('release');
    // A drag that drew is no tap; and before there is an outline a tap does nothing.
    if (areaOn && (areaDraw.up(areaPointer(event)) || !areaPoints)) {
      taps.cancel(event.pointerId);
      return;
    }
    const step = event.pointerType === 'touch' ? swipe.up(swipePointer(event)) : null;
    if (step !== null) {
      taps.cancel(event.pointerId);
      switchTo(neighbour(listOrder(listsNow()), cameraId, step));
      return;
    }
    if (!taps.up(tapPointer(event))) return;
    const barThen = !barOn || timelineLive ? null : barAtPress ? 'shown' : 'hidden';
    const closedMenu = barMenuAtPress;
    const toggle = (chromeShown: boolean) => {
      if (!panelAvailable || embedded) return;
      // A finger that closed the bar's Save menu did that alone.
      if (closedMenu && event.pointerType !== 'mouse') {
        if (barThen) bar.tell('tap-on');
        return;
      }
      const action = tapAction({ chromeShown, mouse: event.pointerType === 'mouse', bar: barThen });
      if (action === 'toggle') togglePanel();
      else if (action === 'show-bar') bar.tell('tap-on');
      else if (action === 'hide-bar') {
        bar.tell('tap-off');
        idle.hide();
      }
    };
    // Each tap waits for a second; a double (no tap) resets a zoom or zooms in there, a tap of its own acts after its wait.
    const chromeShown = shownAtPress;
    const point = { x: event.clientX, y: event.clientY, t: event.timeStamp };
    // A tap on a box opens its event at once; anywhere else it does what it did.
    tapBox(event, () => {
      // Double-tap and double-click zoom are switched off (`DOUBLE_TAP_ZOOM`): a tap acts at once.
      if (!DOUBLE_TAP_ZOOM) {
        toggle(chromeShown);
        return;
      }
      if (!zoomTaps.tap(point, () => toggle(chromeShown))) return;
      const box = pictureBox();
      const at = box ? { x: (point.x - box.left) / box.width, y: (point.y - box.top) / box.height } : { x: 0.5, y: 0.5 };
      setZoom(doubleTapZoom(zoom, at, MAX_LEVEL, part));
    });
  }

  // Boxes take presses: a tap or click on a box opens its event at once (no wait for a second click, and no double-click on a box), with the timeline and the events left as
  // they are, as in the Mac app; a mouse or pen
  // over a box draws it focused (its fill and full label). The media worker knows where it drew each box, so a point
  // is asked of the view on screen; a tap with no box there, or a box whose track is in no event, does what a tap on
  // the picture does.
  // The events player draws its event's tracks (and its own region box, for left/removed objects) in full and any other faint (17.3), on both lanes.
  let eventTracks: readonly string[] | null = null;
  const eventTracksKey = $derived(embed ? `${embed.event.id}|${(embed.tracks ?? []).join(',')}` : null);
  $effect(() => {
    void eventTracksKey;
    const live = picture;
    untrack(() => {
      eventTracks = embed ? [...(embed.tracks ?? []), eventRegionIdentity(embed.event.id)] : null;
      live?.setEventTracks(eventTracks);
      recordedClient?.setEventTracks(eventTracks);
    });
  });
  const eventRegions = $derived.by(() => collectEventRegions({
    track: trackLeftObjects,
    rows: listSnapshot.rows,
    embed: embed?.item ?? null,
    linked: routeRegionItem,
    selectedId: selectedEventId,
  }));
  $effect(() => {
    const regions = eventRegions;
    const live = picture;
    untrack(() => {
      live?.setEventRegions(regions);
      recordedClient?.setEventRegions(regions);
    });
  });
  let screenGone = false;
  $effect(() => () => { screenGone = true; });
  /**
   * The view on screen while it draws boxes this screen can take presses on, or null: null too wherever the renderer
   * draws no box (no class on, the whole picture under 320 CSS px wide, key pictures only), so nothing asks the worker
   * there. The lane is the picture's own client, the same object for as long as it shows.
   */
  function boxLane(): BoxLane | null {
    if (!boxesHere || !signedIn || !panelAvailable) return null;
    const device = $deviceSettings;
    if (!boxesDrawable({
      on: device.boxes,
      classes: device.boxesPeople || device.boxesVehicles || device.boxesAnimals || device.boxesOther || eventRegions.length > 0,
      drawnWidth: fitted.width * zoom.level,
      keyPicturesOnly: !timeline.live && playing && keyPicturesOnly(speed),
    })) return null;
    // A still between events covers the picture and has no boxes.
    if (gapStillShown) return null;
    // So does an enhanced picture: nobody can see what they would press.
    if (enhanceView.kind === 'on') return null;
    if (recordedOn) return recordedClient;
    return report.pictured ? picture : null;
  }
  /** A point of the page as fractions of the picture's canvas, or null outside it. */
  function canvasPoint(clientX: number, clientY: number) {
    const { left, top, width, height } = inArea.canvas;
    if (!stage || !(width > 0) || !(height > 0)) return null;
    const rect = stage.getBoundingClientRect();
    const x = (clientX - rect.left - left) / width, y = (clientY - rect.top - top) / height;
    return x >= 0 && x <= 1 && y >= 0 && y <= 1 ? { x, y } : null;
  }
  // Each press lives until the person moves on (box-press.ts): a newer press, an event picked, Go live, a seek, a change
  // of lane or picture, the panel closing or the screen going end it, and it does nothing after 1.5 s.
  const presses = new BoxPresses();
  $effect(() => () => presses.end());
  const grantsState = session.grants;
  /** The session may open this camera's recordings from a box now: its grants current, with playback for it. */
  const mayOpen = $derived(playbackAllowed($session.phase === 'signed-in' ? $session.session : null, cameraId, $grantsState.ready));
  /** Frame steps taken here (`,` and `.`): each ends a pending press. */
  let frameSteps = $state(0);
  function tapBox(event: PointerEvent, otherwise: () => void) {
    const lane = boxLane();
    const at = canvasPoint(event.clientX, event.clientY);
    // Only a session whose grants are current and give playback of this camera opens an event from a box, read at the
    // press and again before it opens; otherwise the press is the plain tap.
    if (!lane || !at || !mayOpen) {
      presses.end();
      otherwise();
      return;
    }
    const fallbackUs = timeline.live ? serverNow() : pv.heldUs ?? pv.pictureUs ?? null;
    const press = presses.start(pressScene);
    // The release's time on the clock the media worker stamps its drawings with: the press is answered from the drawing
    // that was on screen then.
    const releasedAt = performance.timeOrigin + event.timeStamp;
    void pressOutcome(press, () => lane.hit(at.x, at.y, event.pointerType === 'touch', releasedAt), (hit, signal) => findBoxEvent(hit, cameraId, fallbackUs, {
      known: () => boxKnownIncidents(),
      fetch: (query, signal) => session.client.incidents(query, signal),
      track: (track, signal) => session.client.track(track, signal),
    }, signal), () => mayOpen).then((outcome) => {
      if (screenGone || outcome.kind === 'none') return;
      if (outcome.kind === 'toggle') {
        otherwise();
        return;
      }
      if (!press.live) return;
      const target = { ...eventTarget(outcome.item), classes: classesOf(outcome.item) };
      cancelPendingTap();
      pickEvent(target, { kind: 'clip' });
      if (embedded) onpicked?.(target);
    });
  }
  const classesOf = (item: IncidentItem) => incidentToTimelineEvent(item, $sessionEvents?.live.parents ?? new Map()).classes;
  /** The incidents this screen holds now: the sign-in's open and closing ones, and the camera's list. */
  function* boxKnownIncidents() {
    const live = $sessionEvents?.live;
    if (live) {
      yield* live.open.values();
      yield* live.closing.values();
    }
    for (const row of listSnapshot.rows) yield* row.members;
    yield* trackLeftObjects;
    if (embed?.item) yield embed.item;
    if (routeRegionItem) yield routeRegionItem;
  }
  let overBox = $state(false);
  const hover = new BoxHover({ lane: () => boxLane(), changed: (over) => { overBox = over; } });
  $effect(() => () => hover.dispose());
  // The view that draws boxes, compared as itself: `pv` is a new object for every recorded picture, so an effect reading
  // it would end the hover several times a second while a recording plays.
  const drawingLane = $derived(boxLane());
  // Another view on screen, no view any more (a still between events took over) or other box settings: the hover starts
  // afresh where the pointer is, and a reply on its way is dropped.
  $effect(() => {
    void drawingLane;
    void $deviceSettings;
    untrack(() => hover.redrawn());
  });
  function onWheel(event: WheelEvent) {
    if (event.target instanceof Element && event.target.closest('a, button, input, [data-play-bar]')) return;
    const took = gestures.wheel({
      x: event.clientX, y: event.clientY, dx: event.deltaX, dy: event.deltaY, mode: event.deltaMode,
      zoomKey: event.ctrlKey || event.metaKey, shift: event.shiftKey,
    });
    if (!took) return;
    event.preventDefault();
    bar.tell('press');
  }
  // Safari's own pinch events (a trackpad pinch on a Mac): a gesture with a scale and a point.
  type SafariGesture = Event & { scale?: number; clientX?: number; clientY?: number };
  function onGestureStart(event: SafariGesture) {
    if (!gestures.gestureStart(event.clientX ?? NaN, event.clientY ?? NaN)) return;
    event.preventDefault();
    bar.tell('press');
  }
  function onGestureChange(event: SafariGesture) {
    if (gestures.gestureChange(event.scale ?? 1)) event.preventDefault();
  }
  function onGestureEnd(event: SafariGesture) {
    gestures.gestureEnd();
    event.preventDefault();
  }
  function watchTaps(element: HTMLElement) {
    const move = (event: PointerEvent) => {
      taps.move(tapPointer(event));
      gestures.move(gesturePointer(event));
      if (areaOn) areaMove(event);
      const at = event.pointerType !== 'touch' && event.buttons === 0 ? canvasPoint(event.clientX, event.clientY) : null;
      if (at) hover.move(at.x, at.y);
      else hover.leave();
    };
    // Also where the picture no longer gets this pointer (capture lost, its release may land elsewhere): the gesture ends
    // where it is.
    const cancel = (event: PointerEvent) => {
      taps.cancel(event.pointerId);
      gestures.cancel(event.pointerId);
      areaDraw.putBack(event.pointerId);
      swipe.cancel(event.pointerId);
      bar.tell('release');
    };
    const leave = (event: PointerEvent) => {
      taps.cancel(event.pointerId);
      hover.leave();
    };
    const blur = () => {
      taps.cancel();
      gestures.cancel();
      areaDraw.putBack();
      swipe.cancel();
      hover.leave();
    };
    // A button down ends the hover and its resting poll; the next move with no button starts it again.
    const down = () => hover.leave();
    // Any other finger on the page, on the picture or off it, makes a swipe under way none.
    const touched = (event: PointerEvent) => {
      // Looked at here, before the press closes the menu.
      if (event.isPrimary) barMenuAtPress = barSaveOpen;
      if (event.pointerType === 'touch') swipe.touched(event.pointerId);
    };
    const watching = new AbortController(), { signal } = watching;
    document.addEventListener('pointerdown', touched, { capture: true, signal });
    element.addEventListener('pointerdown', onStageDown, { signal });
    element.addEventListener('pointerdown', down, { signal });
    element.addEventListener('pointermove', move, { passive: true, signal });
    element.addEventListener('pointerup', onStageUp, { signal });
    element.addEventListener('pointercancel', cancel, { signal });
    element.addEventListener('pointerleave', leave, { signal });
    element.addEventListener('lostpointercapture', cancel, { signal });
    window.addEventListener('blur', blur, { signal });
    element.addEventListener('wheel', onWheel, { passive: false, signal });
    element.addEventListener('gesturestart', onGestureStart, { signal });
    element.addEventListener('gesturechange', onGestureChange, { signal });
    element.addEventListener('gestureend', onGestureEnd, { signal });
    return () => {
      watching.abort();
      taps.cancel();
      gestures.cancel();
    };
  }

  // The timeline: the view the track shows and whether it is live, now, and what the person does with it. Now is the
  // server's time as this client estimates it (`session.serverNowUs`: every footage time is the server's); while live
  // and no gesture is under way the view follows it.
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const serverNow = () => session.serverNowUs();
  let nowUs = $state(serverNow());
  /** Now moves up to ten times a second for the track; what is said in words goes by the second. */
  const secondUs = $derived(Math.floor(nowUs / SEC_US) * SEC_US);
  let trackWidth = $state(0);
  // The person's own scale, and the visits that go back to it (`camera-scale.ts`). `timeline` is where the track is, or
  // is on its way to: what is asked of the server and every word go by it. `drawnView` is the track on the way there.
  const scale = new CameraScale({
    nowUs: untrack(() => nowUs),
    own: ownSpan,
    still: () => motionQuery.matches || document.hidden || trackWidth === 0,
    clock: {
      now: () => performance.now(),
      frame: (run) => {
        const id = requestAnimationFrame(run);
        return () => cancelAnimationFrame(id);
      },
    },
    changed: () => {
      timeline = scale.timeline;
      drawnView = scale.drawn;
      visiting = scale.visiting;
      ownSpanUs = scale.ownSpanUs;
    },
  });
  let timeline = $state.raw<DockTimeline>(scale.timeline);
  let drawnView = $state.raw<TimelineView>(scale.drawn);
  /** The timeline has a scale that isn't the person's: the span label is the way back. */
  let visiting = $state(false);
  let ownSpanUs = $state(scale.ownSpanUs);
  $effect(() => () => scale.dispose());
  $effect(() => {
    const width = trackWidth;
    untrack(() => scale.width(width));
  });
  // Follows now while live. It reads live through a derived value, so a write to the timeline (Go live, a zoom, the
  // width) does not run it again with a now older than the one the write used.
  const timelineLive = $derived(timeline.live);
  $effect(() => {
    if (!timelineLive || busy) return;
    const now = nowUs;
    untrack(() => scale.follow(now));
  });
  // Now moves while the dock is shown and so is the tab: as often as the track's picture would move by half a device
  // pixel, and at each whole second for the status; never while the dock is down or the floating dock is faded (each
  // step that needs now takes it afresh, and the clock takes it at once when the dock shows again).
  $effect(() => {
    if (!dockShown || !visible) return;
    let cancel = () => {};
    const tick = () => {
      const us = serverNow();
      nowUs = us;
      const ms = us / 1_000;
      const { spanUs, widthPx } = untrack(() => timeline.view);
      cancel = screenClock.after(nowTickDelayMs(spanUs, untrack(() => trackWidth) > 0 ? widthPx : 0, untrack(() => ratio), ms), tick);
    };
    tick();
    return () => cancel();
  });

  // Each takes now afresh, so a step taken between ticks (or with the clock stopped) uses the time it was taken at.
  // A release away from live seeks the recorded lane there; one that goes live, and Go live, turn the picture live.
  const release = (r: Release, tap = false) => {
    nowUs = serverNow();
    if (scale.release(r, nowUs, tap)) toLive();
    else playback.release(timeline.view.playheadUs, coverage.earliestUs);
  };
  const backToLive = () => {
    nowUs = serverNow();
    scale.goLive(nowUs);
    toLive();
  };
  function toLive() {
    selectedEvent = null;
    routeRegionItem = null;
    eventsList?.cancelPendingStep();
    playback.goLive();
    card.close();
  }
  const zoomTo = (spanUs: number) => { nowUs = serverNow(); scale.zoom(spanUs, nowUs); };

  // Jumps: the 30 s buttons and their hold menu, ‹ ›, the calendar and the keys. Where each lands is
  // `camera-transport.ts`'s; a jump to a recorded time seeks there, and goes on playing when it was playing.
  // The oldest footage known (`knownOldest`): with the panel still down, before coverage loads, the mirror's.
  const jumpFrom = () => ({ live: timeline.live, playheadUs: timeline.view.playheadUs, nowUs, earliestUs: oldest.anyUs, timeZone });
  function jumpTo(outcome: JumpOutcome) {
    if (outcome.kind === 'none') return;
    if (outcome.kind === 'live') {
      backToLive();
      return;
    }
    card.close();
    scale.moveTo(outcome.timeUs);
    playback.jump(outcome.timeUs, oldest.anyUs);
  }
  function onJump(jump: Jump) {
    nowUs = serverNow();
    jumpTo(jumpOutcome(jumpFrom(), jump));
  }
  function onPickDay(key: string) {
    nowUs = serverNow();
    jumpTo(calendarOutcome(jumpFrom(), key));
  }

  // Play's speed: kept while live for the next play; the speed menu and J K L.
  let speed = $state(NORMAL_RATE);
  function onSpeed(next: number) {
    speed = next;
    if (clipEnded) playClipAgain();
    playback.setSpeed(next);
  }

  // Search an area (area-search.ts): while it is on, one pointer's drag draws or changes the outline, and the list, the
  // timeline and [ ] have only what reached it. It is the screen's alone: another camera or
  // another screen ends it, and nothing keeps it.
  let areaOn = $state(false);
  /** The outline as drawn, and as it is searched for: a hand still at it changes only the first. */
  let areaPoints = $state.raw<readonly Point[] | null>(null);
  let areaSought = $state<string | null>(null);
  /** What the search brought up, until the person uses its button: that closes again with the search. */
  const areaOpened = { panel: false, events: false };
  const areaOffered = $derived(!embedded && panelAvailable && ($recorder?.info.capabilities.includes(AREA_CAPABILITY) ?? false)
    && playbackAllowed($session.phase === 'signed-in' ? $session.session : null, cameraId));
  const areaPlace = $derived<PicturePlace>({ box: fitted, zoom });
  let areaCursor = $state<'corner' | 'inside' | 'outside'>('outside');
  const areaDraw = new AreaDraw({
    place: () => (fitted.width > 0 ? areaPlace : null),
    points: () => areaPoints,
    show: (points) => { areaPoints = points; },
    done: searchArea,
  });
  function areaPointer(event: PointerEvent) {
    const rect = stage.getBoundingClientRect();
    return { id: event.pointerId, x: event.clientX - rect.left, y: event.clientY - rect.top, kind: event.pointerType };
  }
  function areaMove(event: PointerEvent) {
    const at = areaPointer(event);
    areaDraw.move(at);
    if (event.pointerType !== 'touch' && !areaDraw.dragging) areaCursor = areaHold(areaPoints, areaPlace, at, AREA_REACH[at.kind] ?? AREA_REACH.mouse).takes;
  }
  function searchArea(points: readonly Point[]) {
    const first = areaSought === null;
    areaPoints = points;
    areaSought = areaQuery(points);
    if (!first) return;
    if (!panelAsked) {
      areaOpened.panel = true;
      setPanel(true);
    }
    if (eventsColumn && !eventsAsked) {
      areaOpened.events = true;
      setEvents(true);
    }
  }
  function endArea() {
    if (!areaOn) return;
    areaDraw.putBack();
    areaOn = false;
    areaPoints = null;
    areaSought = null;
    if (areaOpened.events) setEvents(false);
    if (areaOpened.panel) setPanel(false);
    areaOpened.events = areaOpened.panel = false;
  }
  function toggleArea() {
    if (areaOn) endArea();
    else {
      cancelPendingTap();
      gestures.escape();
      areaOn = true;
    }
  }
  $effect(() => { if (areaOn && !areaGoesOn(cameraId, cameraId, areaOffered)) untrack(endArea); });
  /** The day the playhead is in, once no hand is dragging it across days. */
  const dayHere = $derived(areaSought === null ? null : localDayKeyOf(timelineLive ? secondUs : timeline.view.playheadUs, timeZone));
  let areaDay = $state<LocalDayKey | null>(null);
  $effect(() => { if (!busy || dayHere === null) areaDay = dayHere; });
  /** Plain motion in a search is on the timeline whatever the setting. The list has it by the setting, as always, else it is in Other movement. */
  const shownMotion = $derived<PlainMotionSetting>(areaSought === null ? plainMotion : 'listed');
  let movement = $state.raw(NO_MOVEMENT);
  /** Plain motion is no row of the list: by the setting, or by the classes chosen. */
  const motionElsewhere = $derived.by(() => areaSought !== null && !areaFilterFor(cameraId, listSnapshot.selectedClasses, areaSought, plainMotion).kinds?.includes('motion'));
  const areaMovement = new AreaMovement({
    movement: (query, signal) => session.client.movement(query, signal),
    incidents: (query, signal) => session.client.incidents(query, signal),
  }, (days) => { movement = days; });
  $effect(() => () => areaMovement.dispose());
  $effect(() => {
    const search = areaSought === null ? null : { camera: cameraId, area: areaSought, timeZone, motion: motionElsewhere };
    untrack(() => areaMovement.of(search));
  });
  function playMovement(startUs: number) {
    closeDrawer();
    selectedEvent = null;
    eventsList?.cancelPendingStep();
    nowUs = serverNow();
    scale.moveTo(startUs);
    playback.playAt(startUs, oldest.anyUs);
  }

  // Events on this camera screen: track marks (TrackEvents), the camera's events list (CameraEventsList),
  // selection (shared by rows and marks), and the Go live count (Arrivals while not live). All live only while
  // `$sessionEvents` is present (`analysis.v1` advertised and signed in), and dispose cleanly otherwise.
  let selectedEvent = $state.raw<StepSelectionAnchor & Pick<OpenedEvent, 'leftObject'> | null>(null);
  const selectedEventId = $derived(selectedEvent?.id ?? null);
  let trackEventList = $state.raw<readonly TimelineEvent[]>([]);
  let trackLeftObjects = $state.raw<readonly IncidentItem[]>([]);
  let goLiveCount = $state(0);

  type ListSnapshot = Pick<CameraEventsListModel, 'sections' | 'rows' | 'selectedClasses' | 'loading' | 'loadingMore' | 'canLoadMore'
    | 'reachedEnd' | 'loadError' | 'newEventCount' | 'emptyState' | 'hasActive'>;
  const EMPTY_LIST: ListSnapshot = {
    sections: [], rows: [], selectedClasses: [], loading: false, loadingMore: false, canLoadMore: false,
    reachedEnd: false, loadError: null, newEventCount: 0, emptyState: { kind: 'none' }, hasActive: false,
  };
  let listSnapshot = $state.raw<ListSnapshot>(EMPTY_LIST);
  const drawerHandleText = $derived(eventsDrawerHandleText(listSnapshot.sections, listSnapshot.loading));
  $effect(() => {
    const active = phonePortrait && eventsMounted && size.width > 0 && size.height > 0 && dockHeight > 0;
    const hasTwoRows = listSnapshot.rows.length >= 2;
    const measured = hasTwoRows ? measuredTwoRows : null;
    const widthMatches = measured !== null && Math.abs(measured.widthPx - size.width) <= EVENTS_WIDTH_TOLERANCE_PX;
    if (!hasTwoRows) drawerHadMeasurement = false;
    if (!active) {
      if (untrack(() => eventsDrawer)) eventsDrawer = false;
      drawerDecided = false;
      drawerHadMeasurement = false;
      return;
    }
    const firstMeasurement = widthMatches && !drawerHadMeasurement;
    if (widthMatches) drawerHadMeasurement = true;
    const current = drawerDecided && !firstMeasurement ? untrack(() => eventsDrawer) : undefined;
    const next = useEventsDrawer({
      phonePortrait,
      eventsMounted,
      screenWidth: size.width,
      screenHeight: size.height,
      dockHeight,
      minInlineHeight: hasTwoRows ? (measured?.heightPx ?? null) : null,
      measuredWidthPx: hasTwoRows ? (measured?.widthPx ?? null) : undefined,
      current,
    });
    drawerDecided = true;
    if (next !== untrack(() => eventsDrawer)) eventsDrawer = next;
  });
  let retryListHistory: (() => void) | null = null;
  let trackEvents = $state.raw<TrackEvents | null>(null);
  let eventsList = $state.raw<CameraEventsListModel | null>(null);
  let liveArrivals = $state.raw<Arrivals | null>(null);

  const cameraEvents = $derived($recorder?.info.capabilities.includes('incidents.camera_events') ?? false);

  // Go live badge: counts events for this camera that opened since leaving live (zero HTTP calls).
  $effect(() => {
    const se = $sessionEvents;
    if (!se) {
      liveArrivals = null;
      goLiveCount = 0;
      return;
    }
    const arr = untrack(() => se.arrivals(listFilterFor(cameraId, [], plainMotion, cameraEvents)));
    const sync = () => { goLiveCount = arr.count; };
    const unsub = arr.subscribe(sync);
    untrack(() => {
      if (!timeline.live) arr.mark();
      sync();
    });
    liveArrivals = arr;
    return () => {
      unsub();
      arr.dispose();
      liveArrivals = null;
      goLiveCount = 0;
    };
  });
  $effect(() => { liveArrivals?.setFilter(listFilterFor(cameraId, [], plainMotion, cameraEvents)); });
  let wasLive = untrack(() => timeline.live);
  $effect(() => {
    const isLive = timelineLive;
    untrack(() => {
      if (isLive === wasLive) return;
      wasLive = isLive;
      if (isLive) liveArrivals?.clear();
      else liveArrivals?.mark();
    });
  });

  // Track marks and camera events list: created once the timeline or the events first open while analysis is available,
  // kept while they close and open in the same sign-in, and disposed at sign-out, when analysis.v1 goes away, or on leaving.
  $effect(() => {
    const se = $sessionEvents;
    if (!(panelEverUp && panelAvailable && se)) return;
    const trackHistory = se.history({ clock: loaderClock });
    const te = untrack(() => new TrackEvents({
      live: se.live,
      history: trackHistory,
      classes: $recorder?.info.classes,
    }));
    let listHistory = se.history({ clock: loaderClock });
    const listArrivals = se.arrivals();
    const list = untrack(() => new CameraEventsListModel({
      cameraId,
      cameraName: name ?? '',
      live: se.live,
      history: listHistory,
      arrivals: listArrivals,
      classes: $recorder?.info.classes,
      zones: $zones,
      plainMotion,
      includeCamera: cameraEvents,
      nowUs: serverNow,
      clock: screenClock,
      reducedMotion: motionQuery.matches,
    }));

    const syncTrack = () => {
      trackEventList = te.events;
      trackLeftObjects = te.leftObjects;
    };
    const syncList = () => {
      listSnapshot = {
        sections: list.sections,
        rows: list.rows,
        selectedClasses: list.selectedClasses,
        loading: list.loading,
        loadingMore: list.loadingMore,
        canLoadMore: list.canLoadMore,
        reachedEnd: list.reachedEnd,
        loadError: list.loadError,
        newEventCount: list.newEventCount,
        emptyState: list.emptyState,
        hasActive: list.hasActive,
      };
    };
    const unsubTrack = te.subscribe(syncTrack);
    const unsubList = list.subscribe(syncList);
    untrack(() => {
      te.setRange({ cameraId, startUs: timeline.view.startUs, endUs: timeline.view.endUs, plainMotion: shownMotion, includeCamera: cameraEvents, nowUs, area: areaSought ?? undefined });
      syncTrack();
      syncList();
    });
    trackEvents = te;
    eventsList = list;
    retryListHistory = () => {
      const next = se.history({ clock: loaderClock });
      const prev = listHistory;
      listHistory = next;
      list.replaceHistory(next);
      prev.dispose();
    };

    return () => {
      retryListHistory = null;
      unsubTrack();
      unsubList();
      te.dispose();
      trackHistory.dispose();
      list.dispose();
      listArrivals.dispose();
      listHistory.dispose();
      trackEvents = null;
      eventsList = null;
      trackEventList = [];
      trackLeftObjects = [];
      listSnapshot = EMPTY_LIST;
      selectedEvent = null;
    };
  });
  $effect(() => { trackEvents?.setClasses($recorder?.info.classes ?? []); });
  $effect(() => {
    if (!trackEvents) return;
    trackEvents.setRange({ cameraId, startUs: timeline.view.startUs, endUs: timeline.view.endUs, plainMotion: shownMotion, includeCamera: cameraEvents, nowUs, area: areaSought ?? undefined });
  });
  $effect(() => { eventsList?.setCameraName(name ?? ''); });
  $effect(() => { eventsList?.setClasses($recorder?.info.classes); });
  $effect(() => { eventsList?.setZones($zones); });
  $effect(() => { eventsList?.setPlainMotion(plainMotion); });
  $effect(() => { eventsList?.setIncludeCamera(cameraEvents); });
  $effect(() => { eventsList?.setArea(areaSought !== null && areaDay !== null ? { query: areaSought, day: areaDay } : null); });
  $effect(() => { eventsList?.setVisible(visible); });
  // An event opened with both panels down (a box, [ or ]) came before there was a list: its day is loaded with it.
  $effect(() => {
    if (!eventsList) return;
    untrack(() => { if (selectedEvent) eventsList?.ensureDayLoaded(selectedEvent.startUs); });
  });
  $effect(() => {
    if (!eventsMounted) untrack(() => eventsList?.cancelPendingStep());
  });

  /** Unified event pick for both list rows and track marks: selects, jumps to first available picture, and plays. */
  function pickEvent(target: OpenedEvent, how: { kind: 'row'; row: RowSpan | null } | { kind: 'clip' }, atUs: number | null = null, play = true) {
    eventsList?.cancelPendingStep();
    // A pick wins over an event in the address still being looked up.
    routeLookup?.want(null);
    routeFound = null;
    selectedEvent = { id: target.id, startUs: target.startUs, leftObject: target.leftObject };
    savePick = how.kind === 'row' ? { kind: 'row', id: target.id, row: how.row } : { kind: 'clip', id: target.id, target };
    eventsList?.ensureDayLoaded(target.startUs);
    nowUs = serverNow();
    const earliest = coverage.earliestUs;
    // The timeline fits the row as known now (a mark of a grouped clip fits its row when the list holds it).
    const bounds = momentOf(target, pickBounds(target, listSnapshot.rows));
    clip = openClip(target.id, bounds, target.startUs, target.classes);
    clipEnded = false;
    scale.open(target.id, { ...target, rowStartUs: bounds.startUs, endUs: bounds.endUs, active: bounds.active }, nowUs, earliest);
    const opensUs = target.opensUs ?? target.startUs;
    if (play) playback.playFrom(atUs ?? opensUs, earliest, target.active ? null : target.endUs);
    else playback.release(atUs ?? opensUs, earliest);
    stepOrigin.picked(opensUs);
  }
  const pickRow = (row: EventRow) => pickEvent(rowTarget(row.item, row), { kind: 'row', row });
  function pickMark(event: TimelineEvent) {
    const target = markTarget(event);
    pickEvent(target, { kind: 'clip' });
    onpicked?.(target);
  }
  // The row the selected incident belongs to, once it is known or when it grows (a notification's clip opened before
  // the list had loaded, the browser's row gaining a clip), and the end of one that was still going on: the view widens
  // to fit it, and goes back once the playhead is past its end. Only while the event is the visit, and never during a
  // gesture.
  /** How the selected event was picked, a row or a clip on its own: what Save event saves (`eventSaveTarget`). */
  let savePick = $state.raw<SavePick | null>(null);
  type Bounds = { startUs: number; endUs: number | null; active: boolean };
  /** An event's bounds as the timeline fits them: an object left behind is about the moment it was left. */
  function momentOf(event: Pick<OpenedEvent, 'startUs' | 'leftObject'>, bounds: Bounds): Bounds {
    return event.leftObject ? { startUs: event.startUs, endUs: event.startUs + LEFT_OBJECT_US, active: false } : bounds;
  }
  /** What the track knows of an event the list doesn't hold. */
  function markBounds(id: string | null): Bounds | null {
    const mark = trackEventList.find((event) => event.id === id);
    return mark ? { startUs: mark.startUs, endUs: mark.active ? null : mark.endUs, active: mark.active ?? false } : null;
  }
  /** The selected event as this sign-in's events have it while it goes on and just after: neither holds plain motion that is Hidden. */
  let sessionBounds = $state.raw<Bounds | null>(null);
  $effect(() => {
    const id = selectedEventId, live = $sessionEvents?.live;
    const read = () => {
      const item = id === null ? undefined : live?.recentlyEnded(id) ?? live?.open.get(id);
      sessionBounds = item ? { startUs: item.start_us, endUs: item.end_us ?? null, active: item.end_us == null } : null;
    };
    read();
    return live?.subscribe(read);
  });
  $effect(() => {
    const event = selectedEvent;
    const known = rowBoundsFor(event?.id ?? null, embed?.event, listSnapshot.rows) ?? markBounds(event?.id ?? null) ?? sessionBounds;
    if (!event || !known || busy) return;
    const bounds = momentOf(event, known);
    untrack(() => {
      scale.bounds(event.id, bounds, serverNow());
      const next = clip?.id === event.id ? clipWith(clip, bounds) : clip;
      if (next === clip) return;
      // Its end has moved: where it stopped is no longer the end.
      if (next?.endUs !== clip?.endUs) clipEnded = false;
      clip = next;
    });
  });
  // The event let go (its kind hidden, the address gone elsewhere): so is its scale.
  $effect(() => {
    const id = selectedEventId;
    untrack(() => { if (scale.at?.kind === 'event' && scale.at.id !== id) scale.endVisit(); });
  });

  // Opening at an event the screen did not pick itself. Embedded, the browser's pick; otherwise `ev` in the address
  // (a row in the events browser on a phone, a reload, a shared link): the incident is asked for once the camera is
  // known, and opened at its first picture. The selection is written back to the address in place as it changes.
  const embedPick = $derived(embed?.pick ?? 0);
  $effect(() => {
    void embedPick;
    const target = untrack(() => embed?.event);
    if (!target || !panelAvailable) return;
    untrack(() => pickEvent(target, { kind: 'row', row: embed?.row ?? null }, embed?.atUs ?? null, !embed?.paused));
  });
  // `ev` in the address is looked up under each sign-in (EventLookup): a pick made meanwhile cancels it, history moving
  // to another of this camera's events asks for that one, and a failure that may pass is asked again; an event that is
  // gone, refused or another camera's is let go. What it finds opens once the camera is known.
  let routeLookup: EventLookup | null = null;
  let routeLookupState = $state.raw<LookupState>(LOOKUP_IDLE);
  let routeFound = $state.raw<OpenedEvent | null>(null);
  let routeRegionItem = $state.raw<IncidentItem | null>(null);
  let resumeOnce: Resume | null = untrack(() => resume);
  // A plain motion incident the address opened: with plain motion hidden it still plays, as the
  // person asked for it, with a note saying why the camera's list does not show it.
  let linkedMotionId = $state<string | null>(null);
  const hiddenMotionNote = $derived(
    !embedded && plainMotion === 'hidden' && selectedEventId !== null && selectedEventId === linkedMotionId,
  );
  // Plain motion turned Hidden, as on the desktop Events screen: a selected plain motion incident is
  // let go, with its clip (the picture stays paused where it was) and its `ev`. Only a change between known settings
  // counts, so a direct link opened on a Hidden server stays open with its note. Whether the selection is plain motion
  // is noted while it is known (its row, its mark on the track, or the incident a link opened), before a list or track
  // that follows the change drops it.
  const settingKnown = $derived(viewingKnown($recorder?.info, $viewing));
  let selectedMotionId: string | null = null;
  $effect(() => {
    const id = selectedEventId;
    if (id === null || embedded) return;
    const motion = id === linkedMotionId
      || listSnapshot.rows.some((row) => row.members.some((member) => member.id === id && member.kind === 'motion'))
      || trackEventList.some((event) => event.id === id && isPlainMotion(event));
    if (motion) selectedMotionId = id;
  });
  let knownSetting: PlainMotionSetting | null = null;
  $effect(() => {
    const next = settingKnown ? plainMotion : null;
    const previous = knownSetting;
    knownSetting = next;
    if (embedded || next === null || !becameHidden(previous, next)) return;
    untrack(() => {
      if (selectedEventId === null || selectedEventId !== selectedMotionId) return;
      selectedEvent = null;
      savePick = null;
      linkedMotionId = null;
      eventsList?.cancelPendingStep();
      routeLookup?.want(null);
      routeFound = null;
      if (!timeline.live) playback.release(timeline.view.playheadUs, coverage.earliestUs);
    });
  });
  $effect(() => {
    const events = $sessionEvents;
    if (embedded || !events) return;
    const lookup = new EventLookup({
      fetch: (id, signal) => session.client.incident(id, signal),
      clock: screenClock,
      accept: (item) => item.camera_id === cameraId,
      onChange: (state) => {
        routeLookupState = state;
        if (state.kind === 'missing' || state.kind === 'retrying') playback.nothingToOpen();
        // A reply for an event the address no longer names is dropped.
        if (state.kind === 'found' && eventInRoute(currentRoute(), cameraId) === state.id) {
          routeFound = { ...eventTarget(state.item), classes: classesOf(state.item) };
          linkedMotionId = state.item.kind === 'motion' ? state.item.id : null;
          routeRegionItem = isLeftObjectKind(state.item.kind) && state.item.region ? state.item : null;
        }
      },
    });
    routeLookup = lookup;
    untrack(() => lookup.want(eventInRoute(currentRoute(), cameraId)));
    // Every change of this camera's address settles the lookup: an event not yet selected is asked for; the selected
    // one, or none, cancels whatever is still under way (history moving back past a pending event), and a found
    // event not yet opened is let go.
    const unsubscribe = subscribeRoute((route) => {
      const wanted = eventInRoute(route, cameraId);
      const next = wanted !== null && wanted !== untrack(() => selectedEventId) ? wanted : null;
      lookup.want(next);
      untrack(() => { if (routeFound && routeFound.id !== next) routeFound = null; });
    });
    return () => {
      unsubscribe();
      lookup.dispose();
      if (routeLookup === lookup) routeLookup = null;
      routeLookupState = LOOKUP_IDLE;
      routeFound = null;
    };
  });
  $effect(() => {
    const target = routeFound;
    if (!target || !panelAvailable) return;
    // Opened from a row (`pick=row`) it is a row pick, which Save event saves whole; else a clip on its own.
    untrack(() => {
      const how = linkedPick(currentRoute(), cameraId, target, listSnapshot.rows);
      // Made again for a camera active again: the event at the time it showed, playing or paused as it was (once).
      const at = resumeOnce?.eventId === target.id ? resumeOnce : null;
      resumeOnce = null;
      pickEvent(target, how.kind === 'row' ? { kind: 'row', row: how.row } : { kind: 'clip' }, at?.atUs ?? null, at?.playing ?? true);
    });
  });
  $effect(() => {
    const selected = selectedEventId;
    // `pick=row` stays only while the selection is a row pick of that incident.
    const row = savePick?.kind === 'row' && savePick.id === selected;
    if (embedded || !$sessionEvents || lookupPending(routeLookupState) || routeFound !== null) return;
    untrack(() => {
      const address = addressWithEvent(currentRoute(), cameraId, selected, row);
      if (address !== null) replace(address);
    });
  });

  // A tap on a cluster pill: the playhead to its first event, the view fitted to it, and the picture sought there as
  // a jump does (playing plays on, paused stays paused); live leaves live.
  function onClusterTap(hit: { cluster: ClusterPill; view: TimelineView }) {
    nowUs = serverNow();
    scale.openCluster(hit.view);
    playback.jump(timeline.view.playheadUs, oldest.anyUs);
  }

  // What the screen knows of the camera's recordings, from the mirror's footage entries.
  const footageMirror = $derived($recorder?.info.capabilities.includes('footage.mirror') ?? false);
  const recording = $derived(recordingOf(footageMirror, $footage, cameraId));
  /**
   * This sign-in's footage snapshot is in (or the server publishes no footage entries): until then nothing is known of
   * the camera's recordings, and a loader started then would ask without the entry and ask again once it came.
   */
  const footageKnown = $derived(signedIn && $recorder !== null && (!footageMirror || $footage !== null));
  /**
   * The camera has (or may have) recordings in this sign-in: an entry, or a server that does not say. Once true it is
   * kept until the session ends, so a loader is not dropped when an entry goes; a new sign-in starts from false.
   */
  let mayHaveRecordings = $state(false);
  $effect(() => {
    if (!signedIn) mayHaveRecordings = false;
    else if (footageKnown && (recording.kind === 'entry' || !footageMirror)) mayHaveRecordings = true;
  });

  // The coverage loader: one for this camera, made when the timeline or the events first come up for a camera that may
  // have recordings, kept while they go down and up, and disposed when the screen goes or the session ends (a new
  // sign-in makes a new one). Its requests, settled replies and timers are counted for tests on the page's counters
  // (`counters`, above), in the test build.
  const loaderClock = __SW_TEST_HOOKS__ ? countedClock((d) => { counters.timersAlive += d; }) : realClock;
  // Whether the timeline or the events have come up in this sign-in. When the session ends it is set to whether either
  // is up, so a screen left with both down stays idle after a new sign-in until one is opened again.
  let panelEverUp = $state(untrack(() => phase !== 'down' || (layout === 'side' && columnPhase !== 'down')));
  $effect(() => {
    if (dockMounted || eventsMounted) panelEverUp = true;
    else if (!signedIn) panelEverUp = untrack(() => motion.up || (layout === 'side' && columnMotion.up));
  });
  const footageEntry = $derived(recording.kind === 'entry' ? recording.footage : null);
  let loader = $state.raw<CameraCoverage | null>(null);
  let loaderStatus = $state.raw<CoverageStatus>({ kind: 'idle' });
  let failedDays = $state.raw<ReadonlySet<string>>(new Set());
  let inFlight = 0;
  let loaderEpoch = $state(0);
  const emptyCoverage = $derived(prepareCoverageHistory({ items: [], footage: null, nowUs: 0, loadedDays: new Set(), timeZone }));
  let loadedCoverage = $state.raw<CoverageHistory | null>(null);
  const coverage = $derived(loadedCoverage ?? emptyCoverage);
  const oldest = $derived(knownOldest(coverage, footageEntry));
  let seenResnapshots = 0;
  $effect(() => {
    void loaderEpoch;
    if (!(panelEverUp && panelAvailable && footageKnown && mayHaveRecordings)) return;
    const made = untrack(() => new CameraCoverage({
      cameraId,
      timeZone,
      maxBuckets: $recorder?.info.limits?.coverage_max_buckets ?? null,
      clock: loaderClock,
      fetchSummary: __SW_TEST_HOOKS__ ? async (query, signal) => {
        counters.requestsStarted++;
        inFlight++;
        try {
          return await session.client.coverageSummary(query, signal);
        } finally {
          inFlight--;
          if (signal.aborted) counters.requestsAborted++;
          else counters.requestsSettled++;
        }
      } : (query, signal) => session.client.coverageSummary(query, signal),
    }));
    if (__SW_TEST_HOOKS__) counters.loadersMade++;
    untrack(() => {
      seenResnapshots = $resnapshots;
      made.setFootage(footageEntry);
      // Now as it is, not as the clock last left it (it stops while the dock is away).
      nowUs = serverNow();
      scale.follow(nowUs);
      made.setView(timeline.view, nowUs);
    });
    const sync = () => {
      if (made.history !== loadedCoverage) loadedCoverage = made.history;
      if (made.status !== loaderStatus) loaderStatus = made.status;
      if (made.failedDays !== failedDays) failedDays = made.failedDays;
    };
    const unsubscribe = made.subscribe(sync);
    untrack(sync);
    loader = made;
    return () => {
      unsubscribe();
      made.dispose();
      if (__SW_TEST_HOOKS__) counters.loadersDisposed++;
      loader = null;
      loadedCoverage = null;
      loaderStatus = { kind: 'idle' };
      failedDays = new Set();
    };
  });
  $effect(() => { loader?.setFootage(footageEntry); });
  $effect(() => { loader?.setView(timeline.view, nowUs); });
  // A new snapshot of the mirror (after a reset) may mean footage changed while it was away: days are asked again.
  $effect(() => {
    const count = $resnapshots;
    untrack(() => {
      if (!loader || count === seenResnapshots) return;
      seenResnapshots = count;
      loader.reconnected();
    });
  });

  const note = $derived(dockNote({ recording, streamLive, status: loader ? loaderStatus : null, failedDays, nowUs: secondUs, timeZone }));
  function onNote(action: 'retry' | 'reload-days') {
    if (action === 'reload-days') loader?.reconnected();
    else loaderEpoch++;
  }


  // The zoom, read by tests: the level and part shown, its limit, the picture's box and whether a selection is drawn.
  if (__SW_TEST_HOOKS__) $effect(() => {
    const readout = () => ({
      level: zoom.level, x: zoom.x, y: zoom.y, max: MAX_LEVEL, zoomed: pictureZoomed, selection, selecting: gestures.selecting, part: inArea.part ?? { w: 1, h: 1 }, area: part ?? { w: 1, h: 1 },
      box: pictureBox(),
      pendingTap: zoomTaps.waiting,
    });
    return testHook('swCameraZoom', readout);
  });

  // The timeline's counters, read by tests: what was asked of the server and what the track has to draw.
  if (__SW_TEST_HOOKS__) $effect(() => {
    const readout = () => {
      const view = timeline.view;
      const inView = coverageInRange(coverage, nowUs, view.startUs, view.endUs);
      return {
        loader: loader !== null,
        requests: counters.requestsStarted,
        inFlight,
        status: loaderStatus.kind === 'stopped' ? `stopped:${loaderStatus.reason}` : loaderStatus.kind,
        failedDays: [...failedDays].sort(),
        daysLoaded: coverage.loadedDays.size,
        earliestUs: coverage.earliestUs,
        noFootage: inView.noFootage,
        runsInView: inView.any.length,
        lastRunEndUs: inView.any.length > 0 ? inView.any[inView.any.length - 1].endUs : null,
        serverNowUs: serverNow(),
        live: timeline.live,
        view: { startUs: view.startUs, spanUs: view.spanUs, playheadUs: view.playheadUs, widthPx: view.widthPx },
        drawn: { spanUs: drawnView.spanUs, playheadUs: drawnView.playheadUs },
        nowUs,
        playback: {
          kind: pv.kind, pictureUs: pv.pictureUs, playheadUs: pv.playheadUs, recordedShown: pv.recordedShown, lane: pv.lane,
          slow: pv.slow, gap: pv.gap, error: pv.error, liveInUse, timers: playback.timers,
          // On the recorded lane now open: repaints of a still picture whose boxes came after it, the boxes drawn on the
          // picture on screen (and of them the faint ones), its phase (paused only once the server accepted a pause), and
          // the Tracks records of the paused epoch that came after that reply (with the boxes the picture had before the first).
          repaints: playback.laneStatus?.repaints ?? 0, boxes: playback.laneStatus?.boxes ?? 0, faint: playback.laneStatus?.faint ?? 0,
          phase: playback.laneStatus?.phase ?? null, afterPause: playback.laneStatus?.afterPause ?? null,
        },
        // The card's lane and its stream (the main stream's where the sub stream has no footage).
        card: { ...card.readout(), timers: card.timers, stream: card.stream },
        // The picture on screen, apart from the lane's frame and box counts above (a still is not the lane's).
        shown: shownPicture.kind === 'live'
          ? { kind: 'live', timeUs: untrack(() => picture)?.readout().stats?.lastPtsUs ?? null } : shownPicture,
        stills: stills ? {
          card: { ...stills.card.readout(), timers: stills.card.timers },
          gap: { ...stills.gap.readout(), timers: stills.gap.timers, shown: gapStillShown?.pictureUs ?? null },
          store: stills.store.stats,
          // HTTP requests for stills under way, a listing shared by the card and the picture counted once.
          inFlight: stills.store.stats.outstanding,
        } : null,
        timedStills: timedStills ? timedStills.readout() : null,
        events: {
          available: hasAnalysis,
          trackEvents: trackEventList.length,
          // The plain motion setting this screen follows, and the faint ticks it has for the track.
          plainMotion,
          motionTicks: trackEventList.filter(isPlainMotion).length,
          selectedEventId,
          listRows: listSnapshot.rows.length,
          newEventCount: listSnapshot.newEventCount,
          goLiveCount,
        },
        census: mediaCensus(),
      };
    };
    return testHook('swCameraTimeline', readout);
  });

  // Back to the grid, or to Events when the camera was opened from there: one step back when either is the page
  // before, else the grid in place of this address. At most once for this screen.
  const back = backTarget(previousScreen());
  const goBack = leaveOnce(() => {
    if (backAction(previousScreen()) === 'history-back') history.back();
    else replace('/');
  });

  function onBackClick(event: MouseEvent) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    goBack();
  }

  // T brings the timeline up or takes it down, V the events; Esc takes the timeline down, then the events, then goes
  // back; 1 to 9 and 0 open another camera in the grid's order, in place of this one and at the same mode (both stay as
  // they are), so one step
  // back still reaches the grid. Under the grid's rule (never while typing or with a modifier; the zoom slider is no
  // text field, so keys still work with it focused); nothing at all while signed out, while a key is held down, with
  // focus in a dialog, or while the camera switcher is open (`keyAction`). Any other key brings the overlay back, at
  // once, so a Tab that follows lands in it.
  /** Esc's first step: a zoom selection being dragged goes. False when there is none. */
  function cancelSelection(): boolean {
    if (!gestures.selecting) return false;
    gestures.escape();
    // The press let go where it is is not a tap either, nor is one still waiting for a second.
    taps.cancel();
    cancelPendingTap();
    return true;
  }
  function onKeydown(event: KeyboardEvent) {
    const target = event.target instanceof Element ? event.target : null;
    // A menu of the dock's or the play bar's open takes every key but Tab (keys inside it never get here): Esc closes it, giving the
    // focus back to its control, before the panel goes down; none goes on to the camera's shortcuts.
    if (dock?.menuKey(event) || playBar?.menuKey(event)) {
      flushSync(() => idle.activity());
      return;
    }
    // If pagination removes the focused control, keys on the document still belong to the open drawer.
    if (drawerOpen && drawerPanel && !coveredByLayer(drawerPanel)) {
      onDrawerKeydown(event);
      return;
    }
    // Any other menu open on the page (the Events screen's Cameras filter around the embedded player) keeps its keys:
    // none goes to the picture (B, Space, , and .) or the transport.
    if (menuOpen()) return;
    if (onTransportKey(event, target)) return;
    // A slider keeps its own arrows: the zoom slider, and the timeline's track (a slider), whose ↑ ↓ the transport takes.
    const onSlider = target?.matches('input[type="range"], [role="slider"]') ?? false;
    const field = onSlider ? null : target;
    const action = keyAction({
      key: event.key, repeat: event.repeat, signedIn: session.current.phase === 'signed-in',
      // The camera switcher open counts as a dialog whatever has the focus.
      inDialog: document.querySelector('[data-switcher]') !== null || target?.closest('[role="dialog"], dialog') != null, allowed: gridKeyAllowed(event, field),
      panelUp: panelAvailable && panelUp, eventsUp, onControl: target?.closest('button, a') != null,
      onSlider, hasList: eventsMounted && !eventsAway, selecting: gestures.selecting, zoomed: pictureZoomed,
      // In the middle of a drag at the outline, that goes back first.
      talkOpen: talkRef?.isOpen() ?? false, areaOn, enhanced: enhancePressed && !areaDraw.dragging,
      zoomHand: zoomHandHeld(event, apple), typing: field?.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])') != null,
    });
    if (action === 'none') return;
    // Esc leaves a cluster before it closes anything. An event goes back by itself: Esc does what it does without one,
    // and the scale goes back with it. Embedded, the browser asks (`leaveCluster`), but not for a key on the zoom slider.
    if (event.key === 'Escape' && (!embedded || onSlider) && panelUp && scale.inCluster && action !== 'activity' && action !== 'cancel-selection' && action !== 'end-enhance' && action !== 'end-area-search' && action !== 'close-talk') {
      event.preventDefault();
      flushSync(() => idle.activity());
      scale.endVisit();
      return;
    }
    // Embedded, the browser owns the keys but Space, , . B and W (the picture's own).
    if (embedded && action !== 'play' && action !== 'step-backward' && action !== 'step-forward' && action !== 'boxes' && action !== 'fit') return;
    flushSync(() => idle.activity());
    if (action === 'cancel-selection') {
      event.preventDefault();
      cancelSelection();
      return;
    }
    if (action === 'end-enhance') {
      event.preventDefault();
      enhancer.end();
      return;
    }
    if (action === 'compare') {
      if (!enhanced) return;
      event.preventDefault();
      enhancer.compare();
      return;
    }
    if (action === 'end-area-search') {
      event.preventDefault();
      // In the middle of a drag, that goes back first.
      if (!areaDraw.putBack()) endArea();
      taps.cancel();
      return;
    }
    if (action === 'talk' || action === 'close-talk') {
      event.preventDefault();
      if (action === 'talk') talkRef?.holdKey();
      else talkRef?.shut();
      return;
    }
    if (action === 'reset-zoom') {
      event.preventDefault();
      // A press held still on the picture is dropped with the zoom: let go, it is neither a selection nor a tap.
      gestures.escape();
      taps.cancel();
      resetZoom();
      return;
    }
    if (action === 'back') {
      event.preventDefault();
      cancelPendingTap();
      goBack();
      return;
    }
    if (action === 'zoom-in' || action === 'zoom-out') {
      // Around the centre of what is shown, one wheel notch a press (repeating while held); zoomed out to 1× it is a
      // reset. The browser's own ⌘↑ / ⌘↓ (to the top or bottom) is not wanted here.
      event.preventDefault();
      cancelPendingTap();
      const factor = action === 'zoom-in' ? KEY_ZOOM_STEP : 1 / KEY_ZOOM_STEP;
      setZoom(zoomAround(zoom, factor, { x: 0.5, y: 0.5 }, MAX_LEVEL, part));
      return;
    }
    if (action === 'panel' || action === 'close-panel') {
      if (!panelAvailable) return;
      event.preventDefault();
      if (action === 'close-panel' && scale.at) scale.endVisit();
      panelControl(action === 'panel' ? !panelUp : false);
      return;
    }
    if (action === 'events' || action === 'close-events') {
      if (!eventsColumn) return;
      event.preventDefault();
      eventsControl(action === 'events' ? !eventsUp : false);
      return;
    }
    if (action === 'event-older' || action === 'event-newer') {
      if (!eventsList) return;
      event.preventDefault();
      const step = eventsList.stepSelection(action === 'event-older' ? 'older' : 'newer', selectedEvent, pickRow);
      if (step.kind === 'pick') pickRow(step.row);
      return;
    }
    if (action === 'play' || action === 'step-backward' || action === 'step-forward') {
      if (!panelAvailable || recording.kind === 'none') return;
      event.preventDefault();
      if (action === 'play') onPlay();
      else stepPicture(action === 'step-forward' ? 'forward' : 'backward');
      bar.tell('key');
      return;
    }
    if (action === 'full-screen') {
      event.preventDefault();
      toggleFullScreen();
      return;
    }
    if (action === 'performance') {
      if (!hasFigures || !timeline.live) return;
      event.preventDefault();
      toggleFigures();
      return;
    }
    if (action === 'sound') {
      if (!hasSound) return;
      event.preventDefault();
      toggleSound();
      return;
    }
    if (action === 'fit') {
      if (upright) return;
      event.preventDefault();
      deviceSettings.set('cameraFit', cameraFit === 'fill' ? 'whole' : 'fill');
      return;
    }
    if (action === 'boxes') {
      if (!boxesHere) return;
      event.preventDefault();
      deviceSettings.set('boxes', !deviceSettings.current.boxes);
      return;
    }
    if (action === 'cameras') {
      if (!switcher) return;
      event.preventDefault();
      cancelPendingTap();
      switcher.openList();
      return;
    }
    if (action !== 'number') return;
    const next = cameraForNumberKey(event.key, $catalog ?? [], savedLayout(), window.innerWidth, window.innerHeight, cameraId, lastGridOrder());
    if (next === null) return;
    event.preventDefault();
    switchTo(next);
  }

  // Switching camera ("Switching camera"): by a number key, the switcher's list or a swipe, always
  // in the camera list's order (the grid's cameras, then the Hidden ones; number keys only for the grid's), in place of this camera (one step back still reaches the grid) and at the same mode: the timeline
  // and the events as each is; live stays live; away from live, the same time where the other camera has footage then, playing or paused
  // as here, else live. The zoom goes with this screen.
  let switcher = $state<ReturnType<typeof CameraSwitcher> | null>(null);
  function savedLayout(): SavedLayout | null {
    const value = $recorder;
    return value ? parseSaved(readSavedLayout(() => localStorage, value.info.id, value.session.user_id)) : null;
  }
  /** The camera list now (camera-list.ts): the grid's cameras in the grid's order, then the Hidden ones. */
  function listsNow(): CameraLists {
    const cameras = $catalog ?? [];
    return cameraLists(cameras, gridOrder(cameras, savedLayout(), window.innerWidth, window.innerHeight, lastGridOrder()));
  }

  /** Esc in the Events player: back to the recorded picture first, then out of a cluster. False when there is neither. */
  export function leaveCluster(): boolean {
    if (enhancePressed) {
      enhancer.end();
      return true;
    }
    if (!scale.inCluster) return false;
    scale.endVisit();
    return true;
  }
  /**
   * Where the picture on screen is, for the page around this screen when the camera is disabled under it:
   * the time of the picture on screen when away from live (a still's own, else the recorded
   * picture's) and whether it is playing, or null while live.
   */
  export function placeOnScreen(): { readonly atUs: number; readonly playing: boolean } | null {
    if (timeline.live) return null;
    return { atUs: gapStillShown?.pictureUs ?? pv.heldUs ?? pv.pictureUs ?? timeline.view.playheadUs, playing };
  }
  function switchTo(id: string | null) {
    if (id === null || id === cameraId || embedded) return;
    const place = placeOnScreen();
    const recorded = place && { timeUs: place.atUs, playing };
    const target = switchTarget(id, { panelUp: panelAvailable && panelUp, eventsUp: eventsAsked, recorded }, recordingOf(footageMirror, $footage, id), serverNow());
    if (!target) return;
    if (target.at) handOver(id, target.at.timeUs, target.at.playing);
    switchedWithPanel(id, panelAvailable && panelUp);
    cancelPendingTap();
    replace(target.address);
  }

  /**
   * The transport's keys ("Keyboard and the cheat sheet"; the key table's Timeline and playback
   * section, `keys.ts`): ← → PgUp PgDn with and without Shift, R, [ ], G, J K L, − = 0 (the timeline up), S and E.
   * Signed in, for a camera that may have recordings (S also for one that has none), never embedded in Events (only
   * Space , . and B reach the picture there), never in a field, a menu or a dialog, never on a range
   * slider (its own arrows move it), never a held key's repeats. With the focus on the timeline's track (a slider),
   * ↑ and ↓ move it as → and ←. True when the key was the transport's.
   */
  function onTransportKey(event: KeyboardEvent, target: Element | null): boolean {
    if (session.current.phase !== 'signed-in' || !panelAvailable || embedded) return false;
    if (!transportKeyAllowed(event, target) || target?.matches('input[type="range"]')) return false;
    const onTrack = target?.closest('[data-track-slider]') != null;
    const key = onTrack && event.key === 'ArrowUp' ? 'ArrowRight' : onTrack && event.key === 'ArrowDown' ? 'ArrowLeft' : event.key;
    const action = transportKey(key, event.shiftKey, panelUp);
    if (!action) return false;
    if (action.kind === 'snapshot') {
      event.preventDefault();
      flushSync(() => idle.activity());
      saveShown();
      return true;
    }
    if (recording.kind === 'none') return false;
    event.preventDefault();
    flushSync(() => idle.activity());
    if (action.kind !== 'zoom' && action.kind !== 'save') bar.tell('key');
    if (action.kind === 'jump') onJump(action.jump);
    else if (action.kind === 'event') stepEvent(action.direction);
    else if (action.kind === 'zoom') zoomTo(action.direction === 0 ? resetZoomSpanUs() : action.direction > 0 ? zoomInSpanUs(drawnView.spanUs) : zoomOutSpanUs(drawnView.spanUs));
    else if (action.kind === 'live') { if (!timeline.live) backToLive(); }
    else if (action.kind === 'speed') { if (!timeline.live) onSpeed(stepSpeed(speed, action.direction)); }
    else if (action.kind === 'save') {
      // In the timeline's row, and with the timeline off in the play bar, which comes up for it.
      if (dockMounted) dock?.openSave();
      else if (barOffers.includes('save')) {
        bar.tell('key');
        playBar?.openSave();
      }
    }
    return true;
  }

  /**
   * [ and ]: the previous or next event, opened as a mark is (selected and played from its start);
   * a [ more than 3 s into an event starts it again, and ] past the newest goes live. Plain motion counts only where
   * it is listed. A server without events steps between breaks in recording instead. Both are asked of the server
   * (`timeline/steps.ts`), never read from the days the track has loaded, so a closed panel or days not loaded yet are
   * never taken for the end of history. A step belongs to the moment it was asked: any move of
   * the playhead (`moved` below), Go live, the camera changing, signing out or the screen going drops it; presses
   * while one is answered wait and run in turn, each from the last one's answer; one the server cannot answer does
   * nothing and drops those waiting.
   */
  // The lead-in before a picked event's start counts only while the pick's (or a step's) playback is the one running:
  // `pickEvent` says when one begins, any other move of the playhead (`moved`) ends it.
  const stepOrigin = new StepOrigin();
  const steps = new StepQueue({
    from: (direction) => {
      nowUs = serverNow();
      return timeline.live ? nowUs : stepOrigin.from(direction, timeline.view.playheadUs);
    },
    ask: (direction, fromUs, signal) => {
      nowUs = serverNow();
      const bounds = { earliestUs: oldest.anyUs, nowUs };
      const se = $sessionEvents;
      if (se) {
        const area = areaSought;
        return stepAcrossEvents(direction, fromUs, {
          cameraId,
          includeMotion: plainMotion === 'listed',
          includeCamera: cameraEvents,
          bounds,
          signal,
          fetch: (query, signal) => session.client.incidents(area === null ? query : { ...query, area }, signal),
          // In a search the steps go by where the events open, or [ would open the same one again and again.
          toEvent: (item) => {
            const event = incidentToTimelineEvent(item, se.live.parents);
            return event.opensUs === undefined ? event : { ...event, startUs: event.opensUs, stepOf: event };
          },
        });
      }
      return stepAcrossBreaks(direction, fromUs, {
        bounds,
        signal,
        fetch: (range, page, signal) => session.client.coverage(cameraId, range, page, signal),
      });
    },
    apply: (result) => {
      if (result.goLive) {
        if (!timeline.live) backToLive();
      } else if (result.targetEvent) {
        pickMark(result.targetEvent.stepOf ?? result.targetEvent);
      } else {
        jumpTo({ kind: 'recorded', timeUs: result.timeUs, clamped: result.clampedToEarliest });
      }
    },
  });
  function stepEvent(direction: -1 | 1) {
    steps.press(direction);
  }
  // A step asked for one camera, under one sign-in, never lands on another or after signing out.
  $effect(() => {
    void cameraId;
    void signedIn;
    void areaSought;
    return () => steps.cancel();
  });

  // The camera's sound, live and recorded: off at every opening, on by a press, one camera of the window at a time. The
  // choice stays between live and recorded, and waits where there is nothing to hear. It goes off when the tab is hidden.
  const ear = untrack(() => playersEar) ?? new CameraEar();
  const hearingOn = ear.on;
  const recordsSound = $derived($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false);
  const mayHear = (what: 'live' | 'playback') => hearingAllowed($session.phase === 'signed-in' ? $session.session : null, cameraId, $grantsState.ready, what);
  const hearsRecorded = $derived(recordsSound && mayHear('playback'));
  // Where there is some: asked for a day at a time as the playhead comes to it, and kept.
  const soundStream = $derived(recordedProfile ?? 'main');
  const sounds = $derived(hearsRecorded ? soundsOf(session, cameraId, soundStream) : null);
  const soundsVersion = $derived(sounds?.version);
  const soundAtUs = $derived.by(() => (timelineLive ? null : Math.round(pv.playheadUs ?? timeline.view.playheadUs)));
  $effect(() => {
    if (soundAtUs !== null && !busy) sounds?.want({ start_us: soundAtUs, end_us: soundAtUs + 1 });
  });
  const soundHere = $derived.by(() => {
    void (soundsVersion && $soundsVersion);
    return soundAtUs === null ? null : sounds?.at(soundAtUs) ?? null;
  });
  const sound = $derived(soundButton({
    capability: $recorder?.info.capabilities.includes(SOUND_CAPABILITY) ?? false, recorded: recordsSound, sound: camera?.sound,
    allowed: mayHear(timelineLive || !recordsSound ? 'live' : 'playback'),
    live: timelineLive, normal: speed === NORMAL_RATE, here: soundHere, on: $hearingOn, streams: cameraHealth?.streams,
    profile: timelineLive ? report.profile : soundStream,
    decoder: typeof AudioDecoder !== 'undefined', safari: deviceName(navigator.userAgent).startsWith('Safari'),
  }));
  const hasSound = $derived(sound !== null && sound !== 'room');
  /** Muted on this device for a talk of its own: it goes on, and comes back by itself. */
  let soundMuted = $state(false);
  const soundTool = $derived(soundMuted && sound && sound !== 'room' && sound.on ? { on: false, why: SOUND_MUTED } : sound);
  // What is on the screen is what is heard. Recorded, the lane itself is silent unless it plays at 1×.
  const heardFrom = $derived(!signedIn || !hasSound ? null : timelineLive ? picture : hearsRecorded ? recordedClient : null);
  $effect(() => { ear.from(heardFrom); });
  $effect(() => { if (!visible || !signedIn) ear.turn(false); });
  $effect(() => () => {
    if (playersEar) ear.leave(untrack(() => heardFrom));
    else ear.turn(false);
  });
  $effect(() => { hearing.volume($deviceSettings.soundVolume); });
  /** A phone or a tablet has buttons of its own for how loud it plays. */
  const ownVolume = $derived(pointer === 'mouse');
  let levelsOffered = $state(false);
  const soundLevels = $derived(hasSound && levelsOffered ? { open: soundMenuRef?.isOpen() ?? false } : null);

  // Talking through the camera: the button after its sound, and the bar it opens (CameraTalk).
  const mayTalk = $derived(($recorder?.info.capabilities.includes(TALK_CAPABILITY) ?? false) && camera?.talk === true
    && talkingAllowed($session.phase === 'signed-in' ? $session.session : null, cameraId, $grantsState.ready));
  /** An open bar stays through a break in the picture. */
  const talkable = $derived(talkOffered({
    capability: true, talk: mayTalk, allowed: true, alone: !embedded, live: timelineLive && (streamLive !== false || (talkRef?.isOpen() ?? false)),
  }));
  const talkTool = $derived(talkable ? { open: talkRef?.isOpen() ?? false, look: talkRef?.look() ?? 'plain' } : mayTalk && !embedded && !phonePortrait ? 'room' : null);
  let couldTalk = false;
  $effect(() => {
    const may = mayTalk;
    // Taken away under an open bar, which goes with it.
    if (couldTalk && !may && timelineLive && untrack(() => talkRef?.isOpen())) untrack(() => showToast('talk', TALK_GONE, null));
    couldTalk = may;
  });
  function toggleSound() {
    if (!soundTool || soundTool === 'room') return;
    if (soundTool.why) {
      showToast('sound', soundTool.why, startingControl());
      return;
    }
    hear(!$hearingOn);
  }
  function hear(on: boolean) {
    ear.turn(on, (why) => {
      const words = typeof why === 'object' ? faultWords(why.fault) : null;
      if (words) showToast('sound', words, null);
    });
  }

  // Toasts: a line above the dock saying what Snapshot or Save clip did, with at most one action; it goes after a
  // while, or with its close button. It is not part of the dock: it stays while a floating dock fades. Its words also
  // go into a live region that is always there (`toastSaid`), so a screen reader reads each one. When it goes with the
  // focus on one of its buttons, the focus goes back to the control that started what it reports, or else to the
  // screen, which holds the picture. Each toast keeps its own (`from`, taken as its operation starts), so another
  // operation started while it shows does not change where its focus goes back to.
  /** `part`: its action saves a later part of an event, which its close button lets go of. */
  type Toast = {
    readonly id: number; readonly kind: string; readonly text: string; readonly action?: string; readonly from: HTMLElement | null; readonly part?: PartSubject;
  };
  /** What Snapshot and Save say. */
  const SAVE_TOASTS: ReadonlySet<string> = new Set(['snapshot', 'snapshot-failed', 'saving', 'saving-gaps', 'save-failed']);
  let toast = $state.raw<Toast | null>(null);
  let toastSaid = $state('');
  let toastElement: HTMLElement | undefined = $state();
  let toastAction: (() => void) | null = null;
  let toastCount = 0;
  let cancelToast: (() => void) | null = null;
  const TOAST_MS = 6_000;
  const TOAST_ACTION_MS = 12_000;
  /** What has the focus as Snapshot or Save clip starts: the focus goes back there from the toast that reports it. */
  function startingControl(): HTMLElement | null {
    const active = document.activeElement;
    // Started from a toast (its action): where that toast's focus would have gone back to.
    if (active && toastElement?.contains(active)) return toast?.from ?? null;
    // A key with no control focused (the focus on the page or the screen) started it: the screen then.
    return active instanceof HTMLElement && active !== document.body && !active.matches('main[data-screen]') ? active : null;
  }
  function focusFromToast() {
    if (!toastElement?.contains(document.activeElement)) return;
    // Else the screen itself, which holds the picture and takes the keys (it is made focusable when it opens).
    if (!tryFocus(toast?.from)) stage?.closest<HTMLElement>('main[data-screen]')?.focus({ preventScroll: true });
  }
  function showToast(kind: string, text: string, from: HTMLElement | null, action?: { label: string; run: () => void; part?: PartSubject }) {
    cancelToast?.();
    focusFromToast();
    toast = { id: ++toastCount, kind, text, action: action?.label, from, part: action?.part };
    // The same words again are read again: the region is emptied first.
    if (toastSaid === text) {
      toastSaid = '';
      void tick().then(() => { toastSaid = text; });
    } else toastSaid = text;
    toastAction = action?.run ?? null;
    cancelToast = screenClock.after(action ? TOAST_ACTION_MS : TOAST_MS, closeToast);
  }
  function closeToast() {
    cancelToast?.();
    cancelToast = null;
    focusFromToast();
    toast = null;
    toastAction = null;
  }
  /** The close button: the toast goes, and a later part of an event it offers is let go of (not when its time is up). */
  function dismissToast() {
    if (toast?.part) pendingParts?.drop(toast.part);
    closeToast();
  }
  function runToastAction() {
    const run = toastAction;
    closeToast();
    run?.();
  }
  $effect(() => () => cancelToast?.());

  // Snapshot: the picture on screen, live or recorded, at the stream's full size as PNG (`snapshot.ts`), named
  // with the camera and the picture's time. Zoomed in it is the part on the screen, unless the menu's "Whole picture" asked.
  let snapshotBusy = $state(false);
  /** `control`: the Snapshot button when it started it; the S key goes by what has the focus. */
  async function takeSnapshot(control?: HTMLElement, boxes = deviceSettings.current.snapshotBoxes, whole = false) {
    if (snapshotBusy || !canSnapshot) return;
    const from = control ?? startingControl();
    const still = gapStillShown;
    const fromRecorded = !timeline.live && recordedOn;
    const source = fromRecorded ? recordedClient : picture;
    const { snapshotCameraText } = deviceSettings.current;
    // Beside an enhanced picture, exactly what that shows and as large.
    const part = whole || !pictureZoomed || !enhancePart ? null
      : enhanced ? { ...enhanced.part, size: enhancedSize(enhanced, mainAspect(cameraHealth)) } : insidePicture(enhancePart);
    snapshotBusy = true;
    try {
      if (still) {
        const config = snapshotCameraText ? stillText : undefined;
        const aspect = mainAspect(cameraHealth);
        const { width: pixels, height } = still.bitmap, saved = savedSize(pixels, height, aspect);
        await fontsComing(config);
        const drawn = config !== undefined || part !== null || saved.width !== pixels || saved.height !== height;
        const shot = drawn ? await snapshotOf(still.bitmap as ImageBitmap, still.pictureUs, null, config, undefined, aspect, part) : null;
        if (drawn && !shot) {
          showToast('snapshot-failed', 'The picture on screen could not be saved.', from);
          return;
        }
        const blob = shot?.blob ?? still.blob;
        saveBlob(blob, stillFileName(name ?? 'Camera', still.pictureUs, timeZone, blob.type));
        showToast('snapshot', stillSavedText(still.pictureUs, shot?.width ?? pixels, timeZone), from);
        return;
      }
      if (!source) return;
      // With "Include boxes" on (the Boxes menu), or asked for in the Save menu, the boxes on screen are drawn into it (17.3).
      const shot = await source.snapshot(boxes, snapshotCameraText, part);
      if (!shot) {
        // Recorded, the picture on screen may have been let go (a seek on its way, or the lane closed after a long
        // pause); the snapshot never seeks to get it back (`ArchiveEngine.snapshot`).
        showToast('snapshot-failed', fromRecorded
          ? 'The picture on screen could not be saved. Play or step to a picture, then try again.'
          : 'There is no picture to save right now. Try again when a picture is showing.', from);
        return;
      }
      const fileName = snapshotFileName(name ?? 'Camera', shot.ptsUs, timeZone);
      saveBlob(shot.blob, fileName);
      showToast('snapshot', `Snapshot saved · ${fileName}`, from);
    } finally {
      snapshotBusy = false;
    }
  }

  // Save clip: 30 s, 2 min or 10 min around the playhead, on the main stream, gaps left out where the server can
  // (`camera-save.ts`); the browser saves the file. Save event is beside it.
  const ability = $derived<ExportAbility | null>($recorder ? {
    skipGaps: $recorder.info.capabilities.includes('export.skip_gaps'),
    limits: $recorder.info.limits,
  } : null);
  // Each length goes by the same check as every save (`clipLengthState`): too long, or its footage gone, greys it out.
  const saveAt = $derived(timeline.live ? secondUs : timeline.view.playheadUs);
  const saveLengths = $derived(CLIP_LENGTHS.map((length) => {
    const state = ability ? clipLengthState(saveAt, length.us, secondUs, oldest, ability) : null;
    return { label: length.label, us: length.us, off: state === null ? TOO_LONG_TEXT : state.kind === 'ready' ? null : state.reason };
  }));
  // With sound, for all of them: there where somebody who may hear it has some in what the menu offers.
  const saveRanges = $derived.by(() => {
    if (!ability) return [];
    const can = ability;
    const states = [...(eventToBeSaved ? [eventSaveState(eventToBeSaved, secondUs, oldest, can)] : []), ...CLIP_LENGTHS.map(({ us }) => clipLengthState(saveAt, us, secondUs, oldest, can))];
    return states.flatMap((state) => (state.kind === 'ready' ? [state.range] : []));
  });
  const savedSounds = $derived(hearsRecorded && recording.kind !== 'none' ? soundsOf(session, cameraId, 'main') : null);
  const savedVersion = $derived(savedSounds?.version);
  const savesSound = $derived.by(() => {
    void (savedVersion && $savedVersion);
    const found = { may: savedSounds !== null, ...someIn(savedSounds, saveRanges) };
    return { ...saveSound({ ...found, chosen: $deviceSettings.saveSound }), says: nothingToSave({ ...found, setting: camera?.sound }) };
  });
  const wantSavedSound = () => { for (const range of saveRanges) savedSounds?.want(range); };
  // Known before the menu is opened, so that nothing in it moves. Live, now and at each opening: time alone asks for nothing.
  const wantsSavedAt = $derived(timeline.live ? null : Math.round(saveAt / 60_000_000));
  $effect(() => {
    if (!(dockMounted || (barUp && barOffers.includes('save'))) || !savedSounds || busy) return;
    void wantsSavedAt;
    untrack(wantSavedSound);
  });
  let saveBusy = $state(false);
  async function checkExport(query: Parameters<typeof session.client.exportHead>[1]): Promise<ExportAnswer> {
    const head = await session.client.exportHead(cameraId, query);
    if (!head) return { kind: 'unreachable' };
    if (head.status >= 200 && head.status < 300) return { kind: 'ok', header: (field) => head.headers.get(field) };
    return refusal(head.status, (field) => head.headers.get(field));
  }
  // When this screen's last export was accepted: its reservation (10 s, api.md) may be what a 429 is about.
  const EXPORT_RESERVATION_MS = 10_000;
  let lastSavedAt = -Infinity;
  /**
   * Saves a range: a clip (`part` null), or an event or one of its later parts (`part` 1, 2, …, Save event). One
   * path for both: the same request, reservation, words and toasts. `control`: what started it, when that is not what
   * has the focus (the events player's Save event button).
   */
  async function saveRange(range: Range, job: { readonly subject: PartSubject; readonly part: number } | null = null, control?: HTMLElement | null) {
    const can = ability;
    if (saveBusy || !can) return;
    // A continuation (a toast's button) carries its operation's opener, even the screen (null), rather than looking at
    // the focus again: WebKit does not focus a button clicked with the mouse.
    const from = control !== undefined ? control : startingControl();
    // Every save, a clip, an event or a later part of it, goes through the one check every control's state comes from
    // (`rangeSaveState`): within the main stream's footage and now, and nothing asked when none of it is left.
    nowUs = serverNow();
    const state = rangeSaveState(range, nowUs, oldest, can);
    if (state.kind !== 'ready') {
      showToast('save-failed', state.reason, from);
      return;
    }
    range = state.range;
    saveBusy = true;
    try {
      const deps = { check: checkExport, download: (path: string, fileName: string) => download(session.client.origin + path, fileName) };
      const request = { cameraId, cameraName: name ?? 'Camera', range, ability: can, nowUs: serverNow(), timeZone, sound: rangeSound(range), askedMomentsAgo: performance.now() - lastSavedAt < EXPORT_RESERVATION_MS };
      const outcome: SaveOutcome = job === null ? await saveClip(deps, request) : await saveEventParts(deps, request, job.part);
      if (outcome.kind === 'saving') lastSavedAt = performance.now();
      // A later part of an event (the rest after a format change): offered on the toast, and kept for the Save clip
      // menu until it is saved or the toast is dismissed. An event's save that offers none (its
      // last part saved, or a refusal that will not pass) lets go of it.
      const next = outcome.next ?? null;
      if (job) pendingParts?.settle(job.subject, next, from);
      const nextAction = next && job
        ? { label: `Save part ${next.part}`, run: () => void saveRange(next.range, { subject: job.subject, part: next.part }, from), part: job.subject }
        : undefined;
      if (outcome.kind === 'saving') showToast(outcome.gaps.length ? 'saving-gaps' : 'saving', outcome.text, from, nextAction);
      else if (outcome.offer) {
        const offer = outcome.offer;
        showToast('save-failed', outcome.text, from, { label: 'Save that part', run: () => void saveRange(offer, null, from) });
      } else showToast('save-failed', outcome.text, from, nextAction);
    } finally {
      saveBusy = false;
    }
  }
  /**
   * Later parts of events still to be saved, this sign-in's: kept outside the screen by the event
   * that started each, so they outlast another pick, another camera and another screen.
   */
  const pendingParts = $derived(pendingPartsFor($sessionEvents));
  let partsKept = $state.raw<readonly PendingPart[]>([]);
  $effect(() => {
    const store = pendingParts;
    partsKept = store?.parts ?? [];
    if (!store) return;
    return store.subscribe(() => { partsKept = store.parts; });
  });
  /** A save's event as the store keeps it: this camera's row by its incidents, or a clip by its ID. */
  const subjectOf = (target: SaveTarget): PartSubject => ({ cameraId, kind: target.kind, ids: target.ids });
  /** Whether this range is asked for with its sound. */
  const rangeSound = (range: Range) => saveSound({ may: savedSounds !== null, ...someIn(savedSounds, [range]), chosen: deviceSettings.current.saveSound }).asks;
  function onSave(lengthUs: number) {
    nowUs = serverNow();
    const at = timeline.live ? nowUs : timeline.view.playheadUs;
    if (!ability) return;
    const state = clipLengthState(at, lengthUs, nowUs, oldest, ability);
    if (state.kind === 'ready') void saveRange(state.range);
    else showToast('save-failed', state.reason, startingControl());
  }

  // Save event: the event selected or playing (`eventSaveTarget`: a grouped row whole, the events browser's row in
  // its player) with 3 s either side, first in the Save clip menu and, in the events browser, the player's header
  // button (`saveEvent`). Its words are a clip's; an event that crosses a format change is saved in parts.
  const targetToBeSaved = $derived(eventSaveTarget({
    selectedId: selectedEventId,
    embeddedRow: embed?.row ?? null,
    pick: savePick,
    rows: listSnapshot.rows,
    events: trackEventList,
    playheadUs: timeline.live ? null : timeline.view.playheadUs,
  }));
  const eventToBeSaved = $derived(targetToBeSaved?.event ?? null);
  // The Save clip menu offers a pending later part of the event it would save, in place of the whole event.
  const menuPart = $derived.by(() => {
    void partsKept;
    return targetToBeSaved && pendingParts ? pendingParts.find(subjectOf(targetToBeSaved)) : null;
  });
  const saveEventLabel = $derived(eventToBeSaved && $sessionEvents
    ? `${eventItemText(eventToBeSaved, secondUs, timeZone)}${menuPart ? ` · part ${menuPart.next.part}` : ''}` : null);
  const saveEventHint = $derived(menuPart
    ? `The rest of the event, from ${formatTime(menuPart.next.range.start_us, timeZone, true)}, where the camera’s video format changes` : null);
  /** Why an event cannot be saved now (its footage gone, too long), or null when it can (`eventSaveState`). */
  const whyNot = (event: SavedEvent | null): string | null => {
    if (!event || !ability) return null;
    const state = eventSaveState(event, secondUs, oldest, ability);
    return state.kind === 'ready' ? null : state.reason;
  };
  /** The same for a later part's range (`rangeSaveState`, the check `saveRange` makes). */
  const whyNotPart = (part: EventPart): string | null => {
    if (!ability) return null;
    const state = rangeSaveState(part.range, secondUs, oldest, ability);
    return state.kind === 'ready' ? null : state.reason;
  };
  const saveEventOff = $derived(menuPart ? whyNotPart(menuPart.next) : whyNot(eventToBeSaved));
  function saveTheEvent(target: SaveTarget | null, control?: HTMLElement) {
    if (!target || !ability || recording.kind === 'none') return;
    nowUs = serverNow();
    // Nothing is asked for an event that cannot be saved: its footage gone, or too long.
    const state = eventSaveState(target.event, nowUs, oldest, ability);
    if (state.kind === 'ready') void saveRange(state.range, { subject: subjectOf(target), part: 1 }, control);
  }
  /** Save event from the Save clip menu: the event selected or playing, or its pending later part. */
  function saveSelectedEvent() {
    const pending = menuPart;
    // The save it continues keeps its opener (the header's button, say), whatever has the focus now.
    if (pending) void saveRange(pending.next.range, { subject: pending.subject, part: pending.next.part }, pending.opener);
    else saveTheEvent(targetToBeSaved);
  }
  // Send a link…: last in the Save menu and in an event's own, only for who may. The clip is cut around the playhead, or
  // is the event that Save event would save.
  let clipToSend = $state.raw<ClipSource | null>(null);
  const sends = $derived(sendsLinks($recorder) && recording.kind !== 'none');
  function sendLink(event: SavedEvent | null, atUs: number) {
    clipToSend = { cameraId, cameraName: name ?? 'Camera', event, atUs, oldest };
  }
  // Embedded, the row the browser's header shows: what its Save event button saves.
  const shownTarget = $derived<SaveTarget | null>(embed?.row
    ? { event: rowEvent(embed.row), kind: 'row', ids: embed.row.members.map((member) => member.id) } : null);
  const shownEvent = $derived(shownTarget?.event ?? null);
  const shownOff = $derived(whyNot(shownEvent));
  /** Save event from the events player's header (`control`, its button): the row the header shows. */
  export function saveShownEvent(control?: HTMLElement): void {
    saveTheEvent(shownTarget, control);
  }
  $effect(() => {
    const state = { available: shownEvent !== null && !!$sessionEvents && recording.kind !== 'none', off: shownOff, busy: saveBusy };
    untrack(() => {
      if (eventSave?.available !== state.available || eventSave.off !== state.off || eventSave.busy !== state.busy) eventSave = state;
    });
  });

  // Recorded playback. The controller says which recorded lane the screen wants (`lane`, a new number for a new
  // one) and whether the live view is asked for pictures; the screen places a canvas for each lane and makes its
  // client there, and moves the timeline's playhead to where the controller says it stands.
  // Opened on an event or a time, the live view stays out of the recording's way.
  const opensRecorded = untrack(() => {
    const route = currentRoute();
    return embedded || eventInRoute(route, cameraId) !== null || (route.screen === 'camera' && route.id === cameraId && route.query.t !== undefined);
  });
  let liveInUse = $state(!opensRecorded);
  $effect(() => { picture?.setInUse(liveInUse); });
  let playbackView = $state.raw<PlaybackView | null>(null);
  const playback = new CameraPlayback({
    live: {
      setInUse: (inUse) => { liveInUse = inUse; },
      stats: () => untrack(() => picture)?.readout().stats ?? null,
    },
    clock: screenClock,
    serverNowUs: serverNow,
    opensRecorded,
    // Main, unless only the sub stream's footage reaches the time; clip starts also use
    // loaded coverage up front (sub-only or a real main end < LATE_MAIN_US with sub covering). Once main is asked, it stays main.
    streamAt: (timeUs, forClip) => untrack(() =>
      forClip && clipHasShortMainWithSub(coverage, timeUs, serverNow(), LATE_MAIN_US)
        ? 'sub'
        : recordedStreamAt(recording, timeUs, serverNow(), forClip ? coverage : undefined)),
    subCovers: (timeUs) => untrack(() => footageKnown && streamFootageCovers(recording, 'sub', timeUs, serverNow())
      && coverageAtTime(coverageInRange(coverage, serverNow(), timeUs, timeUs), timeUs).kind !== 'gap'),
    footageCovers: (timeUs) => untrack(() => footageCovers(recording, timeUs, serverNow())),
    changed: (view) => {
      playbackView = view;
      if (view.kind !== 'gap') pendingGapStep = false;
      // The still on screen follows each change as it happens: a stop that ends (a seek, a cluster
      // tap, a step, Play, live) drops what it had on its way before anything of it can land.
      const isLive = untrack(() => timeline.live);
      untrack(() => stills)?.gap.follow(stillStopOf(view, isLive));
      untrack(() => timedStills)?.follow(timedGapTargetOf(view, isLive, untrack(() => scrubState), untrack(() => gapStepGen)));
    },
    seekSent: __SW_TEST_HOOKS__ ? () => { counters.seeksSent++; } : undefined,
    // Any move of the playhead drops a [ or ] still being answered, and ends the lead-in of a pick's playback.
    moved: () => {
      steps.cancel();
      stepOrigin.moved();
      clipEnded = false;
    },
    // Caught up with now while following: the timeline goes live too, as Go live would.
    turnedLive: () => {
      steps.cancel();
      selectedEvent = null;
      eventsList?.cancelPendingStep();
      nowUs = serverNow();
      scale.goLive(nowUs);
      card.close();
      showToast('caught-up', 'Caught up · live', startingControl());
    },
    ranOut: (untilUs) => scale.ranOut(untilUs),
    // The clip stopped at its end: the event is over for the timeline too, and a finger gets the bar without asking.
    stopped: () => {
      clipEnded = true;
      scale.ranOut(clip?.endUs ?? null);
      if (!pointing) bar.tell('ended');
    },
  });
  const pv = $derived(playbackView ?? playback.view);
  /** The recorded picture is what is on the screen: it is there, and not under a live one that was paused on (`heldUs`). */
  const recordedOn = $derived(pv.recordedShown && pv.heldUs === null);
  // A new live picture ends any press.
  $effect(() => {
    void picture;
    untrack(() => presses.end());
  });
  const playing = $derived(timelineLive || pv.kind === 'playing' || pv.kind === 'following' || (pv.kind === 'gap' && !!pv.gap?.playing));

  // The play bar: over the picture while the timeline is off, recorded or live. The clip is the event opened, until the
  // playhead leaves it; the timeline's own visit to it (`scale`) ends by its own rules.
  let clip = $state.raw<Clip | null>(null);
  /** It stopped at its end, or its line was dragged there, and nothing has been asked since. */
  let clipEnded = $state(false);
  $effect(() => {
    const at = pv.seekUs ?? pv.playheadUs, asked = pv.seekUs !== null;
    if (clip && (timelineLive || selectedEventId !== clip.id || (at !== null && !busy && outOfClip(clip, at, asked)))) {
      clip = null;
      clipEnded = false;
    }
  });
  $effect(() => { playback.stopAt(clip && stopsAtEnd({ events: embedded, timeline: panelUp }) ? clip.endUs : null); });
  /** Nothing is recorded from where the clip opened to its end: at most a still of it. */
  const clipUnrecorded = $derived(recording.kind === 'none' || (clip !== null && clip.endUs !== null && pv.kind === 'gap' && pv.gap?.playing === false
    && (pv.gap.startUs ?? Infinity) <= clip.openUs && (pv.gap.endUs ?? 0) >= clip.endUs));
  /** Recorded footage that can be played is on the picture, or on its way to it. */
  const barPlays = $derived(!timelineLive && !clipUnrecorded
    && (pv.kind === 'seeking' || pv.kind === 'paused' || pv.kind === 'playing' || pv.kind === 'gap' || pv.kind === 'following'));
  const barOn = $derived(panelAvailable && barHere({ timeline: dockMounted, still: !timelineLive && !barPlays }));
  /** What is in it, as the timeline would have it. Nothing can be saved or sent of a camera whose recordings aren't there for this person. */
  const barOffers = $derived(barParts({
    recorded: !timelineLive, timeline: dockMounted, playable: barOn, clip: barOn && clip !== null && clip.endUs !== null,
    snapshot: panelAvailable, save: recording.kind !== 'none', link: sends,
  }));
  let playBar: ReturnType<typeof PlayBar> | undefined = $state();
  let barSaveOpen = $state(false);
  let barUp = $state(false);
  // A drag on its line (`busy`: there is no other with the timeline off), the keyboard's focus in it, its Save menu and
  // the sheet that sends a link hold it.
  const bar = new BarShowing(screenClock, (shown) => { barUp = shown; },
    () => barOn && (busy || barSaveOpen || clipToSend !== null || !!root?.querySelector('[data-play-bar] :focus-visible')));
  $effect(() => {
    // Under a mouse it has the buttons' time, unless those stay for the events beside the picture.
    const withButtons = pointer === 'touch' ? timelineLive : !overlayPinned(layout, eventsMounted);
    bar.set({ playing, here: barOn, live: timelineLive, buttons: withButtons ? overlay.shown : null, touch: untrack(() => pointer) === 'touch' });
  });
  $effect(() => {
    void [barSaveOpen, clipToSend];
    // Closed again, its time starts anew: what was picked is said over it.
    untrack(() => bar.tell('use'));
  });
  const savingNow = $derived(snapshotBusy || saveBusy || (toast !== null && SAVE_TOASTS.has(toast.kind)));
  $effect(() => {
    const now = savingNow;
    untrack(() => bar.tell(now ? 'message' : 'message-over'));
  });
  $effect(() => () => bar.dispose());
  /** Its colour on the timeline: the mark's, else its row's, else as it was opened. */
  const barClip = $derived.by(() => {
    if (!clip) return null;
    const id = clip.id, row = listSnapshot.rows.find((each) => each.members.some((member) => member.id === id));
    return { ...clip, classes: trackEventList.find((event) => event.id === id)?.classes ?? (row ? [row.primaryClass] : clip.classes) };
  });
  function playClipAgain() {
    if (!clip) return;
    playback.playFrom(clip.openUs, coverage.earliestUs, clip.endUs);
    stepOrigin.picked(clip.openUs);
  }
  function scrubClip(seconds: number) {
    if (!clip) return;
    busy = true;
    playback.scrub(Math.round(clip.startUs + seconds * 1_000_000));
  }
  /** The line let go, or moved by a key. At its right end the clip is over, on its last picture. */
  function settleClip(seconds: number) {
    nowUs = serverNow();
    const at = clip ? Math.round(clip.startUs + seconds * 1_000_000) : timeline.view.playheadUs;
    const over = clip !== null && clip.endUs !== null && at >= clip.endUs;
    if (!timeline.live) playback.settle(over ? clip!.endUs! - 2 : at, coverage.earliestUs, !over);
    clipEnded = over;
    busy = false;
    bar.tell('use');
  }

  // Boxes: the Boxes button and B where the camera has detection (the view was opened
  // with Tracks, and health says the camera is analysed); the chip beside the clock says why boxes are missing or late.
  const boxesHere = $derived(viewHasTracks && cameraHealth?.analysis != null);
  const screenProfile = $derived(!timelineLive && recordedOn ? recordedProfile : report.profile);
  const boxChip = $derived(boxesHere ? boxesChip({
    boxes: $deviceSettings.boxes,
    paused: cameraHealth?.analysis?.state === 'paused',
    failed: cameraHealth?.analysis?.state === 'failed',
    unaligned: screenProfile !== null && (cameraHealth?.streams[screenProfile]?.warnings.includes('overlays_unaligned') ?? false),
    live: timelineLive,
    playing,
    speedQuarters: speed,
    behindUs: report.boxesBehindUs,
  }) : null);
  const message = $derived(timelineLive || clipEnded ? null : playbackMessage(pv, secondUs, timeZone));

  // The performance figures (I, or their button): one switch with the grid's, kept on this device. They are the live
  // picture's, so there are none away from live, over a still, or for a camera that is not sending.
  const figuresOn = $derived($readoutSwitch);
  const toggleFigures = () => readoutSwitch.set(!readoutSwitch.on);
  const hasFigures = $derived(!embedded && screen.kind !== 'missing');
  const figuresShown = $derived(figuresOn && !embedded && signedIn && visible && report.pictured && timelineLive && !pv.recordedShown
    && (screen.kind === 'live' || screen.kind === 'stopped'));

  // The preview card's pictures while the playhead is dragged.
  let cardView = $state.raw<CardView>({ lane: null, pictureUs: null, noPicture: false });
  // The sub stream's key pictures where it has footage, else the main stream's (the owner's trial).
  const card = new CardPictures(screenClock, (view) => { cardView = view; },
    (stream, timeUs) => untrack(() => streamFootageCovers(recording, stream, timeUs, serverNow())), serverNow);
  let scrubbing = false;
  let scrubTimeUs = $state.raw<number | null>(null);
  function onScrubChange(scrub: { timeUs: number } | null) {
    // A new drag cancels a seek still pending.
    if (scrub && !scrubbing) playback.dragStart();
    scrubbing = scrub !== null;
    scrubTimeUs = scrub?.timeUs ?? null;
    card.scrub(scrub?.timeUs ?? null);
  }
  // The dock went (the panel down, or no panel): its card goes with it, and no lane is made for it until a new drag.
  $effect(() => {
    if (!dockMounted) {
      scrubTimeUs = null;
      untrack(() => card.close());
    }
  });

  // Stills between events ("Stills in a gap"): with analysis on the server, the stored
  // stills fill the card over a gap and the picture paused in one. One store of this camera's stills while signed in.
  const stillsOn = $derived(signedIn && ($recorder?.info.capabilities.includes('analysis.v1') ?? false));
  // Full-size timed stills in a gap (capability stills.timed): independent of analysis/preview stills.
  const timedStillsOn = $derived(signedIn && ($recorder?.info.capabilities.includes('stills.timed') ?? false));
  type Stills = { store: StillStore; card: StillAsker; gap: GapStill };
  const NO_STILL_VIEW: StillView = { forUs: null, pictureUs: null, bitmap: null };
  let stills = $state.raw<Stills | null>(null);
  let cardStillView = $state.raw<StillView>(NO_STILL_VIEW);
  let gapStillView = $state.raw<GapStillView>(null);
  let timedStills = $state.raw<TimedStillController | null>(null);
  let timedStillView = $state.raw<GapStillView>(null);
  let gapStepGen = $state(0);
  let pendingGapStep = false;
  $effect(() => {
    if (!stillsOn) return;
    return untrack(() => {
      // Through the session's client: a 401 signs out as any other request's does.
      const store = new StillStore({
        times: timesFetcher(session.client, cameraId), still: stillFetcher(session.client, cameraId), decode: decodeStill,
        clock: screenClock, serverNowUs: serverNow,
      });
      const made: Stills = {
        store,
        card: new StillAsker(store, screenClock, (view) => { cardStillView = view; }),
        gap: new GapStill(store, screenClock, (view) => { gapStillView = view; }, (atUs) => {
          if (pendingGapStep) {
            pendingGapStep = false;
            gapStepGen++;
          }
          playback.moveInGap(atUs);
        }, (direction) => playback.step(direction, made.gap.view !== null)),
      };
      stills = made;
      return () => {
        made.card.dispose();
        made.gap.dispose();
        store.dispose();
        if (stills === made) stills = null;
        cardStillView = NO_STILL_VIEW;
        gapStillView = null;
      };
    });
  });
  $effect(() => {
    if (!timedStillsOn) return;
    return untrack(() => {
      const made = new TimedStillController({
        list: timedStillListFetcher(session.client, cameraId),
        fetch: timedStillFetcher(session.client, cameraId),
        decode: decodeStill,
        changed: (view) => { timedStillView = view; },
      });
      timedStills = made;
      return () => {
        made.dispose();
        if (timedStills === made) timedStills = null;
        timedStillView = null;
      };
    });
  });
  /** The card's still for the dock: the answer to its last ask, or null without stills. */
  const cardStill = $derived(stills ? { forUs: cardStillView.forUs, pictureUs: cardStillView.pictureUs } : null);
  /** The gap at a time, as the track's coverage draws it, or null where it shows none. */
  function gapAt(timeUs: number) {
    const point = coverageAtTime(coverageInRange(coverage, nowUs, timeUs, timeUs), timeUs);
    return point.kind === 'gap' ? point : null;
  }
  const scrubState = $derived.by<TimedScrubState>(() => {
    if (scrubTimeUs === null) return { kind: 'none' };
    const gap = gapAt(scrubTimeUs);
    return gap ? { kind: 'gap', timeUs: scrubTimeUs, startUs: gap.startUs, endUs: gap.endUs } : { kind: 'footage' };
  });
  function onCardStill(timeUs: number | null) {
    const gap = timeUs === null ? null : gapAt(timeUs);
    stills?.card.ask(timeUs !== null && gap ? stillAsk(timeUs, gap) : null);
  }
  // The panel closing (by any means, the card up or not) ends what the card asked for.
  $effect(() => {
    const made = stills;
    if (made && (!panelUp || !dockMounted)) untrack(() => made.card.ask(null));
  });
  // Paused in a gap: the still nearest the playhead inside the lane's exact gap (the server's Gap notice, never the
  // track's coarser coverage), for this stop in the gap only, and kept on screen after it until the picture taking its
  // place draws. The controller's changes reach it as they happen (above); this follows live and a new store.
  $effect(() => {
    const made = stills;
    if (!made) return;
    const stop = stillStopOf(pv, timelineLive);
    untrack(() => made.gap.follow(stop));
  });
  $effect(() => {
    const made = timedStills;
    if (!made) return;
    const target = timedGapTargetOf(pv, timelineLive, scrubState, gapStepGen);
    untrack(() => made.follow(target));
  });
  /** The still on screen: full-size timed still when loaded, else small preview still until it loads (or on 404/503). */
  const hasCameraText = $derived($recorder?.info.capabilities.includes(TEXT_OVERLAYS) ?? false);
  const stillText = $derived(hasCameraText ? cameraTextConfig(name ?? '', camera?.textOverlays,
    $viewing?.value, $recorder?.info.timezone) : undefined);
  let overlayBar: HTMLElement;
  let topBand = $state(0);
  /** Where the first letters under the row's badges begin. */
  let underBadges = $state(0);
  let floatingBand = $state(0);
  let safe = $state({ top: 0, right: 0, bottom: 0, left: 0 });
  /** The bar over the picture: its height, where its tools end as drawn, and how far what is at its right, with the chips at their widest, reaches in from the window's edge. */
  let barRow = $state({ height: 0, end: 0, reach: 0 });
  let chipsAt = $state<ChipsPlace>('row');
  let chipsWidest: HTMLElement | undefined = $state();
  /** The longest days there are, before the longest time. */
  const widestTimes = $derived(['yesterday', 'Wed 28 Dec'].map((day) => `${day} ${clockText(22, 58, 58)}`));
  // Measured before it is painted. What the chips say now has no part in it, so they don't come and go with that.
  $effect(() => {
    const parts = ['[data-camera-bar]', '[data-camera-bar] nav', '[data-camera-bar] .tools .bar-group'].map((each) => root.querySelector<HTMLElement>(each));
    const [top, tabs, group] = parts, sizes = chipsWidest;
    if (!hasBar || !top || !tabs || !group || !sizes) {
      chipsAt = 'row';
      return;
    }
    const observer = new ResizeObserver(() => {
      const edge = top.getBoundingClientRect().right, tools = edge - group.getBoundingClientRect().left;
      const [wide, short] = [...sizes.children].map((each) => (each as HTMLElement).offsetWidth);
      const place = chipsPlace({ width: top.offsetWidth, tabs: tabs.offsetWidth, tools, wide, short });
      const safeTop = parseFloat(getComputedStyle(top).paddingTop) || 0;
      chipsAt = place;
      const next = { height: top.offsetHeight, end: (top.offsetHeight + safeTop + TOOLS_HEIGHT_PX) / 2, reach: tools + (place === 'row' ? 0 : CHIPS_GAP_PX + (place === 'bar' ? wide : short)) };
      if (!sameFields(barRow, next)) barRow = next;
    });
    for (const each of [top, tabs, group, ...sizes.children]) observer.observe(each);
    return () => observer.disconnect();
  });
  $effect(() => {
    if (!overlayBar) return;
    const observer = new ResizeObserver(() => {
      const css = getComputedStyle(overlayBar);
      const inset = (side: string) => parseFloat(css.getPropertyValue('--safe-' + side)) || 0;
      safe = { top: inset('top'), right: inset('right'), bottom: inset('bottom'), left: inset('left') };
      topBand = overlayBar.offsetHeight - (phonePortrait ? 0 : 20);
      const above = parseFloat(css.paddingTop) || 0, under = parseFloat(css.paddingBottom) || 0;
      underBadges = badgesEnd(above, overlayBar.offsetHeight - above - under, overlayBar.dataset.fit?.includes('lines') ?? false) + BADGE_GAP;
    });
    observer.observe(overlayBar);
    return () => observer.disconnect();
  });
  $effect(() => { if (dockHeight > 0) floatingBand = Math.round(dockHeight) + 10; });
  // Where the row ends, for what hangs under it here and for the frame's banner. A phone held upright has one line of 44 px.
  $effect(() => {
    const frame = root.closest<HTMLElement>('.sw-frame');
    if (!frame || phonePortrait || topBand === 0) return;
    // The scrim reaches 28 px past the row, 20 of which `topBand` leaves out.
    frame.style.setProperty('--camera-row-bottom', `${topBand - 8}px`);
    return () => frame.style.removeProperty('--camera-row-bottom');
  });
  /** How much of the picture's foot the play bar takes, for what else stands there. */
  const barLift = $derived(barOn && barUp ? (pointer === 'touch' ? BAR_TOUCH_HEIGHT_PX : BAR_HEIGHT_PX) + Math.max(BAR_INSET_PX, safe.bottom) : 0);
  // The camera's text keeps clear of what of the overlay lies over it while that shows, and goes to the picture's top once
  // it has faded, as in the Mac app. It never makes way for the play bar, which lies over it.
  // The same object while they are the same: each new one is sent to the worker, which draws the picture again for it.
  let lastInsets: TextInsets | null = null;
  /** Where the letters begin at each side of the picture's top, under the row over them. A picture that is lower has nothing over it. */
  const rowOver = (shown: boolean) => {
    const { top, left, width } = inArea.canvas;
    const clears = textClears({ bar: hasBar, tools: size.width - barRow.reach < left + width, chips: chipsAt, names: !embedded });
    const under = (row: 'bar' | 'row' | null) => {
      const [end, badges] = row === 'bar' ? [barRow.height, barRow.end + BADGE_GAP] : [topBand, underBadges];
      return shown && row !== null && end > Math.max(top, safe.top) ? badges - top : undefined;
    };
    return { rowLeft: under(clears.left), rowCenter: under(clears.center), rowRight: under(clears.right) };
  };
  const textInsets = $derived.by(() => {
    const insets = {
      ...rowOver(overlay.shown),
      top: Math.max(0, safe.top - inArea.canvas.top),
      bottom: Math.max(0, Math.max(safe.bottom, layout === 'floating' ? floatingBand : 0) - Math.max(0, area.height - inArea.canvas.top - inArea.canvas.height)),
      left: Math.max(0, safe.left - inArea.canvas.left),
      right: Math.max(0, safe.right - Math.max(0, area.width - inArea.canvas.left - inArea.canvas.width)),
      letters: Math.min(area.height, fitted.height),
    };
    if (!sameFields(lastInsets, insets)) lastInsets = insets;
    return lastInsets ?? insets;
  });
  $effect(() => {
    picture?.setTextInsets(textInsets);
    recordedClient?.setTextInsets(textInsets);
  });
  /** Where the zoom's label goes under the text at the picture's top right, as that is while the buttons show, whether they do or not. */
  let textMeasure: CanvasRenderingContext2D | null = null;
  const zoomLabelTop = $derived.by(() => {
    if (!pictureZoomed || !stillText || !$deviceSettings.showCameraText) return 0;
    textMeasure ??= document.createElement('canvas').getContext('2d');
    if (!textMeasure) return 0;
    const { left, top, width, height } = inArea.canvas, box: Rect = [left, top, width, height];
    return underCorner(linesOf(textMeasure, stillText, { pts: 0 }, box, { ...textInsets, ...rowOver(true) }).lines, box);
  });
  const gapStillShown = $derived(timelineLive ? null : timedStillView ?? gapStillView);
  const gapStillIsTimed = $derived(!timelineLive && timedStillView !== null);
  const gapStillPlayheadUs = $derived(scrubTimeUs !== null ? scrubTimeUs : pv.kind === 'gap' && pv.gap ? pv.gap.atUs : timeline.view.playheadUs);
  const gapStillChipTime = $derived(gapStillIsTimed && timedStillView ? stillChipTime(timedStillView.pictureUs, gapStillPlayheadUs, timeZone) : null);
  /** A picture is on screen for Snapshot: the live one while live, else the recorded one or a still in a gap. */
  const canSnapshot = $derived(signedIn && (timelineLive || pv.heldUs !== null ? report.pictured : pv.recordedShown || gapStillShown !== null));
  // A box press ends when the person moves on (tapBox): one value for all of it (box-press.ts), so playback's own
  // progress (a new picture's time) ends nothing, while a frame step, a still taking over and the grants going stale or
  // losing playback do.
  const pressScene = $derived(pressSceneOf({
    selectedEvent: selectedEvent?.id ?? null, live: pv.kind === 'live', seekUs: pv.heldUs ?? pv.seekUs, lane: pv.lane,
    recordedShown: recordedOn, cameraId, panelUp, signedIn, steps: frameSteps, stillShown: gapStillShown !== null, mayOpen,
  }));
  // A press is made in the scene it reads at its release (tapBox), so a press made after a change the screen has not yet
  // reported here (the second click of two, after the first toggled the panel) is kept.
  $effect(() => {
    void pressScene;
    untrack(() => presses.moved(pressScene));
  });
  /** The clock's time while a preview still is on screen; for a full-size timed still the chip gives its time when it differs from the playhead. */
  const stillClockUs = $derived(scrubTimeUs !== null || gapStillIsTimed ? null : (gapStillShown?.pictureUs ?? null));
  // The overlay's state chip: the camera's live state while the timeline is live; the time the playhead stands at
  // once it has left live (a still's own while one is on screen).
  const chip = $derived(overlayChip(
    { chip: screen.chip, tone: screen.tone, pulse: screen.pulse },
    timelineLive ? null : { timeUs: stillClockUs ?? timeline.view.playheadUs, nowUs: secondUs, timeZone },
  ));
  const badge = $derived(stateBadge(chip.text, chip.tone === 'recorded', phonePortrait));
  // The stream chip names the picture on screen: the recording's, by its size, while a
  // recorded picture is up (SD on sub-only footage), and the live view's otherwise. Over a still there is none:
  // the still chip says what the picture is.
  /**
   * Why the live view shows the stream it shows: the view's own note (stepped down, Slow, a stream this browser
   * cannot play), else the stream the owner kept (`kept`); only while live is on screen.
   */
  const liveNote = $derived(gapStillShown || !timelineLive || pv.recordedShown ? null : report.note ?? kept);
  function onNoteAction(action: NoteAction) {
    const value = $recorder;
    if (!picture || !value) return;
    const note = report.note;
    if (action === 'try-main') {
      picture.tryMain();
      kept = null;
    } else if (action === 'keep-sub') {
      picture.keep('sub');
      kept = { kind: 'kept', profile: 'sub', remembered: false };
    } else if (action === 'use-other' && note?.kind === 'codec') {
      picture.keep(note.other);
      writeStreamPin(() => localStorage, value.info.id, cameraId, note.other);
      kept = { kind: 'kept', profile: note.other, remembered: true };
    } else if (action === 'forget') {
      writeStreamPin(() => localStorage, value.info.id, cameraId, null);
      picture.keep(undefined);
      kept = null;
    }
  }
  const streamChip = $derived(gapStillShown ? null : !timelineLive && recordedOn ? recordedStream : report.stream);
  const streamNoteMeta = $derived(liveNote ? streamNoteWords(liveNote, name ?? '', cameraHealth?.streams.main.probe, cameraHealth?.streams.sub?.probe ?? undefined) : null);
  /** The Boxes menu has something to set here: the boxes, the text the camera has of its own, or how the picture fits. */
  const hasBoxesMenu = $derived((boxesHere || hasCameraText || !upright) && screen.kind !== 'missing');
  // Without detection there are no boxes to turn off, and B does nothing.
  const boxesOn = $derived(!boxesHere || $deviceSettings.boxes);
  const boxesTitle = $derived(boxesHere ? 'Boxes (B turns them on or off) and how the picture fits (W)' : upright ? 'Boxes' : 'How the picture fits (W)');
  const settingsHref = $derived(
    $session.phase === 'signed-in' && $session.session.role === 'admin' && !embedded && screen.kind !== 'missing'
      ? `/settings/cameras/${cameraId}` : null,
  );
  /** The camera's zone editor in Settings, on the outline searched for. */
  const areaZoneHref = $derived(settingsHref !== null && areaSought !== null
    ? formatRoute({ screen: 'settings', segments: ['cameras', cameraId], extra: [[OUTLINE_KEY, areaSought]] }) : null);
  const canSwitchSub = $derived(timelineLive && !pv.recordedShown && cameraHealth?.streams.sub != null && cameraHealth.streams.sub.state === 'live');
  /** The ⋯ menu's Previous and Next camera, by the list as it is when they are pressed. */
  const beside = (step: 1 | -1) => neighbour(listOrder(listsNow()), cameraId, step);
  const others = $derived(!embedded && beside(1) !== null);
  async function copySettingsLink(from: HTMLElement) {
    try {
      await navigator.clipboard.writeText(location.origin + settingsHref);
      showToast('link-copied', 'Camera settings link copied', from);
    } catch {
      showToast('link-copied', 'The link couldn’t be copied', from);
    }
  }
  /** On a phone the timeline's row has no room for the speed beside the previous and next event: ⋯ has it, as in the apps. */
  const speedInMore = $derived(!embedded && (arrangement === 'overlay' || (phonePortrait && viewport.width < 500)));
  /** Nor on the smallest phone for Snapshot. */
  const snapshotInMore = $derived(!embedded && phonePortrait && viewport.width < 360);
  const canStep = $derived(!timelineLive && pv.recordedShown && (pv.kind === 'paused' || (pv.kind === 'gap' && !pv.gap?.playing)));
  /** Find similar, for the event chosen here. In the Events player the button is in the header over it. */
  const similar = $derived.by(() => {
    const id = selectedEventId;
    if (embedded || id === null || !$sessionEvents || !$recorder?.info.capabilities.includes(SEARCH_CAPABILITY)) return null;
    const item = listSnapshot.rows.flatMap((row) => row.members).find((each) => each.id === id);
    return { id, off: item ? similarOff(item, serverNow()) : null };
  });
  const more = $derived.by(() => {
    if (__SW_TEST_HOOKS__) counters.menusMade += 1;
    return moreItems({
      stream: streamChip && screen.kind !== 'missing'
        ? { label: streamNoteMeta?.chip ?? streamChip, note: streamNoteMeta?.title ?? null, amber: streamNoteMeta?.amber ?? false, open: (from) => streamChipRef?.openMenu(from) } : null,
      boxes: hasBoxesMenu ? { on: boxesHere ? $deviceSettings.boxes : null, open: (from) => boxesMenuRef?.openMenu(from) } : null,
      areaSearch: areaOffered ? { on: areaOn, toggle: toggleArea } : null,
      snapshot: snapshotInMore && canSnapshot && !snapshotBusy ? saveShown : null,
      speed: speedInMore && !timelineLive ? { label: speedLabel(speed), open: (from) => dock?.openSpeed(from) } : null,
      similar: similar && { off: similar.off, run: () => navigate({ screen: 'events', query: { like: similar.id } }) },
      step: canStep ? stepPicture : null,
      resetZoom: pictureZoomed ? resetZoom : null,
      previousCamera: others ? () => switchTo(beside(-1)) : null,
      nextCamera: others ? () => switchTo(beside(1)) : null,
      settingsHref,
      copySettingsLink: settingsHref && navigator.clipboard ? (from) => void copySettingsLink(from) : null,
      performance: hasFigures && timelineLive ? { on: figuresOn, toggle: toggleFigures } : null,
      fullScreen: !embedded && fullScreenAvailable() ? { on: pageFull, toggle: toggleFullScreen } : null,
      back: arrangement === 'overlay' && !embedded ? goBack : null,
      keys: openKeysSheet,
    });
  });
  /**
   * What the picture on screen is and its time, from the canvas shown: a still's, the recorded picture's (also while Go
   * live waits for the live view to draw), the live view's (its time read when asked), or none.
   */
  const shownPicture = $derived(gapStillShown ? { kind: 'still', timeUs: gapStillShown.pictureUs as number | null }
    : recordedOn ? { kind: 'recorded', timeUs: pv.pictureUs }
    : pv.heldUs !== null ? { kind: 'held', timeUs: pv.heldUs }
    : report.pictured ? { kind: 'live', timeUs: null } : { kind: 'none', timeUs: null });
  // Enhance (`enhance.ts`): the part of the recorded picture on the screen, enlarged by the server.
  let enhanceView = $state.raw<EnhanceView>({ kind: 'off' });
  const enhancer = new Enhancer({
    ask: (shown, atUs, signal) => {
      // No more pixels than this screen has, also when the window is made larger while the picture is there.
      const shown_width = Math.ceil(Math.max(inArea.canvas.width, window.screen.width) * ratio);
      if (pv.heldUs === null) return () => session.client.enhanced(cameraId, { at_us: atUs, ...shown, shown_width }, signal);
      // The server hasn't recorded what is on the screen, so it is sent the part.
      const cut = (picture?.cut(shown, LARGEST_PART) ?? Promise.resolve(null)).then((held) => (held?.cut ? { ptsUs: held.ptsUs, ...held.cut } : null));
      return sending(cut, async ({ ptsUs, part }, body) =>
        (signal.aborted ? null : session.client.enhancedSent(cameraId, { at_us: ptsUs, ...part, shown_width }, body, signal)));
    },
    after: (ms, run) => screenClock.after(ms, run),
    changed: (view) => { enhanceView = view; },
    decode: (file) => createImageBitmap(file),
  });
  /** What the main stream has recorded, as the server's live entry has it (`mainRecorded`). */
  const mainFootage = $derived(recording.kind === 'unknown' ? undefined : recording.kind === 'none' ? null : recording.footage.main ?? null);
  /** The picture an enhanced one is made from. Recorded: the main stream's wherever that has the moment, whatever plays here. */
  const enhanceSource = $derived.by(() => {
    if (pv.heldUs !== null) return report.size;
    const at = pv.pictureUs;
    if (recordedProfile === 'main' || at === null) return recordedSize;
    const probe = cameraHealth?.streams.main.probe, point = coverageAtTime(coverageInRange(coverage, nowUs, at, at), at);
    const read = point.kind === 'recorded' ? true : point.kind === 'sub-only' || point.kind === 'gap' && !point.openEnd ? false : null;
    const main = mainRecorded(at, read, mainFootage);
    return sourceSize(main, probe?.width && probe.height ? { width: probe.width, height: probe.height } : null, recordedSize);
  });
  const enhancePart = $derived(viewOf(zoom, inArea.part));
  const enhanceUs = $derived(pv.heldUs ?? pv.pictureUs);
  /** All but the part: whether the picture on the screen can be enhanced at all. */
  const enhanceMoment = $derived(signedIn && ($recorder?.info.capabilities.includes(pv.heldUs !== null ? ENHANCE_SENT_CAPABILITY : ENHANCE_CAPABILITY) ?? false) && enhanceUs !== null && !busy
    // The server does it. One that is there stays when the server goes.
    && (!$connection.down || enhanceView.kind === 'on') && !timelineLive && !gapStillShown && (pv.heldUs !== null || (pv.recordedShown && pv.kind === 'paused')));
  const enhanceOffered = $derived(offersEnhance({
    recorded: enhanceMoment, still: enhanceMoment, zoomed: pictureZoomed, picture: enhanceSource, part: enhancePart, drawn: inArea.canvas.width * ratio,
  }));
  /** The part in view, to ask for; null when it can't be enhanced. */
  function enhanceAsked() {
    return enhanceOffered && enhancePart && enhanceUs !== null ? { part: insidePicture(enhancePart), atUs: enhanceUs } : null;
  }
  // Another moment, or a picture that goes on: the enhanced one is of something else then.
  const enhanceOf = $derived(enhanceMoment ? `${cameraId} ${pv.heldUs !== null ? 'held' : ''} ${enhanceUs}` : null);
  $effect(() => {
    void enhanceOf;
    return () => enhancer.end();
  });
  // So it is of another part. But a panel that opens beside the picture, as with the first outline of an area search, or the
  // window's edge moves what is in view too, and nobody asked for another picture then.
  const enhanceAt = $derived(enhancePart ? [enhancePart.x, enhancePart.y, enhancePart.w, enhancePart.h].join(' ') : null);
  let enhanceRoom = '';
  $effect(() => {
    void enhanceAt;
    const room = `${area.width} ${area.height}`;
    untrack(() => {
      if (room !== enhanceRoom) enhancer.resized(enhanceAsked);
      else if (!enhancer.settling) enhancer.end();
      enhanceRoom = room;
    });
  });
  const enhancePressed = $derived(enhanceView.kind === 'on' || enhanceView.kind === 'working');
  const enhanced = $derived(enhanceView.kind === 'on' ? enhanceView.picture : null);
  /** The original shows in its place, to compare the two. */
  const comparing = $derived(enhanceView.kind === 'on' && enhanceView.original);
  // Neither of the two has boxes, so that only the picture changes.
  const noBoxes = $derived(enhanceView.kind === 'on');
  $effect(() => {
    picture?.hideBoxes(noBoxes);
    recordedClient?.hideBoxes(noBoxes);
  });
  const enhanceWords = $derived(enhanceView.kind === 'on' ? (comparing ? ENHANCE.originalLabel : ENHANCE.label) : enhanceView.kind === 'refused' ? enhanceView.text
    : enhanceView.kind === 'working' && enhanceView.preparing ? ENHANCE.preparing : null);
  function pressEnhance() {
    const asked = enhanceAsked();
    if (asked) enhancer.press(asked.part, asked.atUs);
    else enhancer.end();
  }
  /** What the camera's text says over an enhanced picture. */
  const enhancedFrame = $derived({ pts: enhanced?.ptsUs, recorded: true, stream: screenProfile ?? undefined, ...(pv.heldUs !== null ? report.size : recordedSize) });
  async function saveEnhanced(control?: HTMLElement) {
    const from = control ?? startingControl();
    if (!enhanced || snapshotBusy) return;
    snapshotBusy = true;
    try {
      const { ptsUs } = enhanced;
      const config = deviceSettings.current.snapshotCameraText ? stillText : undefined, picture = enhanced, frame = enhancedFrame;
      const coming = fontsComing(config);
      if (coming) await coming;
      const blob = await enhancedFile(picture, mainAspect(cameraHealth), config, frame);
      if (!blob) {
        showToast('snapshot-failed', 'The picture on screen could not be saved.', from);
        return;
      }
      const fileName = enhancedFileName(name ?? 'Camera', ptsUs, timeZone);
      saveBlob(blob, fileName);
      showToast('snapshot', `Snapshot saved · ${fileName}`, from);
    } finally {
      snapshotBusy = false;
    }
  }
  /** Snapshot, the button and S: what is on the screen, an enhanced picture as that. */
  const saveShown = (control?: HTMLElement) => void (enhanced && !comparing ? saveEnhanced(control) : takeSnapshot(control));
  /** The Save menu and Send a link, in the timeline's row and in the play bar. */
  const saving = $derived<SaveOffer>({
    time: dockStatus({ live: timelineLive, scrubUs: null, playheadUs: stillClockUs ?? timeline.view.playheadUs, nowUs: secondUs, timeZone }).time,
    overStill: gapStillShown !== null,
    snapshots: snapshotItems({ still: gapStillShown !== null, detects: boxesHere, boxesOn: $deviceSettings.snapshotBoxes, enhanced: enhanced !== null, zoomed: pictureZoomed }),
    canSnapshot: canSnapshot && !snapshotBusy,
    onsnapshot: (from, boxes, whole) => (boxes === undefined ? void (enhanced ? saveEnhanced(from) : takeSnapshot(from)) : void takeSnapshot(from, boxes, whole)),
    eventLabel: saveEventLabel,
    eventOff: saveEventOff,
    eventHint: saveEventHint,
    onevent: saveSelectedEvent,
    lengths: saveLengths,
    onlength: onSave,
    sound: savesSound.shown ? $deviceSettings.saveSound : null,
    soundNote: savesSound.says,
    onsound: (on) => deviceSettings.set('saveSound', on),
    onsendlink: sends ? () => sendLink(eventToBeSaved, timeline.live ? serverNow() : timeline.view.playheadUs) : undefined,
    busy: saveBusy,
    onopen: wantSavedSound,
  });

  // A seek or a step that lands on a still says so in the polite live region; the hover card stays quiet.
  // When it goes, its words go from the region too, so the same still announced again is new text to read.
  let announcedStill: string | null = null;
  $effect(() => {
    const at = gapStillShown?.pictureUs ?? null;
    const words = at === null ? null : stillAnnouncement(at, timeZone);
    if (words === announcedStill) return;
    untrack(() => {
      if (announcedStill !== null && announcement === announcedStill) announcement = '';
      announcedStill = words;
      if (words !== null) announcement = words;
    });
  });
  /** `,` and `.`: one picture back or forward; paused in a gap with stills, one still, until there is none that way. */
  function stepPicture(direction: 'backward' | 'forward') {
    frameSteps++;
    if (stills && pv.kind === 'gap' && pv.gap && !pv.gap.playing) {
      pendingGapStep = true;
      if (stills.gap.step(direction) === 'moved') {
        // A step, as any other, leaves the time the address gave.
        if (pin !== null) dropTime();
        return;
      }
      pendingGapStep = false;
    }
    // A still on screen stays until the step's picture draws, the clock on its time.
    playback.step(direction, gapStillShown !== null);
  }

  // The lanes' clients: made on their canvas once it is in place, closed with it.
  function attachRecorded(canvas: HTMLCanvasElement) {
    return untrack(() => {
      const value = $recorder;
      if (!value) return;
      const view = playback.view;
      const at = view.seekUs ?? view.playheadUs ?? serverNow();
      const range = laneRange(at, serverNow(), value.info.limits.playback_max_duration_us);
      // The stream the controller asked this lane for (its `streamAt`, at the time it was asked for).
      const stream = (playback.wantedStream ?? recordedStreamAt(recording, at, serverNow())) as 'main' | 'sub';
      const client = new ArchiveClient(session.client, laneInfo(value.info), cameraId, stream, range, canvas,
        undefined, undefined, undefined, { follow: true, place: canvasPlace() });
      if (eventTracks) client.setEventTracks(eventTracks);
      if (eventRegions.length) client.setEventRegions(eventRegions);
      client.setTextInsets(textInsets);
      if (noBoxes) client.hideBoxes(true);
      recordedClient = client;
      recordedProfile = stream;
      playback.attach(client);
      const stopSizing = client.onStatus((status) => {
        const shown = status.displayed;
        const label = shown?.width && shown.height ? streamLabel(shown.width, shown.height) : null;
        if (label !== null && label !== recordedStream) recordedStream = label;
        if (shown?.width && shown.height && (recordedSize?.width !== shown.width || recordedSize.height !== shown.height)) recordedSize = { width: shown.width, height: shown.height };
      });
      return () => {
        stopSizing();
        recordedStream = null;
        recordedSize = null;
        if (recordedClient === client) {
          recordedClient = null;
          recordedProfile = null;
        }
        playback.detach(client);
        client.close();
      };
    });
  }
  function attachCard(canvas: HTMLCanvasElement) {
    return untrack(() => {
      const value = $recorder;
      if (!value) return;
      // Around the time scrubbed to: the lane binds the window holding it first.
      const range = laneRange(card.wantedUs ?? serverNow(), serverNow(), value.info.limits.playback_max_duration_us);
      const client = new ArchiveClient(session.client, laneInfo(value.info), cameraId, card.stream, range, canvas, undefined, undefined, undefined, { scrubCard: true });
      card.attach(client);
      return () => {
        card.detach(client);
        client.close();
      };
    });
  }

  // The playhead stands where the controller says (the picture on screen, or the time asked for), except while a
  // gesture moves it.
  $effect(() => {
    const at = pv.playheadUs;
    if (at === null || busy) return;
    untrack(() => { if (!timeline.live) scale.moveTo(at); });
  });
  // The session ended: the recorded lanes go with the page's media worker. Away from live, paused with no recorded
  // picture and nothing pending (signed in again, or a drag that cancelled a seek and ended with nothing let go), the
  // picture is asked for again where the playhead is (the time of the picture that was on screen), once this sign-in's
  // footage is known so the same stream is chosen there, and the same picture comes back. It is the screen's own seek,
  // so an untouched `t` stays in the address as it is.
  $effect(() => {
    if (signedIn) return;
    untrack(() => {
      playback.suspend();
      card.suspend();
    });
  });
  $effect(() => {
    if (!signedIn || !$recorder || !footageKnown || busy || timelineLive || pv.kind !== 'paused' || pv.recordedShown) return;
    untrack(() => {
      ownSeekUs = timeline.view.playheadUs;
      playback.release(ownSeekUs, coverage.earliestUs);
    });
  });
  $effect(() => () => {
    playback.dispose();
    card.dispose();
  });

  /** Space and the play button. Live, it pauses on the picture of a moment ago (1.5 s, as the mockup does). */
  const LIVE_PAUSE_BACK_US = 1_500_000;
  function onPlay() {
    if (!timeline.live) {
      if (clipEnded && clip) {
        playClipAgain();
        return;
      }
      // Nothing of the clip was recorded: play goes on to the next footage, out of it.
      if (clip && clipUnrecorded) {
        clip = null;
        playback.stopAt(null);
      }
      playback.toggle();
      return;
    }
    nowUs = serverNow();
    // 4K is on the screen, and the recording has only the small stream now, or nothing: the picture stays.
    if (report.profile === 'main' && !mainRecorded(nowUs, null, mainFootage)) void pauseOnPicture();
    else pauseBack();
  }
  function pauseBack() {
    nowUs = serverNow();
    scale.moveTo(nowUs - LIVE_PAUSE_BACK_US);
    playback.release(timeline.view.playheadUs, coverage.earliestUs);
  }
  let stopping = false;
  /** Paused on the live picture itself, at its own time; as any other pause where there is none to keep. */
  async function pauseOnPicture() {
    const from = picture;
    if (!from || stopping) return;
    stopping = true;
    const held = await from.hold().finally(() => { stopping = false; });
    // Gone elsewhere in the meantime.
    if (screenGone || picture !== from) return;
    if (!timeline.live) {
      if (playback.usesLive) from.setInUse(true);
      return;
    }
    if (!held) {
      pauseBack();
      return;
    }
    nowUs = Math.max(serverNow(), held.ptsUs);
    scale.moveTo(held.ptsUs);
    playback.hold(held.ptsUs, coverage.earliestUs);
    // Before the oldest footage it isn't kept, and the live view goes on behind the words.
    if (playback.view.heldUs === null && playback.usesLive) from.setInUse(true);
  }
  // Its 4K pixels go as soon as something else is on the screen.
  const heldUs = $derived(pv.heldUs);
  $effect(() => {
    const from = picture;
    if (heldUs !== null) return () => from?.letGo();
  });
  // Its live view has gone (the camera was turned off, say).
  $effect(() => { if (pv.heldUs !== null && !report.pictured) untrack(() => playback.letGo()); });
  function goToOldest() {
    const oldest = pv.oldestUs;
    if (oldest === null) return;
    scale.moveTo(oldest);
    playback.release(oldest, oldest);
  }

  // Opened at a time (`t` in the address: a switch from another camera away from live, or a link) and at no event:
  // once the camera's recordings are known, the timeline goes there and its picture is asked for, playing when the
  // screen switched from was playing. A camera with nothing recorded stays live. `t` stays in the address while the
  // picture is still where it put it, so a reload reopens there; it goes (replaced, not pushed) as soon as the person
  // plays, seeks, steps or goes live, and at once when the screen opens playing or live. The screen stays up while
  // the address names this camera, so it follows the address: a new `t` (a link, Back or Forward) goes there the same
  // way (dropping the event selected, or one still being looked up), and an entry with no `t` after one with it, or
  // after one with the event on screen, goes live.
  const timeAsked = (route: Route): number | undefined =>
    embedded || route.screen !== 'camera' || route.id !== cameraId || route.query.ev !== undefined ? undefined : route.query.t;
  /** The `t` the screen last saw in the address. */
  let addressT: number | undefined = untrack(() => timeAsked(currentRoute()));
  /** The event it last had. */
  let addressEv: string | null = untrack(() => eventInRoute(currentRoute(), cameraId));
  let openAt = $state<number | null>(addressT ?? null);
  let pin: TimePin | null = null;
  /** The time of a seek the screen made on its own (recovery after signing in again), until it lands. */
  let ownSeekUs: number | null = null;
  function dropTime() {
    pin = null;
    addressT = undefined;
    const route = currentRoute();
    if (route.screen !== 'camera' || route.id !== cameraId || route.query.t === undefined) return;
    const { t: _, ...query } = route.query;
    replace(formatRoute({ ...route, query }));
  }
  $effect(() => {
    if (embedded) return;
    return subscribeRoute((route) => {
      if (route.screen !== 'camera' || route.id !== cameraId) return;
      const t = timeAsked(route), ev = eventInRoute(route, cameraId);
      // Back to an entry without the event on screen. When the screen itself let the event go, none is selected.
      const left = ev === null && addressEv !== null && addressEv === selectedEventId;
      addressEv = ev;
      if (ev !== null) {
        addressT = undefined;
        return;
      }
      if (t === addressT && !left) return;
      addressT = t;
      pin = null;
      if (t !== undefined || left) {
        // The time takes over from the event selected and from one still being looked up, so the event writer has
        // nothing to put back beside it.
        selectedEvent = null;
        savePick = null;
        eventsList?.cancelPendingStep();
        routeLookup?.want(null);
        routeFound = null;
      }
      if (t !== undefined) {
        openAt = t;
        return;
      }
      openAt = null;
      if (!timeline.live) backToLive();
    });
  });
  $effect(() => {
    if (openAt === null || !panelAvailable || !footageKnown) return;
    const at = openAt;
    openAt = null;
    untrack(() => {
      const play = takeHandover(cameraId, at);
      if (recording.kind === 'none') {
        playback.nothingToOpen();
        dropTime();
        return;
      }
      nowUs = serverNow();
      scale.endVisit();
      scale.moveTo(at);
      if (play) {
        playback.playFrom(at, coverage.earliestUs);
        dropTime();
      } else {
        playback.release(at, coverage.earliestUs);
        pin = { timeUs: at, landed: undefined };
      }
    });
  });
  $effect(() => {
    const view = { kind: pv.kind, seekUs: pv.seekUs, pictureUs: pv.pictureUs, live: timelineLive };
    untrack(() => {
      const own = ownSeekUs;
      // The screen's own seek is over once nothing is being sought.
      if (view.seekUs === null) ownSeekUs = null;
      if (pin === null) return;
      const next = followPin(pin, view, own);
      if (next === null) dropTime();
      else pin = next;
    });
  });

  // The document's title names the camera; the app's own title comes back when the screen goes (unless the next
  // camera's screen has already put its own).
  const title = $derived(name ? `${name} · Spywake` : 'Camera · Spywake');
  $effect(() => {
    if (embedded) return;
    const mine = title;
    document.title = mine;
    return () => { if (document.title === mine) document.title = APP_TITLE; };
  });

  // On arrival, focus goes to the screen's main element, as the frame's own fallback after the sheet does (not into
  // the overlay, which would then never fade): Tab goes next to back, and a screen reader starts at the camera's name.
  onMount(() => {
    if (embedded || document.activeElement?.closest('[role="dialog"]')) return;
    const main = root.closest<HTMLElement>('main[data-screen]') ?? root;
    if (!main.hasAttribute('tabindex')) main.tabIndex = -1;
    main.focus({ preventScroll: true });
  });
</script>

<svelte:document onkeydown={onKeydown} onfocusin={onFocusIn} onfocusout={() => { idle.look(); bar.look(); }} />

<!-- What each picture's tools are: the same in the bar and in the overlay's row. -->
{#snippet tools(place: 'bar' | 'row' | 'phone', gear?: Snippet)}
  <CameraTools
    {place}
    {gear}
    shown={overlay.shown}
    sound={soundTool}
    onsound={toggleSound}
    soundKey={!embedded}
    levels={soundLevels}
    onlevels={(from) => soundMenuRef?.openMenu(from)}
    talk={talkTool}
    ontalk={() => talkRef?.press()}
    area={areaOffered && place !== 'phone' ? areaOn : null}
    onarea={toggleArea}
    performance={hasFigures ? figuresOn : null}
    performanceOff={!timelineLive}
    fullScreen={!embedded}
    timeline={panelAvailable && !embedded ? panelUp : null}
    events={eventsColumn ? eventsUp : null}
    onperformance={toggleFigures}
    ontimeline={onTimelineButton}
    onevents={() => eventsControl(!eventsUp)}
    boxes={place !== 'phone' && hasBoxesMenu ? { on: boxesOn, open: boxesMenuRef?.isOpen() ?? false, title: boxesTitle } : null}
    onboxes={(from) => boxesMenuRef?.openMenu(from)}
    bind:timelineButton
    bind:eventsButton
  />
{/snippet}

<!-- The stream on screen and the state (Live, or Recorded and the time). -->
{#snippet streamOn()}
  {#if !phonePortrait && streamChip && screen.kind !== 'missing'}
    <StreamChip
      stream={streamChip}
      note={liveNote}
      name={name ?? ''}
      mainSize={cameraHealth?.streams.main.probe}
      subSize={cameraHealth?.streams.sub?.probe ?? undefined}
      shown={overlay.shown}
      onaction={onNoteAction}
      onfocusaway={focusScreen}
    />
  {/if}
{/snippet}
{#snippet stateOn()}
  {#if chip.text}
    <span class="chip tone-{chip.tone}" class:pulse={chip.pulse} data-state-chip>{#if badge === 'icon'}<svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.live} /></svg>{:else}<span class="dot" aria-hidden="true"></span>{/if}{#if chip.recorded}{#if badge === 'words'}<span class="recorded-word" aria-hidden="true">Recorded</span>{/if}<span class="words" aria-hidden="true">{#if chip.recorded.day}<span class="recorded-day">{badge === 'words' && chip.recorded.day === 'Yesterday' ? 'yesterday' : chip.recorded.day}{' '}</span>{/if}<span data-ticks>{chip.recorded.time}</span></span><span class="visually-hidden" data-ticks>{chip.recorded.spoken}</span>{:else}<span class="words" class:visually-hidden={badge === 'icon'}>{chip.text}</span>{/if}</span>
  {/if}
{/snippet}
{#snippet streamState()}
  {@render streamOn()}
  {@render stateOn()}
{/snippet}
{#snippet boxesNote()}
  {#if boxChip}
    <span class="chip boxes-chip" title={boxChip.title} data-boxes-chip={boxChip.kind}>{boxChip.text}</span>
  {/if}
{/snippet}

<div
  class="camera-screen"
  bind:this={root}
  data-bar={hasBar ? 'true' : 'false'}
  data-camera-screen
  data-camera={cameraId}
  data-state={screen.kind}
  data-live={live ? 'true' : 'false'}
  data-stream={report.stream ?? ''}
  data-overlay={overlay.shown ? 'shown' : 'hidden'}
  data-layout={layout}
  data-phone-portrait={phonePortrait ? 'true' : 'false'}
  data-panel={panelAvailable ? phase : 'down'}
  data-events-panel={eventsColumn ? columnPhase : 'none'}
  data-has-events={eventsMounted ? 'true' : 'false'}
  data-events-drawer={eventsDrawer ? (drawerOpen ? 'open' : 'closed') : 'off'}
  data-selected-event={selectedEventId ?? ''}
  data-dock-arrangement={arrangement}
  data-dock-shown={dockShown ? 'shown' : 'hidden'}
  data-timeline={timelineLive ? 'live' : 'recorded'}
  data-view-start-us={timeline.view.startUs}
  data-view-span-us={timeline.view.spanUs}
  data-visiting={visiting ? 'true' : 'false'}
  data-playhead-us={timeline.view.playheadUs}
  data-busy={busy ? 'true' : 'false'}
  data-playback={pv.kind}
  data-picture-us={shownPicture.timeUs ?? ''}
  data-picture-kind={shownPicture.kind}
  data-zoomed={pictureZoomed ? 'true' : 'false'}
  style:--play-bar-lift="{barLift}px"
>
  {#if hasBar}
    <CameraTitleBar shown={overlay.shown} motion={overlay.motion} {settingsHref} {plainMotion} onfit={followButtons}>
      {#snippet children(gear)}
        {#if chipsAt !== 'row'}<div class="bar-chips" class:short={chipsAt === 'short'} data-bar-chips>{@render streamState()}</div>{/if}
        {@render tools('bar', gear)}
      {/snippet}
    </CameraTitleBar>
    <!-- As wide as the chips ever are, with and without the word. -->
    <div class="chips-widest" aria-hidden="true" bind:this={chipsWidest}>
      {#each ['Recorded ', ''] as word (word)}
        <div class="bar-chips">
          <span class="chip either"><span>4K</span><span>Slow</span></span>
          <span class="chip"><span class="dot"></span>{#if word}<span>Recorded</span>{/if}<span class="either">{#each widestTimes as time (time)}<span>{time}</span>{/each}</span></span>
        </div>
      {/each}
    </div>
  {/if}
  <div
    class="stage"
    class:hand={handMoving}
    class:over-box={overBox && !handMoving}
    data-area={areaOn ? areaCursor : undefined}
    bind:this={stage}
    {@attach watchTaps}
  >
    {#if picture && streaming}
      {#key picture}
        <canvas
          class:shown={report.pictured && !recordedOn}
          class:pending={pv.kind === 'seeking' && pv.heldUs === null}
          class:dimmed={screen.dimmed || pv.kind === 'before-oldest' || pv.kind === 'failed'}
          aria-hidden="true"
          data-live-canvas
          {@attach attachPicture}
          style:left="{inArea.canvas.left}px"
          style:top="{inArea.canvas.top}px"
          style:width="{inArea.canvas.width}px"
          style:height="{inArea.canvas.height}px"
        ></canvas>
      {/key}
    {/if}
    {#if pv.lane !== null && signedIn && $recorder}
      {#key pv.lane}
        <canvas
          class:shown={recordedOn}
          class:pending={pv.kind === 'seeking'}
          class:dimmed={pv.kind === 'gap' || pv.kind === 'before-oldest' || pv.kind === 'failed'}
          aria-hidden="true"
          data-recorded-canvas
          {@attach attachRecorded}
          style:left="{inArea.canvas.left}px"
          style:top="{inArea.canvas.top}px"
          style:width="{inArea.canvas.width}px"
          style:height="{inArea.canvas.height}px"
        ></canvas>
      {/key}
    {/if}
    {#if gapStillShown}
      <GapStillPicture
        bitmap={gapStillShown.bitmap}
        pictureUs={gapStillShown.pictureUs}
        source={gapStillIsTimed ? 'timed' : 'preview'}
        chipTime={gapStillChipTime}
        text={$deviceSettings.showCameraText ? stillText : undefined}
        {textInsets}
        box={inArea.canvas}
        view={viewOf(zoom, inArea.part)}
        aspect={mainAspect(cameraHealth)}
      />
    {/if}

    {#if enhanced && enhancePart}
      <EnhancedPicture picture={enhanced} away={comparing} view={enhancePart} box={inArea.canvas} text={$deviceSettings.showCameraText ? stillText : undefined}
        frame={enhancedFrame} {textInsets} {ratio} />
    {/if}

    {#if selection}
      <div
        class="zoom-selection"
        aria-hidden="true"
        data-zoom-selection
        style:left="{fitted.left + selection.left}px"
        style:top="{fitted.top + selection.top}px"
        style:width="{selection.width}px"
        style:height="{selection.height}px"
      ></div>
    {/if}
    {#if areaOn}
      <AreaOverlay points={areaPoints} hint={areaSought === null} raised={layout === 'floating' && dockShown} place={areaPlace} corners={overlay.shown} touch={pointer === 'touch'} onchange={searchArea} />
    {/if}
    {#if pictureZoomed}
      <!-- At the picture's top right, under the overlay's row; it does not fade: a zoomed picture always says so. -->
      <div
        class="zoom-place"
        style:--zoom-box-top="{inArea.canvas.top}px"
        style:--zoom-under="{zoomLabelTop}px"
        style:--zoom-box-left="{inArea.canvas.left}px"
        style:--zoom-box-right="{Math.max(0, area.width - inArea.canvas.left - inArea.canvas.width)}px"
      >
        <!-- What Enhance does or says: at the picture's top left, where the timeline and the play bar never reach. -->
        <div class="enhance-note" data-enhance-note={enhanceView.kind}>
          <div class="note-words" role="status">
            {#if enhanceWords !== null}<span class={enhanced ? 'visually-hidden' : 'note-plate'}>{enhanceWords}</span>{/if}
          </div>
          {#if enhanced}
            <div class="enhance-chips">
              {#each ENHANCE_CHIPS as { chip, key } (chip)}
                {@const words = chip === 'save' ? ENHANCE.saveShown : comparing ? ENHANCE.showEnhanced : ENHANCE.showOriginal}
                <button type="button" class="zoom-chip {chip}" aria-label={words} title={embedded ? words : `${words} (${key})`} data-enhance-chip={chip}
                  onmousedown={(event) => event.preventDefault()} onclick={(event) => (chip === 'save' ? saveShown(event.currentTarget) : enhancer.compare())}>
                  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={chip === 'save' ? ICONS.save : ICONS.compare} /></svg>
                  <!-- Both words have their room, so nothing moves under the pointer. -->
                  {#if chip === 'compare'}<span class="level either"><span class:away={comparing}>{ENHANCE.label}</span><span class:away={!comparing}>{ENHANCE.originalLabel}</span></span>{/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>
        <!-- A click doesn't take the keyboard to it: Space still plays. -->
        {#if enhanceOffered}
          {@const working = enhanceView.kind === 'working' && enhanceView.sign}
          <button type="button" class="zoom-chip enhance" aria-label={ENHANCE.button} aria-pressed={enhancePressed} aria-busy={enhanceView.kind === 'working'}
            data-enhance-button onmousedown={(event) => event.preventDefault()} onclick={pressEnhance}>
            {#if working}<span class="turning" aria-hidden="true" data-enhance-working></span>{:else}<svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.enhance} /></svg>{/if}<span class="level">{ENHANCE.button}</span>
          </button>
        {/if}
        <button
          type="button"
          class="zoom-chip"
          aria-label="Reset zoom"
          title="Reset zoom (Esc)"
          data-zoom-reset
          onclick={resetZoom}
        ><span class="level">{levelLabel(zoom.level)}</span><span class="words">Reset</span></button>
      </div>
    {/if}
    <p class="visually-hidden" aria-live="polite" data-zoom-announcement>{announcement}</p>

    {#if screen.kind === 'missing'}
      <div class="message missing">
        {#if embedded}
          <!-- In the events browser's player: the browser owns the page's heading, and nothing here leaves it. -->
          <p class="headline" id="camera-name">{screen.headline}</p>
        {:else}
          <h1 id="camera-name">{screen.headline}</h1>
          <a class="home" href={back.href} onclick={onBackClick}>{back.label}</a>
        {/if}
      </div>
    {:else if !timelineLive && screen.kind !== 'signed-out'}
      <!-- Away from live the camera's live state says nothing of the footage: only playback's own words show. -->
      {#if message}
        <div class="message over-picture" class:quiet={message.kind === 'loading'} class:at-foot={gapStillShown !== null} data-playback-message={message.kind} data-still={gapStillShown ? 'shown' : undefined}>
          <!-- Over a still the chip says there is no video here, and the clock gives the time: the next footage alone. -->
          {#if !gapStillShown}<p class="headline">{message.headline}</p>{/if}
          {#if message.detail}<p class="detail">{message.detail}</p>{/if}
          {#if message.kind === 'before-oldest' && pv.oldestUs !== null}
            <button type="button" class="home action" data-go-oldest onclick={goToOldest}>Go to the oldest</button>
          {/if}
        </div>
      {/if}
    {:else if screen.kind !== 'live'}
      <div class="message" class:over-picture={screen.dimmed} class:quiet={screen.kind === 'opening' || screen.kind === 'loading' || screen.kind === 'signed-out'}>
        {#if screen.headline}<p class="headline" class:tone-bad={(screen.kind === 'health' || screen.kind === 'unplayable') && screen.tone === 'bad'}>{screen.headline}</p>{/if}
        {#if screen.detail}<p class="detail">{screen.detail}</p>{/if}
        {#if screen.note}<p class="note">{screen.note}</p>{/if}
      </div>
    {/if}

    <!-- Where there is nothing to play Go live stays, alone and always there: it is the way back. -->
    {#if barOn || (!timelineLive && !dockMounted && screen.kind !== 'signed-out' && screen.kind !== 'missing')}
      <PlayBar bind:this={playBar} bind:saveOpen={barSaveOpen} {saving} {snapshotBusy} onsnapshot={saveShown} onescape={cancelSelection}
        shown={barUp || !barOn} parts={barOffers} motion={overlay.motion} touch={pointer === 'touch'} clip={barOn ? barClip : null} ended={clipEnded} playheadUs={pv.playheadUs ?? timeline.view.playheadUs}
        {playing} rate={speed / NORMAL_RATE} {goLiveCount} onplay={onPlay} ongolive={backToLive} onscrub={scrubClip} onsettle={settleClip} />
    {/if}

    {#if figuresShown}
      {#key picture}
        <CameraReadout stats={() => picture?.readout().stats ?? null} lift={layout === 'floating' && dockShown ? dockHeight + 10 : barLift} />
      {/key}
    {/if}

    <header
      class="overlay"
      bind:this={overlayBar}
      class:hidden={!overlay.shown}
      data-motion={overlay.motion}
    >
      {#if !embedded}
      <a
        class="back"
        href={back.href}
        aria-label={back.label}
        title="{back.label} (Esc)"
        tabindex={overlay.shown ? undefined : -1}
        onclick={onBackClick}
      >
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      </a>
      {#if name}
        <CameraSwitcher
          bind:this={switcher}
          {cameraId}
          {name}
          shown={overlay.shown}
          compact={phonePortrait}
          lists={listsNow}
          onswitch={switchTo}
        />
      {/if}
      {/if}
      <!-- Under the bar over the picture they stand after the name, where the bar has no room for them. -->
      {#if hasBar}
        {#if chipsAt === 'row'}{@render streamState()}{/if}
        {@render boxesNote()}
      {/if}
      <span class="spacer"></span>
      <span class="text-size" aria-hidden="true" bind:this={rowText}></span>
      {#if !hasBar}
        {@render boxesNote()}
        <!-- Before the tools, so that none of them moves as the state's words change. An upright phone and the events player have the state last. -->
        {#if phonePortrait || embedded}
          {@render streamOn()}
          {@render tools(phonePortrait ? 'phone' : 'row')}
          {@render stateOn()}
        {:else}
          {@render streamState()}
          {@render tools('row')}
        {/if}
      {/if}
    </header>
    {#if hiddenMotionNote}
      <p class="linked-note" data-hidden-motion-note>{HIDDEN_MOTION_NOTE}</p>
    {/if}
    <!-- What the ⋯ menu's Stream opens; a phone held upright has no chip over its picture. -->
    {#if streamChip && screen.kind !== 'missing'}
      <StreamChip
        bind:this={streamChipRef}
        trigger="external"
        opensItself={phonePortrait}
        stream={streamChip}
        note={liveNote}
        name={name ?? ''}
        mainSize={cameraHealth?.streams.main.probe}
        subSize={cameraHealth?.streams.sub?.probe ?? undefined}
        {canSwitchSub}
        currentProfile={screenProfile}
        shown={overlay.shown}
        onaction={onNoteAction}
        onfocusaway={() => {
          if (drawerOpen) {
            focusInDrawer();
            return;
          }
          if (dock?.focusMoreOrFirst()) return;
          timelineButton?.focus({ preventScroll: true });
        }}
      />
    {/if}
    <!-- One menu for the button in the bar, in the row, and in a phone's ⋯. -->
    {#if hasBoxesMenu}
      <BoxesMenu
        bind:this={boxesMenuRef}
        trigger={phonePortrait ? 'external' : 'under'}
        fit={!upright}
        boxes={boxesHere}
        neededUs={report.boxesNeedUs}
        lineUs={report.lineNeedUs}
        capUs={report.boxesCapUs}
        onopenchange={boxesMenuToggled}
      />
    {/if}
    {#if hasSound}<SoundMenu bind:this={soundMenuRef} bind:offered={levelsOffered} {cameraId} on={$hearingOn} live={timelineLive} {ownVolume} onopenchange={() => idle.look()} />{/if}
  </div>
  {#if !embedded && signedIn}
    <CameraTalk
      bind:this={talkRef}
      bind:muted={soundMuted}
      {cameraId}
      offered={talkable}
      live={timelineLive}
      under={phonePortrait}
      lift={layout === 'floating' && dockShown ? dockHeight : barLift}
      sound={{ can: sound !== null && sound !== 'room' && sound.why === null, on: $hearingOn, set: hear }}
    />
  {/if}
  <!-- What Snapshot or Save clip did: above the dock (or the picture's lower edge while the panel is down). Not inside
       the dock, so it stays while a floating dock fades and its buttons work while the dock is away. Its words are
       read from the live region below, which is always there. -->
  <div class="toast-place" style:--sw-toast-lift={layout === 'floating' && dockShown ? `${dockHeight}px` : null}>
    {#if toast}
      {#key toast.id}
        <div class="toast" bind:this={toastElement} data-dock-toast={toast.kind}>
          <span class="toast-text">{toast.text}</span>
          {#if toast.action}
            <button type="button" class="toast-button" data-toast-action onclick={runToastAction}>{toast.action}</button>
          {/if}
          <button type="button" class="toast-button close" aria-label="Dismiss" data-toast-close onclick={dismissToast}>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.5 5.5l9 9M14.5 5.5l-9 9" /></svg>
          </button>
        </div>
      {/key}
    {/if}
  </div>
  <div class="toast-said" role="status" data-toast-said>{toastSaid}</div>
  <!-- The dock's region: under the picture, or floating over its lower edge; of no height while the panel is down. -->
  <div
    class="dock"
    class:faded={dockMounted && !dockShown}
    data-motion={overlay.motion}
    bind:this={dockElement}
    data-dock
  >
    <div class="dock-inner" inert={dockAway}>
    <div class="dock-width" bind:this={dockWidthLine} aria-hidden="true"></div>
    {#if dockMounted}
      <CameraDock
        bind:this={dock}
        {arrangement}
        bind:view={() => drawnView, (view) => scale.hand(view)}
        settled={timeline.view}
        {visiting}
        {ownSpanUs}
        onleavevisit={() => scale.endVisit()}
        bind:width={trackWidth}
        bind:busy={() => busy, (held) => { busy = held; if (held) scale.grab(); else scale.letGo(); }}
        live={timelineLive}
        {nowUs}
        {coverage}
        gestures={recording.kind !== 'none'}
        trackKeys={!embedded}
        {pointer}
        {timeZone}
        edgeChip={screen.chip ? { text: screen.chip, tone: screen.tone, pulse: screen.pulse } : null}
        {note}
        {playing}
        picture={cardPicture}
        keyPictureTimeUs={cardView.pictureUs}
        still={cardStill}
        onstill={onCardStill}
        clockUs={stillClockUs}
        events={trackEventList}
        {selectedEventId}
        plainMotion={shownMotion}
        {goLiveCount}
        earliestUs={coverage.earliestUs}
        {speed}
        {speedInMore}
        {saving}
        {snapshotBusy}
        {canSnapshot}
        clock={screenClock}
        onjump={onJump}
        onstep={embedded ? undefined : stepEvent}
        onpickday={onPickDay}
        onspeed={onSpeed}
        onsnapshot={snapshotInMore ? undefined : saveShown}
        onescape={cancelSelection}
        onplay={onPlay}
        onscrubchange={onScrubChange}
        oncommit={(timeUs, detail) => release({ kind: 'commit', timeUs }, detail?.tap)}
        onlive={(detail) => release({ kind: 'live' }, detail?.tap)}
        oncancel={() => scale.cancel()}
        ongolive={backToLive}
        onzoom={zoomTo}
        onnote={onNote}
        onpick={pickMark}
        oncluster={onClusterTap}
        {phonePortrait}
        dockAtBottom={layout === 'side' || !eventsMounted}
        moreItems={more}
      />
    {/if}
    </div>
  </div>
  <!-- The events region: 360 px column on desktop, list under the dock on phone portrait, drawer handle
       when space under the dock holds fewer than two full rows, none without analysis or in phone landscape. -->
  <div
    class="events"
    bind:this={eventsElement}
    data-events
    aria-hidden={!eventsMounted ? 'true' : undefined}
    inert={eventsAway || drawerOpen}
  >
    {#if eventsMounted && eventsDrawer}
      <button
        type="button"
        class="drawer-handle"
        bind:this={drawerHandle}
        aria-expanded={drawerOpen}
        aria-controls="camera-events-drawer"
        data-events-drawer-handle
        onclick={openDrawer}
      >
        <span class="drawer-grabber" aria-hidden="true"></span>
        <span class="drawer-label">{drawerHandleText}</span>
      </button>
    {:else if eventsMounted}
      {@render eventRows()}
    {/if}
  </div>

  {#if eventsMounted && eventsDrawer}
    <!-- Keep the closed list laid out so its rows reflow and can be measured on resize. -->
    <div class="drawer-layer" class:drawer-closed={!drawerOpen} inert={!drawerOpen} {@attach drawerOpen ? onDrawerLayer : undefined} data-events-drawer-layer>
      {#if drawerOpen}
        <div
          class="drawer-scrim"
          role="presentation"
          data-events-drawer-scrim
          onpointerdown={(event) => { event.preventDefault(); event.stopPropagation(); closeDrawer(); }}
        ></div>
      {/if}
      <div
        class="drawer-panel"
        class:dragging={drawerDragging}
        id="camera-events-drawer"
        bind:this={drawerPanel}
        role="dialog"
        aria-modal={drawerOpen ? 'true' : undefined}
        aria-label="Events"
        tabindex="-1"
        onkeydown={onDrawerKeydown}
        data-events-drawer-panel
        style:transform={drawerDragY > 0 ? `translateY(${drawerDragY}px)` : undefined}
      >
        <button
          type="button"
          class="drawer-handle open-handle"
          bind:this={drawerCloseHandle}
          aria-label="Close events drawer"
          aria-expanded="true"
          data-events-drawer-close-handle
          onpointerdown={onDrawerHandleDown}
          onpointermove={onDrawerHandleMove}
          onpointerup={onDrawerHandleUp}
          onpointercancel={onDrawerHandleCancel}
          onlostpointercapture={onDrawerHandleCancel}
          onclick={(event) => { if (event.detail === 0) closeDrawer(); }}
        >
          <span class="drawer-grabber" aria-hidden="true"></span>
          <span class="drawer-label">{drawerHandleText}</span>
        </button>
        {@render eventRows()}
      </div>
    </div>
  {/if}
</div>

{#if clipToSend}
  <SendLinkSheet source={clipToSend} onclose={() => { clipToSend = null; }} />
{/if}

<!-- The camera's events: under the dock, beside the picture, or in the drawer, where they are at rest until it opens. -->
{#snippet eventRows()}
  {@const active = !eventsDrawer || drawerOpen}
  <CameraEventsList
    {...listSnapshot}
    area={areaSought !== null ? { of: areaSought, end: endArea, zoneHref: areaZoneHref, dayEnd: otherMovement } : null}
    cameraName={name ?? ''}
    {selectedEventId}
    compact={layout === 'stacked'}
    {phonePortrait}
    {allEventsHref}
    {active}
    {cameraEvents}
    detection={cameraHealth ? detectionBanner(new Map([[cameraId, cameraHealth]]), [{ id: cameraId, name: name ?? '' }]) : null}
    visible={visible && active}
    serverNowUs={serverNow}
    clock={screenClock}
    {timeZone}
    thumbs={active ? thumbnailsFor($sessionEvents, session.client.origin) : null}
    onpick={(row) => { closeDrawer(); pickRow(row); }}
    saves={(row) => !!ability && recording.kind !== 'none' && whyNot(rowEvent(row)) === null}
    onsave={(row) => saveTheEvent({ event: rowEvent(row), kind: 'row', ids: row.members.map((member) => member.id) })}
    onsend={sends ? (row) => sendLink(rowEvent(row), row.startUs) : undefined}
    onfailed={(text) => showToast('share-failed', text, startingControl())}
    ontoggleclass={(cls) => eventsList?.toggleClass(cls)}
    onclearclasses={() => eventsList?.clearClasses()}
    onloadmore={() => eventsList?.loadMore()}
    onretry={() => retryListHistory?.()}
    onscrolledchange={(scrolled) => eventsList?.setScrolledDown(scrolled)}
    onrevealnew={() => eventsList?.revealNewEvents()}
    onmeasuretwo={(height, widthPx) => { measuredTwoRows = height === null ? null : { heightPx: height, widthPx }; }}
  />
{/snippet}

{#snippet otherMovement(day: LocalDayKey)}
  <OtherMovement state={movement.get(day) ?? MOVEMENT_CLOSED} motion={motionElsewhere} {day} nowUs={secondUs} {timeZone} ontoggle={() => areaMovement.toggle(day)} onretry={() => areaMovement.retry(day)} onpick={playMovement} />
{/snippet}

<!-- The preview card's picture: the key picture nearest the dragged playhead (the sub stream's, else the main stream's),
     a gap's still, or a line when it has none. -->
{#snippet cardPicture(slot: CardPicture)}
  {@const still = slot.stillUs !== undefined}
  {@const wide = (mainAspect(cameraHealth) ?? ASPECT) / ASPECT}
  <div class="card-picture" style:--card-w="{Math.min(1, wide) * 100}%" style:--card-h="{Math.min(1, 1 / wide) * 100}%" data-card-picture={cardView.noPicture ? 'none' : cardView.pictureUs === null ? 'empty' : 'picture'}>
    {#if cardView.lane !== null && signedIn && $recorder}
      {#key cardView.lane}
        <canvas class="card-canvas" class:shown={!still && cardView.pictureUs !== null && !cardView.noPicture} aria-hidden="true" {@attach attachCard}></canvas>
      {/key}
    {/if}
    {#if cardView.noPicture && !still && !slot.icon}<span class="card-none">No picture here</span>{/if}
    <!-- Over a gap: the stored still, kept in place for the card's life so a drag makes and removes nothing. -->
    {#if stills}
      <div class="card-still" class:shown={still && slot.stillUs !== null && cardStillView.pictureUs === slot.stillUs} data-card-still={slot.stillUs ?? ''}>
        <StillCanvas bitmap={still && slot.stillUs !== null && cardStillView.pictureUs === slot.stillUs ? cardStillView.bitmap : null}
          aspect={mainAspect(cameraHealth)} />
      </div>
    {/if}
  </div>
{/snippet}

<style>
  /*
   * The layouts (camera-panel.ts, PanelLayout). side: the picture above the dock, the events column on the right.
   * stacked: the picture, the dock, the events list. floating: the picture everywhere and the dock over its lower
   * edge. The dock and the events region have no size while they are down. Nothing here clips the dock: the preview
   * card draws above it, over the picture.
   */
  .camera-screen {
    /* The overlay's row of buttons over the picture: where it starts, and how tall it is. */
    --row-top: max(10px, env(safe-area-inset-top));
    --row-h: var(--sw-hit-pointer);
    /* Where it ends, as measured, a second line included: the chips over the picture hang from here. */
    --row-bottom: var(--camera-row-bottom, calc(var(--row-top) + var(--row-h)));
    position: relative;
    flex: 1;
    min-height: 0;
    width: 100%;
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    grid-template-rows: minmax(0, 1fr) auto;
    grid-template-areas: "stage events" "dock events";
    background: var(--sw-video);
    color: var(--sw-text);
    text-align: left;
  }

  /* Under the bar, the Mac app's sizes. */
  .camera-screen[data-bar="true"] {
    --row-top: calc(var(--camera-bar-h, calc(var(--sw-bar) + env(safe-area-inset-top))) + var(--sw-2));
    --row-h: 44px;
  }

  .camera-screen[data-layout="stacked"] {
    grid-template-columns: minmax(0, 1fr);
    /* The talk bar's own row, of no height without it: under the picture on a phone held upright. */
    grid-template-rows: minmax(0, 1fr) auto auto auto;
    grid-template-areas: "stage" "talk" "dock" "events";
  }

  .camera-screen[data-layout="floating"] {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr);
    grid-template-areas: "stage";
  }

  /* The picture area. Its own box is what the picture is fitted into. */
  .stage {
    grid-area: stage;
    position: relative;
    min-height: 0;
    overflow: hidden;
    background: var(--sw-video);
  }
  /* An outline is drawn here, or changed. */
  .stage[data-area] {
    cursor: crosshair;
  }

  .stage[data-area='corner'] {
    cursor: grab;
  }

  .stage[data-area='inside'] {
    cursor: move;
  }

  /* A box under the pointer opens its event when pressed. */
  .stage.over-box {
    cursor: pointer;
  }

  /* Above the overlay, so the preview card draws over the picture and its overlay. */
  .dock {
    grid-area: dock;
    position: relative;
    z-index: 3;
    min-width: 0;
  }

  .dock-width {
    height: 0;
  }

  /* Where the toast stands: the top of the dock's row, so the toast is above the dock, or the picture's lower edge
     while the panel is down; floating, the picture's lower edge lifted by the dock while it is shown. Of no height. */
  .toast-place {
    grid-area: dock;
    align-self: start;
    position: relative;
    z-index: 4;
    height: 0;
    min-width: 0;
  }

  /* Over the picture still, with the talk bar under it. */
  .camera-screen[data-layout="stacked"] .toast-place {
    grid-area: talk;
  }

  .camera-screen[data-layout="floating"] .toast-place {
    grid-area: stage;
    align-self: end;
    margin: 0 max(12px, env(safe-area-inset-right)) calc(max(10px, env(safe-area-inset-bottom)) + var(--sw-toast-lift, 0px)) max(12px, env(safe-area-inset-left));
  }

  /* Above the talk bar where that is over the picture: it would cover the button. */
  .camera-screen:not([data-phone-portrait='true']):has(> :global([data-talk-bar])) {
    --talk-bar-lift: 126px;
  }

  .toast-said {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  /* What Snapshot or Save clip did: above the dock, over the picture. */
  .toast {
    position: absolute;
    bottom: calc(10px + var(--play-bar-lift) + var(--talk-bar-lift, 0px));
    left: 50%;
    transform: translateX(-50%);
    z-index: 25;
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    width: max-content;
    max-width: min(560px, calc(100% - 24px));
    padding: 6px 6px 6px 12px;
    border-radius: var(--sw-r-card);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    border: 1px solid var(--sw-hairline);
    box-shadow: var(--sw-shadow-panel);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    animation: toast-in var(--sw-t-reveal) var(--sw-ease-out);
  }

  @keyframes toast-in {
    from { opacity: 0; translate: 0 4px; }
  }

  .toast-text {
    min-width: 0;
  }

  .toast-button {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .toast-button.close {
    padding: 0;
    background: transparent;
    color: var(--sw-text-2);
  }

  @media (pointer: coarse) {
    .toast-button {
      min-height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }
  }

  .camera-screen[data-layout="floating"] .dock {
    grid-area: stage;
    align-self: end;
    margin: 0 max(12px, env(safe-area-inset-right)) max(10px, env(safe-area-inset-bottom)) max(12px, env(safe-area-inset-left));
    opacity: 1;
    transition: opacity var(--sw-t-reveal) var(--sw-ease-out);
  }

  .camera-screen[data-layout="floating"] .dock.faded {
    opacity: 0;
    pointer-events: none;
  }

  .dock[data-motion="none"] {
    transition: none;
  }

  .events {
    grid-area: events;
    width: 0;
    height: 0;
  }

  .camera-screen[data-layout="side"][data-has-events="true"] {
    grid-template-columns: minmax(0, 1fr) var(--sw-events-column);
  }

  .camera-screen[data-layout="side"][data-has-events="true"] .events {
    width: 100%;
    height: auto;
    min-height: 0;
    box-sizing: border-box;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    border-left: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
  }

  /* The bar spans the window: the events start under it. */
  .camera-screen[data-bar="true"][data-layout="side"][data-has-events="true"] .events {
    padding-top: calc(var(--sw-bar) + env(safe-area-inset-top));
  }

  .camera-screen[data-layout="stacked"][data-has-events="true"] {
    grid-template-rows: auto auto auto minmax(0, 1fr);
  }

  .camera-screen[data-layout="stacked"][data-has-events="true"] .stage {
    aspect-ratio: 16 / 9;
  }

  .camera-screen[data-layout="stacked"][data-has-events="true"] .events {
    width: auto;
    height: auto;
    min-height: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--sw-hairline);
  }

  /* Phone portrait alternative: picture centres in the space above the dock, drawer handle sits under the dock. */
  .camera-screen[data-layout="stacked"][data-has-events="true"]:not([data-events-drawer="off"]) {
    grid-template-rows: minmax(0, 1fr) auto auto auto;
  }

  .camera-screen[data-layout="stacked"][data-has-events="true"]:not([data-events-drawer="off"]) .stage {
    aspect-ratio: auto;
  }

  .drawer-handle {
    position: relative;
    flex: none;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    min-height: calc(52px + env(safe-area-inset-bottom));
    padding: 12px max(var(--sw-5), env(safe-area-inset-right)) env(safe-area-inset-bottom) max(var(--sw-5), env(safe-area-inset-left));
    border: 0;
    background: var(--sw-chrome);
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    touch-action: manipulation;
  }

  .drawer-handle.open-handle {
    min-height: 44px;
    padding: 12px var(--sw-5) 6px;
    touch-action: none;
  }

  .drawer-handle:is(:hover, :focus-visible) {
    background: var(--sw-control);
  }

  .drawer-grabber {
    position: absolute;
    top: 6px;
    left: 50%;
    width: 36px;
    height: 4px;
    margin-left: -18px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-hairline-strong);
  }

  .drawer-layer {
    position: absolute;
    inset: 0;
    z-index: 35;
  }

  .drawer-layer.drawer-closed {
    visibility: hidden;
  }

  .drawer-scrim {
    position: absolute;
    inset: 0;
    background: rgba(0, 0, 0, 0.5);
  }

  .drawer-panel {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 64%;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-radius: var(--sw-r-sheet) var(--sw-r-sheet) 0 0;
    background: var(--sw-chrome);
    border-top: 1px solid var(--sw-hairline);
    box-shadow: var(--sw-shadow-panel);
  }

  .drawer-layer:not(.drawer-closed) .drawer-panel:not(.dragging) {
    animation: drawer-up var(--sw-t-panel-in) var(--sw-ease-out);
  }

  @keyframes drawer-up {
    from { transform: translateY(100%); }
  }

  .camera-screen[data-layout="floating"] .events {
    display: none;
  }

  /* The picture's own gestures: no page scroll or zoom starts on it, and a drag selects no text. */
  .stage {
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
  }

  .stage.hand {
    cursor: grabbing;
  }

  /* The zoom's level and Reset, at the picture's top right under the overlay's row of controls. */
  /* Above the overlay, whose scrim reaches down past its row of controls over the chip; under the dock (3, later). */
  .zoom-place {
    position: absolute;
    z-index: 3;
    /* Never on the camera's text, which stays where it is. */
    top: max(var(--zoom-under), calc(var(--zoom-box-top) + var(--sw-4)), calc(var(--row-bottom) + var(--sw-4)));
    left: max(calc(var(--zoom-box-left) + var(--sw-4)), max(var(--sw-5), env(safe-area-inset-left)));
    right: max(calc(var(--zoom-box-right) + var(--sw-4)), max(var(--sw-5), env(safe-area-inset-right)));
    display: flex;
    align-items: flex-start;
    gap: var(--sw-4);
    /* The picture between them keeps its own presses. */
    pointer-events: none;
  }

  .enhance-note {
    flex: 1 1 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
  }

  .note-words {
    max-width: 100%;
  }

  .enhance-chips {
    display: flex;
    gap: var(--sw-4);
  }

  .either {
    display: grid;
    text-align: left;
  }

  .either > span {
    grid-area: 1 / 1;
  }

  .either > .away {
    visibility: hidden;
  }

  /* As tall as the chips on the same line. */
  .note-plate {
    box-sizing: border-box;
    display: flex;
    align-items: center;
    min-height: var(--sw-hit-pointer);
    max-width: min(100%, 340px);
    padding: 4px var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: 14px;
    background: var(--sw-glass);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    color: var(--sw-text);
    font-size: var(--sw-size-chip);
    line-height: 1.35;
  }

  .zoom-chip.enhance[aria-pressed="true"] {
    color: var(--sw-accent);
  }

  .zoom-chip .ic {
    width: 16px;
    height: 16px;
  }

  .turning {
    box-sizing: border-box;
    width: 14px;
    height: 14px;
    margin: 1px;
    border: 2px solid currentColor;
    border-right-color: transparent;
    border-radius: 50%;
    animation: turning 0.8s linear infinite;
  }

  @keyframes turning {
    to { transform: rotate(1turn); }
  }

  .zoom-chip {
    position: relative;
    flex: none;
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-chip);
    font-weight: 700;
    cursor: pointer;
  }

  .zoom-chip .level {
    font-variant-numeric: tabular-nums;
  }

  .zoom-chip .words {
    color: var(--sw-text-2);
  }

  .zoom-chip:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  /* Hidden until its first picture: before that a new canvas is opaque black. Never a target of its own. */
  canvas {
    position: absolute;
    display: block;
    opacity: 0;
    pointer-events: none;
    /* Between a new size here and the picture drawn at it, the old one covers the box unstretched. */
    object-fit: cover;
  }

  canvas.shown {
    opacity: 1;
  }

  /* A seek pending: the picture on screen stays, a little dimmed. */
  canvas.pending {
    filter: var(--sw-picture-pending);
  }

  canvas.dimmed {
    filter: var(--sw-picture-dimmed);
  }

  /* The card's picture fills its slot (the card keeps its own size whatever is in it). */
  .card-picture {
    position: relative;
    overflow: hidden;
  }

  /* The card's room is 16:9; a camera of other proportions is whole in the middle of it. */
  canvas.card-canvas {
    inset: 0;
    margin: auto;
    width: var(--card-w);
    height: var(--card-h);
  }

  .card-still {
    position: absolute;
    inset: 0;
    visibility: hidden;
  }

  .card-still.shown {
    visibility: visible;
  }

  .card-none {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0 var(--sw-3);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
    text-align: center;
  }

  /* The state in words, centred over black or over the dimmed last picture. */
  .message {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3);
    padding: var(--sw-9) max(var(--sw-6), env(safe-area-inset-right)) var(--sw-6) max(var(--sw-6), env(safe-area-inset-left));
    text-align: center;
    pointer-events: none;
  }

  .message p,
  .message h1 {
    margin: 0;
    max-width: 36em;
    overflow-wrap: anywhere;
  }

  .headline,
  .message h1 {
    font-size: var(--sw-size-title);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .headline.tone-bad { color: var(--sw-bad); }

  .detail {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  .note {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  /* Before the first picture: the name and a quiet "Connecting…". */
  .message.quiet .detail {
    color: var(--sw-text-3);
  }

  .message.over-picture > * {
    text-shadow: var(--sw-overlay-text-shadow);
  }

  /* Over a still the words go to the picture's foot, so the still is seen. */
  .message.at-foot {
    justify-content: flex-end;
    padding-bottom: max(var(--sw-9), calc(var(--play-bar-lift) + var(--sw-4)));
  }

  .message.missing {
    pointer-events: auto;
    gap: var(--sw-6);
  }

  .home {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-6);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  /* A button in a message over the picture (Go to the oldest): the message itself takes no pointer. */
  .home.action {
    border: 0;
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    pointer-events: auto;
  }

  /* The overlay along the top: on a gradient over the picture, clear of the notch and rounded corners. */
  .overlay {
    --safe-top: env(safe-area-inset-top, 0px);
    --safe-right: env(safe-area-inset-right, 0px);
    --safe-bottom: env(safe-area-inset-bottom, 0px);
    --safe-left: env(safe-area-inset-left, 0px);
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    z-index: 2;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    padding: var(--row-top) max(var(--sw-5), env(safe-area-inset-right)) 28px max(var(--sw-5), env(safe-area-inset-left));
    background: var(--sw-overlay-scrim);
    opacity: 1;
    transition: opacity var(--sw-t-reveal) var(--sw-ease-out);
  }

  .overlay.hidden {
    opacity: 0;
  }

  /* Under the bar: deeper, for the bar's words over a bright picture; and between its controls a press is the picture's. */
  .camera-screen[data-bar="true"] .overlay {
    background: linear-gradient(rgba(11, 12, 14, 0.75), transparent);
    pointer-events: none;
  }

  /* Global: the camera's name and the stream chip are components of their own, which a scoped selector misses. */
  .camera-screen[data-bar="true"] .overlay > :global(:not(.spacer)) {
    pointer-events: auto;
  }

  .camera-screen .overlay.hidden,
  .camera-screen .overlay.hidden > :global(:not(.spacer)) {
    pointer-events: none;
  }

  /* What the row gives up when it is short of room, as measured (`ROW_STEPS`); its tools are CameraTools's. */
  .camera-screen :global(.overlay[data-fit~='recorded'] .recorded-word),
  .camera-screen :global(.overlay[data-fit~='recorded-day'] .recorded-day),
  .camera-screen :global(.overlay[data-fit~='boxes-state'] .boxes-chip),
  .camera-screen :global(.overlay[data-fit~='stream'] [data-stream-chip]) {
    display: none;
  }

  /* "Yesterday" where the row has no room for the word before it. */
  .camera-screen :global(.overlay[data-fit~='recorded'] .recorded-day) {
    text-transform: capitalize;
  }

  /* The last step, under the bar: the state on a line of its own, so neither it nor the camera's name is cut off. */
  .overlay:global([data-fit~='lines']) {
    flex-wrap: wrap;
    row-gap: 0;
  }

  .overlay:global([data-fit~='lines']) .spacer {
    display: none;
  }

  .overlay:global([data-fit~='lines']) [data-state-chip] {
    margin-top: var(--sw-4);
  }

  .overlay:global([data-fit~='lines']) > :global(#camera-name) {
    max-width: calc(100% - var(--row-h) - var(--sw-4));
  }

  /* As wide as four digits of the row's text: what a text size changed on its own changes. */
  .text-size {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
  }

  .text-size::before {
    content: '0000';
  }

  /* Under the overlay's row, over the picture: why the list does not show the event the link opened. */
  .linked-note {
    position: absolute;
    top: calc(var(--row-bottom) + var(--sw-4));
    left: 50%;
    z-index: 2;
    max-width: calc(100% - 2 * var(--sw-5));
    margin: 0;
    padding: var(--sw-2) var(--sw-4);
    transform: translateX(-50%);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    text-align: center;
  }

  .overlay[data-motion="none"] {
    transition: none;
  }

  .ic {
    width: 20px;
    height: 20px;
    flex: none;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .back {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--row-h);
    height: var(--row-h);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  :is(.back, .home, .toast-button):is(:hover, :focus-visible),
  :is(.overlay, .bar-chips) :global(:is([data-boxes-button], [data-stream-chip]):focus-visible) {
    background: var(--sw-control-hover);
  }

  .spacer {
    flex: 1 1 0;
    min-width: 0;
  }

  /* The state and the stream, as the Mac app's: a word on a pill, a dot in the state's colour. */
  .chip,
  :is(.overlay, .bar-chips) :global([data-stream-chip]) {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    height: 30px;
    padding: 0 10px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    box-shadow: none;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    letter-spacing: normal;
    text-transform: none;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  /* In the bar over the picture, beside its tools. */
  .bar-chips {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
  }

  .bar-chips.short .recorded-word {
    display: none;
  }

  .bar-chips.short .recorded-day {
    text-transform: capitalize;
  }

  .chips-widest {
    position: absolute;
    top: 0;
    left: 0;
    visibility: hidden;
    pointer-events: none;
  }

  .chips-widest > .bar-chips {
    width: max-content;
  }

  /* The time is plain beside "Recorded", which has the colour. */
  .chip.tone-recorded .words:not(:nth-child(2)) {
    color: var(--sw-text);
  }

  .chip.boxes-chip {
    color: var(--sw-slow);
  }

  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
  }

  .tone-live { color: var(--sw-live); }
  .tone-slow { color: var(--sw-slow); }
  .tone-bad { color: var(--sw-bad); }
  .tone-off { color: var(--sw-text-3); }
  .tone-recorded { color: var(--sw-recorded); }

  .pulse .dot,
  .pulse .ic {
    animation: pulse 1.6s ease-in-out infinite;
  }

  @keyframes pulse {
    50% { opacity: 0.35; }
  }

  /* Touch: every control in the overlay is at least 44 px. */
  @media (pointer: coarse) {
    .camera-screen {
      --row-h: var(--sw-hit-touch);
    }

    .home {
      min-height: var(--sw-hit-touch);
    }

    /* The zoom chip is drawn at the pointer's size, as on a desktop, so it covers little of a zoomed picture; the finger
       still gets 44 px, from a margin that only takes presses. */
    .zoom-chip::before {
      content: '';
      position: absolute;
      inset: calc((var(--sw-hit-pointer) - var(--sw-hit-touch)) / 2) -1px;
    }
  }

  /* Phone portrait (width < 600 px and taller than wide): compact 1-row overlay, 32 px drawn controls 8 px from the
     picture's top, at most 48 px tall over the picture, keeping 44 px touch targets via transparent outer hit boxes. */
  .camera-screen[data-phone-portrait="true"] .overlay {
    gap: 2px;
    padding: calc(env(safe-area-inset-top) + 8px) calc(env(safe-area-inset-right) + 8px) 8px calc(env(safe-area-inset-left) + 8px);
  }

  .camera-screen[data-phone-portrait="true"] {
    --row-bottom: calc(env(safe-area-inset-top) + 44px);
  }

  /* No room beside the chips for a sentence: it goes under them. */
  .camera-screen[data-phone-portrait="true"] .zoom-place {
    flex-wrap: wrap;
    justify-content: flex-end;
  }

  .camera-screen[data-phone-portrait="true"] .enhance-note {
    order: 1;
    flex: 1 0 100%;
  }

  @media (pointer: coarse) {
    .camera-screen[data-phone-portrait="true"] .overlay {
      padding: calc(env(safe-area-inset-top) + 2px) calc(env(safe-area-inset-right) + 2px) 2px calc(env(safe-area-inset-left) + 2px);
    }

    /* Last in the row and no target of its own: as far from the picture's edge as back is drawn. */
    .camera-screen[data-phone-portrait="true"] [data-state-chip] {
      margin-right: 6px;
    }

    .camera-screen[data-phone-portrait="true"] .back {
      position: relative;
      background: transparent;
    }

    .camera-screen[data-phone-portrait="true"] .back::before {
      content: '';
      position: absolute;
      inset: 6px;
      border-radius: var(--sw-r-pill);
      background: var(--sw-glass-strong);
      pointer-events: none;
      transition: background var(--sw-t-micro) var(--sw-ease-out);
    }

    .camera-screen[data-phone-portrait="true"] .back:is(:hover, :focus-visible)::before {
      background: var(--sw-control-hover);
    }

    .camera-screen[data-phone-portrait="true"] .back .ic {
      position: relative;
      z-index: 1;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .overlay,
    .dock {
      transition: none;
    }

    .turning {
      animation: pulse 2s ease-in-out infinite;
    }

    .pulse .dot,
    .pulse .ic {
      animation: none;
    }
  }
</style>
