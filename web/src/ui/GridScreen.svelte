<script lang="ts">
  // The grid at `/`: one tile per camera in the catalog, placed absolutely from the grid model and placed again
  // whenever the grid area changes size or the catalog changes. Catalog and health come from the session's mirror.
  // While someone is signed in each tile shows its camera's live picture (`GridPictures`, one live view per tile).
  import { tick, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import { LiveClient } from '../lib/sw/live';
  import {
    arrange, awaitsPictures, cameraAddress, arrangeKeyAction, cameraForKey, drawnClock, gridEmpty, gridInset, gridKeyAction, gridSpace, nextTick, numberKeyFor,
    sameIds, topOffset,
  } from './grid-screen';
  import { DEFAULT_PICTURES, GAP, frameForCamera, layoutStorageKey, type FramePosition, type PictureFit, type SavedLayout, type Span } from './grid';
  import { gridWrites, parseGrid, readGridText, writeGrid, writeLayout, writePictures } from './grid-setting';
  import {
    changesPlacement, columnsChoices, draggedFrame, drawnLayout, dropOver, finishWorking, framed, frameOf, layoutChanged, moveTo,
    neighbour, pickerColumns, resetWorking, resultLine, shownOrder, spanOf, startWorking, withCols, withFrame, withShownOrder, withSpan,
    type TileArrange, type Working,
  } from './grid-arrange';
  import { arrangeMode, onArrangeButton } from './arrange-mode';
  import ArrangeBar from './ArrangeBar.svelte';
  import SpanPicker from './SpanPicker.svelte';
  import { currentLayout } from './layout';
  import { gridDrawn } from './grid-drawn';
  import { GridPictures, inGridArea, VIEW_THRESHOLDS, type TilePictureReadout } from './grid-pictures';
  import { isOld, OLD_AFTER_MS, savedPictures } from './saved-pictures';
  import { frameStream, frameWanted } from './settings/camera-frame';
  import { GridReadout, readoutInterval, readoutIntervals, readoutSwitch, type GridFigures } from './grid-readout';
  import { gridOpening, gridTools, gridTotals, gridVisibility, visibilityChanged, type ListedCamera } from './grid-tools';
  import { ICONS } from './grid-icons';
  import ActionMenu, { type MenuItem } from './ActionMenu.svelte';
  import { tileEntries, type TileEntry } from './tile-menu';
  import { sharePicture, sharesPictures } from './share-picture';
  import { saveBlob, snapshotFileName } from './camera-save';
  import { camerasSettingsShown, changeCameraState } from './settings-cameras';
  import { owner } from './owner';
  import GridStrip from './GridStrip.svelte';
  import GridTile from './GridTile.svelte';
  import { currentRoute, navigate, replace, subscribeRoute, type Route } from './router';
  import { scrollbarRoom } from './scrollbar-room';
  import { addressWithOverview, gridTimeInRoute, gridPlaybackTime, overviewAvailable, overviewInRoute, setGridTime } from './grid-overview';
  import { coveredGridStreams, GridArchive, gridArchiveStreams, gridPlaybackTiles, gridRecordingNeighbours, gridRecordingStarts, type GridCoverage, type GridStreamCoverage } from './grid-archive';
  import { GridSteps, stepCameras, steppedCamera, stepScope } from './grid-steps';
  import { playbackAllowed } from './box-press';
  import { recordingOf } from './camera-dock';
  import { healthArrived } from './session';
  import { pageVisible } from './page-visible';
  import { useSession } from './session-context';
  import { PATIENCE_MS, tileState, waitingTile, type TileState } from './tile-state';
  import { unplayableTile, unplayableWords } from './stream-note';
  import type { UnplayableStream } from '../lib/sw/live-engine';
  import { staleTileState, watchLink } from './link-status';
  import { classNames, liveActivity, recentMotionFor, type RecentMotion, sameActivities, type TileActivity } from './tile-activity';
  import { deviceSettings } from './device-settings';
  import { cameraTextConfig, TEXT_OVERLAYS, type TextConfig } from '../lib/sw/text-overlay-format';
  import { diagnosticsOn, testHook } from '../test-hooks';
  import { layerOpen, toggleFullScreen } from './keys';
  import { keepZoom } from './picture-zoom';
  import { leastShownIn, pictureAspect, pictureBox, shownPart } from './tile-picture';
  import { TileWheel } from './tile-wheel';
  import AllCamerasTimeline from './AllCamerasTimeline.svelte';
  import { cameraLists } from './camera-list';
  import { overviewRows as buildOverviewRows, overviewWithoutTiles, sameOverviewRows, type OverviewRow } from './timeline/overview-rows';

  // The window's title says which screen a browser's tab is on.
  const TITLE = 'Cameras · Spywake';
  $effect(() => {
    document.title = TITLE;
    return () => { if (document.title === TITLE) document.title = 'Spywake'; };
  });

  const session = useSession();
  const recorder = session.recorder;
  const catalog = session.catalog;
  const footage = session.footage;
  const grants = session.grants;
  const health = session.health;
  const talking = session.talking;
  const viewing = session.viewing;
  const sessionEvents = session.events;
  const viewingRules = session.viewingRules;
  const cameraVersions = session.cameraVersions;
  const access = session.access;
  const bind = owner(session);

  let route = $state<Route>(currentRoute());
  $effect(() => subscribeRoute((next) => { route = next; }));
  const selectedUs = $derived(gridTimeInRoute(route));
  let previewTimeUs = $state<number | null>(null);
  const gridRecorded = $derived(selectedUs !== null || previewTimeUs !== null);
  let playTimeUs = $state<number | null>(null);
  const playing = $derived(selectedUs !== null && playTimeUs !== null);
  const gridTimeUs = $derived(selectedUs === null ? null : playTimeUs ?? selectedUs);
  const tileTimeUs = $derived(previewTimeUs ?? gridTimeUs);
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');

  let area: HTMLElement;
  let roomGauge: HTMLElement;
  // The grid area's border box, the room a scrollbar takes in this browser, and whether the window is a phone held upright.
  let box = $state.raw({ width: 0, height: 0, room: 0, upright: false });
  // Parsed once each time it is read, not on every arrangement: the layout (null, Fit all) and the picture setting.
  let saved = $state.raw<SavedLayout | null>(null);
  let pictureFit = $state<PictureFit>(DEFAULT_PICTURES);

  // The grid area is this element's box less its padding: a ResizeObserver, never the window's size or a media query,
  // so a bar opening, a phone turning or a window resizing places the tiles again at once. A zero width or height (a
  // window dragged very short, a split view collapsing) is ignored: the tiles stay as they are, never recreated, and
  // are placed again when a positive size returns. What the tiles are placed in (`size`, below) is this box less the
  // scrollbar's room, whether or not one is shown, so a layout at the point where it starts to scroll cannot flip
  // between two widths (`gridSpace`). The area's border box is observed, which a
  // scrollbar coming or going does not change, so placing the tiles never makes the observer report again in the same
  // frame. The room is measured each time the area is placed, when the window resizes, and a frame after the room
  // inside the area changes without its border box (a scrollbar starting or stopping taking room while the page is
  // open: a mouse plugged in, the system's setting), so that change is followed too. That room
  // is a zero-height child across the area (`roomGauge`), one level below it, so the browser can report it in the
  // same frame as the area (an observer on the area's own content box would be left undelivered, which WebKit reports
  // as an error).
  $effect(() => {
    let border: { width: number; height: number } | null = null;
    let later = 0;
    const place = () => {
      if (!border) return;
      const next = { ...border, room: scrollbarRoom(), upright: currentLayout().tabBar };
      if (next.width <= next.room + 2 * GAP || next.height <= 2 * GAP) return;
      if (next.width !== box.width || next.height !== box.height || next.room !== box.room || next.upright !== box.upright) box = next;
    };
    const outer = new ResizeObserver(([entry]) => {
      const [size] = entry.borderBoxSize;
      border = { width: size.inlineSize, height: size.blockSize };
      place();
    });
    const inner = new ResizeObserver(() => {
      cancelAnimationFrame(later);
      later = requestAnimationFrame(place);
    });
    outer.observe(area, { box: 'border-box' });
    inner.observe(roomGauge);
    addEventListener('resize', place);
    return () => { outer.disconnect(); inner.disconnect(); cancelAnimationFrame(later); removeEventListener('resize', place); };
  });

  // This browser's layout and picture setting for this installation and user, read only. Another tab saving them, or
  // Settings → This device changing the setting in this page (`gridWrites`), is read again.
  $effect(() => {
    const value = $recorder;
    void $gridWrites;
    if (!value) return;
    const key = layoutStorageKey(value.info.id, value.session.user_id);
    // A layout the browser refused to store is drawn from memory until the page is reloaded.
    const read = () => {
      const grid = parseGrid(readGridText(() => localStorage, value.info.id, value.session.user_id));
      saved = grid.layout;
      pictureFit = grid.pictures;
    };
    read();
    const onStorage = (event: StorageEvent) => { if (event.key === key || event.key === null) read(); };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  });

  // Only Active cameras have tiles. A saved layout keeps the entries of Hidden and Disabled
  // cameras: the grid draws from it without them and never writes it, so a camera made active again returns to its place.
  const cameras = $derived(($catalog ?? []).filter((camera) => camera.state === 'active'));
  const byId = $derived(new Map(cameras.map((camera) => [camera.id, camera])));
  // The IDs keep their identity while they are the same, so a rename or a camera turned off places nothing again.
  let lastIds: readonly string[] = [];
  const ids = $derived.by(() => {
    const next = cameras.map((camera) => camera.id);
    if (sameIds(next, lastIds)) return lastIds;
    lastIds = next;
    return next;
  });
  // States only while signed in: behind the sheet the tiles keep their names and lose their state.
  const signedIn = $derived($session.phase === 'signed-in');
  const visible = $derived(pageVisible());
  // What the tiles are drawn from: health as last drawn, and the time it is drawn against. Neither moves while the
  // tab is hidden, whatever arrives; showing the tab catches up at once. The time moves at most once a second
  // (`drawnClock`), so health arriving between ticks shows its new state at once and leaves other durations alone.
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
  // Each camera's text, drawn on its tile (`tile-text.ts`).
  const texts = $derived.by(() => {
    const info = $recorder?.info;
    if (!signedIn || !info?.capabilities.includes(TEXT_OVERLAYS) || !$deviceSettings.showCameraText) return new Map<string, TextConfig>();
    return new Map(cameras.map((camera) => [camera.id, cameraTextConfig(camera.name, camera.textOverlays, $viewing?.value, info.timezone)]));
  });
  // The picture a tile shows until its live one is there (`saved-pictures.ts`).
  const pictureAt = (id: string) => pictures?.lastPictureAt(id) ?? $savedPictures.get(id)?.atMs ?? null;
  const states = $derived.by(() => {
    if (!signedIn) return null;
    const timeZone = $recorder?.info.timezone ?? 'UTC';
    // Hidden cameras too: their rows in the all-cameras timeline draw the offline tail as a tile would.
    return new Map<string, TileState>(($catalog ?? []).filter((camera) => camera.state !== 'disabled').map((camera) => {
      const state = tileState({
        health: drawnHealth.get(camera.id), now, timeZone, offsetMs: session.clockOffsetMs(),
        // An offline tile gives the age of the picture it drew, or of the saved one it shows.
        drawnAt: pictureAt(camera.id),
      });
      // Neither stream plays in this browser: a steady failure, not a wait for a first picture. What the server
      // says of a camera that is down comes first.
      const streams = unplayable.get(camera.id);
      if (streams && state.tone !== 'bad') return [camera.id, unplayableTile(unplayableWords(streams))];
      const saved = state.tone === 'live' && !pictured.has(camera.id) ? $savedPictures.get(camera.id) : undefined;
      return [camera.id, saved ? waitingTile(saved, now) : state];
    }));
  });
  // Out of reach ("Can't reach the server"): what health said is no longer known, so the tiles keep their
  // last pictures, dimmed and grey, with the age of the last picture each drew in place of its words.
  // The overview's rows keep `states`.
  const connection = session.connection;
  const link = watchLink(connection);
  const staleSince = $derived(signedIn && $link.kind === 'offline' ? ($connection.since ?? null) : null);
  $effect(() => {
    if (staleSince !== null) untrack(() => { now = Date.now(); });
  });
  const tileStates = $derived.by(() => {
    if (!states || staleSince === null) return states;
    const linkDownAt = staleSince;
    const timeZone = $recorder?.info.timezone ?? 'UTC';
    const offsetMs = session.clockOffsetMs();
    return new Map<string, TileState>([...states.keys()].map((id) =>
      [id, staleTileState({ linkDownAt, lastPictureAt: pictureAt(id), now, timeZone, offsetMs })]));
  });
  // When the next duration, "Still connecting…" or a picture's age changes on its own, or a saved picture turns old.
  const nextChange = $derived(tileStates ? Math.min(...[...tileStates.values()].map((state) => state.changesAt ?? Infinity),
    ...[...$savedPictures.values()].filter(({ atMs }) => !isOld(atMs, now)).map(({ atMs }) => atMs + OLD_AFTER_MS + 1)) : Infinity);

  $effect(() => {
    if (!visible || !Number.isFinite(nextChange)) return;
    const target = nextTick(nextChange, now);
    const timer = setTimeout(() => { now = Math.max(Date.now(), target); }, Math.max(0, target - Date.now()));
    return () => clearTimeout(timer);
  });

  // What is seen on each camera now: from this sign-in's open incidents, while analysis is advertised and
  // the device's setting is on. A new map only when some tile would show something different.
  const NO_ACTIVITY: ReadonlyMap<string, TileActivity> = new Map();
  let activity = $state.raw(NO_ACTIVITY);
  // Plain motion that ended a moment ago, kept for the sign-in while it lights its tile, and drawn only with
  // Viewing's switch on (running this effect again keeps it).
  let recentMotion: RecentMotion | null = null;
  const shownIds = $derived(new Set(ids));
  $effect(() => {
    const events = $sessionEvents;
    const shown = shownIds;
    const names = classNames($recorder?.info.classes);
    // Plain motion lights a tile only with Viewing's switch on; an object on the same camera always wins.
    const plainMotion = $viewingRules.plainMotionTiles;
    if (!events || !$deviceSettings.tileActivity) {
      activity = NO_ACTIVITY;
      recentMotion = null;
      return;
    }
    const live = events.live;
    const kept = recentMotionFor(events, () => session.serverNowUs());
    recentMotion = kept;
    const recent = plainMotion ? kept : null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = () => {
      clearTimeout(timer);
      timer = undefined;
      if (recent) {
        recent.expire(session.serverNowUs());
        // Read again when the next one stops lighting.
        const at = recent.nextExpiryUs();
        if (at !== null) timer = setTimeout(read, Math.max(0, (at - session.serverNowUs()) / 1000) + 20);
      }
      const next = liveActivity(live, shown, names, { plainMotion, recentMotion: recent?.current.values() });
      if (!sameActivities(next, untrack(() => activity))) activity = next;
    };
    read();
    const unsubscribe = live.subscribe(read);
    return () => {
      unsubscribe();
      clearTimeout(timer);
    };
  });
  // For tests: the setting, whether the open incidents are known and how many this page has read from its mirror
  // (whatever the setting), and how many tiles are lit. Read when asked; nothing on the page follows it. Only with
  // the diagnostics switch on.
  if (__SW_TEST_HOOKS__) $effect(() => {
    if (!diagnosticsOn()) return;
    return testHook('swGridActivity', () => {
      const live = get(sessionEvents)?.live;
      return {
        setting: deviceSettings.current.tileActivity, known: live?.known ?? false, open: live?.open.size ?? 0,
        recentMotion: recentMotion?.current.size ?? 0, lit: activity.size,
      };
    });
  });

  const empty = $derived(gridEmpty($session.phase, $catalog, $recorder?.session.role ?? 'viewer'));

  // Arrange: the working copy the owner edits, drawn in place of the saved layout until Done or Cancel, with the
  // picture setting as the bar has it. The saved layout, the setting and storage stay as they are until Done.
  let working = $state.raw<Working | null>(null);
  let draftPictures = $state<PictureFit>(DEFAULT_PICTURES);
  const drawnPictures = $derived(working ? draftPictures : pictureFit);

  // What the tiles are placed by, apart from the working copy's frames: dragging a picture places nothing again.
  const editing = $derived(working !== null);
  const draftCols = $derived(working?.cols ?? 0);
  const draftOrder = $derived(working?.order ?? []);
  const draftSpans = $derived(working?.spans ?? new Map<string, Span>());
  const drawnSaved = $derived(editing ? drawnLayout({ cols: draftCols, order: draftOrder, spans: draftSpans }) : saved);
  const upright = $derived(box.upright);
  const minShown = $derived(leastShownIn(drawnPictures, upright));

  // The pictures' proportions as text, so health that changes none of them places nothing again.
  const proportions = $derived(ids.map((id) => pictureAspect(drawnHealth.get(id))).join(' '));
  const rules = $derived({ aspects: proportions.split(' ').map(Number), phoneUpright: upright });
  const inset = $derived(gridInset(drawnPictures, upright));
  const size = $derived(gridSpace(box, inset, box.room, (width, height) => arrange(ids, drawnSaved, width, height, drawnPictures, rules)));
  const space = $derived({ width: size.width, height: size.height, ...rules });
  const arrangement = $derived(size.arrangement);

  // The live pictures, only while signed in, and only once health for this sign-in has arrived: signing in again from
  // the sheet keeps the tiles while health is still on its way, and a view opened then would not know a camera is
  // off. They are made then and dropped, with every canvas, when the session ends (the page's media worker is
  // stopped then, and a canvas handed to it cannot be handed to another) or when the grid goes. The tab becoming
  // visible again re-reads the session, which must not restart them, so the server's details are read without
  // following them: a different user always passes through the sheet first.
  let pictures = $state.raw<GridPictures | null>(null);
  // The cameras whose view has drawn its first picture: their sheen goes. It changes once per view, never per frame;
  // a camera whose tile goes (its grant removed) leaves it, so a tile made for it again waits for its own picture.
  let pictured = $state.raw<ReadonlySet<string>>(new Set());
  /** Tiles neither of whose streams plays in this browser, with why. */
  let unplayable = $state.raw<ReadonlyMap<string, readonly UnplayableStream[]>>(new Map());
  const picturesReady = $derived(signedIn && !gridRecorded && healthArrived(drawnHealth));
  $effect(() => {
    if (!picturesReady) return;
    const value = untrack(() => $recorder);
    if (!value) return;
    const grid = new GridPictures({
      visible: untrack(() => visible),
      // Health as drawn at the moment the view opens, whatever order the effects ran in: a camera turned off is
      // never asked for, and a view never opens on a stream the recorder would refuse.
      open: (cameraId, canvas, place) => {
        const health = untrack(() => drawnHealth.get(cameraId));
        const client = new LiveClient(session.client, value.info, [{ cameraId, canvas, tile: true, place, health: health?.streams }]);
        if (health && frameWanted(false, frameStream(health).state) && value.info.capabilities.includes('cameras.frame')) {
          void savedPictures.ask(cameraId, place?.view ?? null, session.clockOffsetMs());
        }
        return client;
      },
      last: (id, picture) => savedPictures.put(id, picture),
      pictured: (id, value) => {
        const saved = get(savedPictures).get(id);
        if (value) savedPictures.stopAsking(id);
        // It lies over the live picture until that is sure to be on screen: told of here, it may be a frame away.
        if (value && saved) requestAnimationFrame(() => requestAnimationFrame(() => savedPictures.drop(id, saved)));
        if (pictured.has(id) === value) return;
        const next = new Set(pictured);
        if (value) next.add(id);
        else next.delete(id);
        pictured = next;
      },
      unplayable: (id, streams) => {
        if (!streams && !unplayable.has(id)) return;
        const next = new Map(unplayable);
        if (streams) next.set(id, streams);
        else next.delete(id);
        unplayable = next;
      },
      // A tile scrolled out of the grid area (or an area measuring zero) pauses its view and resumes it on return.
      watch: (report) => new IntersectionObserver((entries) => {
        report(entries.map((entry) => ({ target: entry.target, inView: inGridArea(entry) })));
      }, { root: area, threshold: [...VIEW_THRESHOLDS] }),
    });
    pictures = grid;
    // The pipeline's own counters for every tile, read by tests: nothing on the page follows them per frame. And for
    // tests, the boxes the media worker last drew on a tile's canvas (their places and whether their ink is there),
    // never any pixel of the picture.
    const unhook = __SW_TEST_HOOKS__ ? [
      testHook('swGridPictures', (): { cameras: Record<string, TilePictureReadout>; pageWorkMs: number } =>
        ({ cameras: grid.readout(), pageWorkMs: grid.pageWorkMs ?? 0 })),
      testHook('swGridProbe', (cameraId: string) => grid.probe(cameraId)),
    ] : [];
    return () => {
      grid.dispose();
      savedPictures.stopAsking();
      for (const off of unhook) off();
      pictures = null;
      pictured = new Set();
    };
  });
  $effect(() => { pictures?.setVisible(visible); });
  $effect(() => { if (arrangement) pictures?.setOrder(arrangement.tiles.map((tile) => tile.id)); });
  // The order drawn, for the camera screen's number keys.
  $effect(() => { if (arrangement) gridDrawn(arrangement.tiles.map((tile) => tile.id)); });
  // Health as drawn (it does not move while the tab is hidden): each view weighs it in choosing main or sub.
  $effect(() => {
    const grid = pictures;
    if (!grid) return;
    for (const camera of cameras) grid.setHealth(camera.id, drawnHealth.get(camera.id)?.streams);
  });

  // The performance readout (I, or the top bar's button): off, nothing of it runs and no tile has an element of it. On, one
  // timer reads the stats the tiles' views already have, once a second, while the tab shows and someone is signed in
  // (behind the sheet there are no pictures); each tile playing shows its figures and the grid its totals.
  const readoutOn = $derived($readoutSwitch);
  let figures = $state.raw<GridFigures | null>(null);
  const readout = new GridReadout({
    every: readoutInterval,
    now: () => performance.now(),
    // A tile shows figures only while its state says live; read when each reading is taken, never followed.
    live: (id) => untrack(() => states)?.get(id)?.tone === 'live',
    publish: (next) => { figures = next; },
  });
  // With no tiles drawn nothing of it runs, whatever the stored choice; when cameras appear a stored "on" takes effect.
  const hasTiles = $derived((arrangement?.tiles.length ?? 0) > 0);

  // The all-cameras timeline (T, or its button in the top bar): a sheet under the grid area, which shrinks, so the
  // tiles are placed again by the grid's own rules. The row under the pointer highlights its tile. The address keeps
  // the timeline toggle and shared time for reloads, links and Back from a camera.
  const overviewOpen = $derived(overviewInRoute(route));
  let archive = $state.raw<GridArchive | null>(null);
  $effect(() => {
    if (!signedIn || !gridRecorded) return;
    const info = untrack(() => $recorder?.info);
    if (!info) return;
    archive = new GridArchive(session.client, info, () => session.serverNowUs());
    return () => { archive = null; };
  });

  function mayPlay(id: string) {
    return playbackAllowed($recorder?.session ?? null, id, $grants.ready);
  }

  const mirrorFootage = $derived($recorder?.info.capabilities.includes('footage.mirror') ?? false);
  const playableIds = $derived((arrangement?.tiles ?? []).filter((tile) => mayPlay(tile.id)).map((tile) => tile.id).join(','));
  let coverage = $state.raw<GridCoverage>(new Map());
  let loaded = new Map<string, { key: string; runs: GridStreamCoverage }>();
  $effect(() => {
    const source = archive;
    const ids = playableIds ? playableIds.split(',') : [];
    const entries = $footage;
    const mirror = mirrorFootage;
    if (!source || !$grants.ready || (mirror && entries === null)) {
      coverage = new Map();
      loaded = new Map();
      return;
    }
    const abort = new AbortController();
    const requests = ids.map((id) => {
      const recording = recordingOf(mirror, entries, id);
      return { id, recording, key: JSON.stringify(recording) };
    });
    const next = new Map(requests.flatMap(({ id, key }) => loaded.get(id)?.key === key ? [[id, loaded.get(id)!] as const] : []));
    const publish = () => {
      loaded = next;
      coverage = new Map(ids.flatMap((id) => {
        const entry = next.get(id);
        return entry ? [[id, entry.runs] as const] : [];
      }));
    };
    publish();
    void (async () => {
      const fresh = requests.filter(({ id }) => !next.has(id));
      for (let index = 0; index < fresh.length && !abort.signal.aborted; index += 3) {
        await Promise.all(fresh.slice(index, index + 3).map(async ({ id, key, recording }) => {
          const runs = await source.coverage(id, recording, abort.signal);
          if (runs && !abort.signal.aborted) next.set(id, { key, runs });
        }));
        if (!abort.signal.aborted) publish();
      }
    })();
    return () => abort.abort();
  });

  const players = $derived(playing && gridTimeUs !== null ? gridPlaybackTiles(coverage, gridTimeUs) : new Set<string>());
  const recordingStarts = $derived(gridRecordingStarts(coverage));
  const neighbours = $derived(gridRecordingNeighbours(recordingStarts, gridTimeUs ?? 0));

  function archiveStreams(id: string, at: number) {
    if (!$grants.ready) return 'waiting';
    if (!mayPlay(id)) return 'denied';
    if (mirrorFootage && $footage === null) return 'waiting';
    const known = coverage.get(id);
    return known ? coveredGridStreams(known, at)
      : gridArchiveStreams(recordingOf(mirrorFootage, $footage, id), at, session.serverNowUs());
  }

  let pausedAt = $state<number | null>(null);

  function seekGrid(at: number | null) {
    pausedAt = null;
    playTimeUs = null;
    gridPlaybackTime.set(null);
    setGridTime(at);
  }

  function pauseGrid() {
    if (!playing) return;
    const at = gridTimeUs;
    gridSteps.paused(at);
    seekGrid(at);
    pausedAt = at;
  }

  function toggleGridPlayback() {
    if (playing) pauseGrid();
    else if (gridTimeUs !== null) playTimeUs = gridTimeUs;
  }

  /** Without events: the previous or next start of a recording. */
  function jumpRecording(direction: 'previous' | 'next') {
    const at = neighbours[direction];
    if (at !== null) seekGrid(at);
  }

  $effect(() => {
    if (!playing || !signedIn || working) {
      playTimeUs = null;
      gridPlaybackTime.set(null);
      return;
    }
    const start = untrack(() => playTimeUs)!;
    const started = performance.now();
    // At 1× the moving wall clock would stay the same distance away. Play to the live edge we started from.
    const liveEdge = session.serverNowUs();
    const advance = () => {
      // Nobody sees it in a hidden tab, and every tile would go on asking for pictures: it catches up as the tab shows again.
      if (!visible) return;
      const at = Math.round(start + (performance.now() - started) * 1000);
      if (at >= liveEdge) seekGrid(null);
      else {
        playTimeUs = at;
        gridPlaybackTime.set(at);
      }
    };
    const timer = setInterval(advance, 100);
    return () => {
      clearInterval(timer);
      gridPlaybackTime.set(null);
    };
  });

  function tileAddress(id: string) {
    return cameraAddress(id, gridTimeUs !== null && mayPlay(id) ? gridTimeUs : null);
  }
  let overviewHover = $state<string | null>(null);
  function setOverview(open: boolean) {
    const address = addressWithOverview(currentRoute(), open);
    if (address !== null) replace(address);
  }
  $effect(() => { if (!overviewShown) overviewHover = null; });
  // The sheet comes in the animation frame after it is to show, never in the same task. The grid has tiles only once
  // the area's observer has measured it, so with `ov=1` in the address the sheet would otherwise mount inside that
  // observer's delivery and shrink the very area just measured, which WebKit reports as a ResizeObserver loop. In the
  // next frame it mounts before layout, and the area's observer places the tiles for the smaller area at once, before
  // that frame is painted. It goes at once.
  let sheetMounted = $state(false);
  $effect(() => {
    if (!overviewShown) {
      sheetMounted = false;
      return;
    }
    const frame = requestAnimationFrame(() => { sheetMounted = true; });
    return () => cancelAnimationFrame(frame);
  });
  // The top bar shows the button while the grid can show the sheet: signed in, with tiles drawn.
  $effect(() => { overviewAvailable.set(signedIn && hasTiles); });
  $effect(() => () => overviewAvailable.set(false));
  // The sheet's rows follow the camera list, recomputed from the catalog on every change: the
  // grid's cameras in the order drawn, then the Hidden ones, then the Disabled ones.
  const overviewRows = $derived.by((): OverviewRow[] => {
    if (!signedIn) return [];
    const session = $recorder?.session;
    return buildOverviewRows({
      lists: cameraLists($catalog ?? [], arrangement?.tiles.map((tile) => tile.id) ?? []),
      cameras: $catalog ?? [],
      admin: session?.role === 'admin',
      grants: session?.grants ?? [],
      offline: (id) => states?.get(id)?.tone === 'bad',
    });
  });
  // A new list only when a row would change, so the sheet does not redo its work every second the tiles' clock moves.
  let lastRows: OverviewRow[] = [];
  const stableRows = $derived.by(() => {
    const next = overviewRows;
    if (!sameOverviewRows(next, lastRows)) lastRows = next;
    return lastRows;
  });
  // With no tiles (every camera Hidden or Disabled) no button offers the sheet, but T and the address still open it
  // while some camera can be played back; it docks under the empty state.
  const overviewPossible = $derived(signedIn && (hasTiles || overviewWithoutTiles(stableRows)));
  const overviewShown = $derived(overviewOpen && overviewPossible);

  // ‹ and › (and [ ]): from event to event across the timeline's cameras (`grid-steps.ts`); on a server without
  // events, between recordings (`jumpRecording`). While a grants change is read no camera is named, as in the sheet.
  const eventSteps = $derived($sessionEvents !== null);
  const stepIds = $derived($grants.ready ? stepCameras(stableRows).join(',') : '');
  const stepMotion = $derived($viewingRules.plainMotion === 'listed');
  const scope = $derived(stepScope(stepIds ? stepIds.split(',') : [], stepMotion));
  const gridSteps = new GridSteps({
    selectedUs: () => selectedUs,
    timeUs: () => gridTimeUs,
    playing: () => playing,
    busy: () => previewTimeUs !== null || working !== null,
    timelineShown: () => overviewShown,
    nowUs: () => session.serverNowUs(),
    cameras: () => (stepIds ? stepIds.split(',') : []),
    includeMotion: () => stepMotion,
    parents: () => $sessionEvents?.live.parents ?? new Map(),
    fetch: (query, signal) => session.client.incidents(query, signal),
    seek: seekGrid,
    play: (at) => { playTimeUs = at; },
    updated: tick,
  });
  const { stepped, oldest } = gridSteps;
  // For tests, with the diagnostics switch on: what a step looks at now.
  if (__SW_TEST_HOOKS__) $effect(() => {
    if (!diagnosticsOn()) return;
    return testHook('swGridSteps', () => ({ cameras: stepIds ? stepIds.split(',') : [], plainMotion: stepMotion }));
  });
  $effect(() => { gridSteps.moved(selectedUs); });
  // Dragging the playhead, arranging, or the timeline closed: a step still being answered is let go of.
  $effect(() => { if (previewTimeUs !== null || working || !overviewShown) gridSteps.cancel(); });
  $effect(() => {
    void scope;
    void $sessionEvents;
    return () => gridSteps.changed();
  });
  const transport = $derived.by(() => {
    if (!eventSteps) return { events: false, previous: neighbours.previous !== null, next: neighbours.next !== null };
    const none = $oldest !== null && $oldest.scope === scope && gridTimeUs !== null && gridTimeUs <= $oldest.atUs;
    return { events: true, previous: stepIds !== '' && !none, next: stepIds !== '' };
  });
  const steppedId = $derived(steppedCamera($stepped, gridTimeUs));
  function stepGrid(direction: 'previous' | 'next') {
    if (!transport[direction]) return;
    if (eventSteps) gridSteps.press(direction);
    else jumpRecording(direction);
  }

  $effect(() => {
    const source = readoutOn && visible && hasTiles ? pictures : null;
    untrack(() => readout.run(source));
  });
  $effect(() => () => readout.dispose());
  // For tests: whether it is on, the readout's timers running on the page, and the readings taken. Only with the
  // diagnostics switch on.
  if (__SW_TEST_HOOKS__) $effect(() => {
    if (!diagnosticsOn()) return;
    return testHook('swGridReadout', () => ({ on: readoutOn, timers: readoutIntervals(), ticks: readout.ticks }));
  });

  // As the grid opens, the bar doesn't say "Live" over pictures from before. For a moment only: then each tile says how old
  // its picture is.
  let openedLately = $state(true);
  $effect(() => {
    if (!signedIn) return;
    const timer = setTimeout(() => { openedLately = false; }, PATIENCE_MS);
    return () => { clearTimeout(timer); openedLately = true; };
  });
  $effect.pre(() => {
    const placed = $catalog === null || (ids.length > 0 && !arrangement) ? null : arrangement?.tiles ?? [];
    gridOpening.set(signedIn && openedLately && awaitsPictures(placed, size.height, (id) => states?.get(id)?.tone, pictured));
  });
  $effect(() => () => gridOpening.set(false));

  // The top bar's part of the grid (`grid-tools.ts`): with tiles and not while arranging, as on the Mac.
  $effect(() => { gridTools.set(signedIn && hasTiles && !working ? { pictures: pictureFit, setPictures } : null); });
  $effect(() => { gridTotals.set(figures?.totals ?? null); });
  const mayHide = $derived(signedIn && camerasSettingsShown($recorder));
  const writable = $derived(!$connection.down && $access === 'current');
  $effect(() => {
    const lists = cameraLists($catalog ?? [], arrangement?.tiles.map((tile) => tile.id) ?? []);
    const names = new Map(($catalog ?? []).map((camera) => [camera.id, camera.name]));
    const named = (list: readonly string[]) => list.map((id) => ({ id, name: names.get(id) ?? '' }));
    gridVisibility.set(mayHide && !working && lists.grid.length + lists.hidden.length > 0
      ? { shown: named(lists.grid), hidden: named(lists.hidden), writable, set: (camera, visible) => void setVisible(camera, visible) }
      : null);
  });
  $effect(() => () => { gridTools.set(null); gridTotals.set(null); gridVisibility.set(null); });

  /** Fill or Whole for this device's grid (W, or the Boxes menu): the setting Arrange keeps too, stored at once. */
  function setPictures(next: PictureFit) {
    const value = $recorder;
    if (!value || next === pictureFit) return;
    if (!writePictures(() => localStorage, value.info.id, value.session.user_id, next)) {
      notify('This browser would not keep the setting: it lasts until the page is reloaded');
    }
  }

  // ---- Arrange ----
  // Entering is deliberate: the top bar's button or A, a tile's menu (with its size picker), or a 600 ms
  // press on a tile with a finger. While arranging, tiles never open, the live pictures keep running, and nothing is
  // stored until Done.
  let entered: SavedLayout | null = null;
  let enteredPictures: PictureFit = DEFAULT_PICTURES;
  let enteredScroll = 0;
  let picker = $state.raw<{ id: string; anchor: DOMRect } | null>(null);
  // The tile chosen while arranging (a tap, a long press, its size picker or the focus): the one a finger frames.
  let chosen = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let noticeTimer: ReturnType<typeof setTimeout> | undefined;
  const ONE = { cs: 1, rs: 1 };
  const LONG_PRESS_MS = 600;

  function notify(text: string, ms = 2400) {
    notice = text;
    clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => { notice = null; }, ms);
  }
  $effect(() => () => clearTimeout(noticeTimer));

  function tileElement(id: string): HTMLElement | null {
    return area?.querySelector<HTMLElement>(`a.tile[data-camera="${CSS.escape(id)}"]`) ?? null;
  }

  async function enter(focusId: string | null = null, pick = false) {
    if (working || session.current.phase !== 'signed-in' || !hasTiles) return;
    pauseGrid();
    entered = saved;
    enteredPictures = pictureFit;
    draftPictures = pictureFit;
    enteredScroll = area?.scrollTop ?? 0;
    working = startWorking(saved, ids);
    chosen = focusId;
    if (focusId === null) return;
    await tick();
    tileElement(focusId)?.focus({ preventScroll: true });
    if (pick) openPicker(focusId);
  }

  /**
   * Ends arranging: Done (keep) stores the layout and the picture setting if either changed (the layout against the
   * same catalog); Cancel puts everything back as it was on entering, the place the grid was scrolled to included, and
   * writes nothing.
   */
  function leave(keep: boolean) {
    const current = working;
    if (!current) return;
    if (drag) endDrag(true);
    picker = null;
    chosen = null;
    working = null;
    if (!keep) {
      void restoreScroll(enteredScroll);
      return;
    }
    const next = finishWorking(current, ids);
    const moved = layoutChanged(next, entered, ids);
    if (!moved && draftPictures === enteredPictures) return;
    store(next, draftPictures, moved);
  }

  /** Scrolls the grid back to `top` once it is placed again for the area without the bar, as far as it can scroll. */
  async function restoreScroll(top: number) {
    await tick();
    // The area grows when the bar goes; its observer reports that in the next frame, and the tiles are placed then.
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
    await tick();
    if (!area || working) return;
    area.scrollTop = Math.max(0, Math.min(top, area.scrollHeight - area.clientHeight));
  }

  /**
   * Stores the layout (null: Fit all) and the picture setting for this browser on this server, and draws them from now
   * on. `moved`: the layout changed, not only the setting.
   */
  function store(next: SavedLayout | null, nextPictures: PictureFit, moved: boolean) {
    const value = $recorder;
    // Only what changed is written: the rest is the stored record as it is now, which another tab may have changed
    // since Arrange began.
    const pictured = nextPictures !== enteredPictures;
    const storage = () => localStorage;
    const kept = !value ? false
      : moved && pictured ? writeGrid(storage, value.info.id, value.session.user_id, { layout: next, pictures: nextPictures })
      : moved ? writeLayout(storage, value.info.id, value.session.user_id, next)
      : writePictures(storage, value.info.id, value.session.user_id, nextPictures);
    // Drawn at once as it reads back (the stored form; from memory when the browser refused it).
    const grid = value ? parseGrid(readGridText(() => localStorage, value.info.id, value.session.user_id)) : { layout: next, pictures: nextPictures };
    saved = grid.layout;
    pictureFit = grid.pictures;
    notify(!kept ? 'This browser would not keep the layout: it lasts until the page is reloaded'
      : !moved ? `${nextPictures === 'fill' ? 'Pictures fill their tiles' : 'Pictures shown whole'} on this device`
      : next ? 'Layout kept for this device' : 'Back to Fit all');
  }

  // Signing out ends arranging without keeping anything.
  $effect(() => { if (!signedIn) untrack(() => leave(false)); });
  // The top bar's button: there while the grid has tiles to arrange, pressed while arranging.
  $effect(() => { arrangeMode.set({ available: signedIn && hasTiles, active: working !== null }); });
  $effect(() => () => arrangeMode.set({ available: false, active: false }));
  $effect(() => onArrangeButton(() => { if (working) leave(true); else void enter(); }));

  // Fit all turns into columns when the owner picks a size or moves a camera in it, and says so.
  function inColumns(current: Working, why: string): Working {
    if (current.cols !== 0) return current;
    const cols = pickerColumns(current, shownOrder(current, ids).length, space, draftPictures);
    notify(`Switched to ${cols} columns ${why}`);
    return withCols(current, cols);
  }

  const phone = $derived.by(() => {
    void size.width;
    const layout = currentLayout();
    return layout.compact || layout.short;
  });
  const barChoices = $derived(editing ? columnsChoices(draftCols, size.width, phone) : []);
  const barResult = $derived(editing ? resultLine({ cols: draftCols, order: draftOrder, spans: draftSpans }, ids, space, draftPictures) : { text: '', warn: false });

  function setColumns(cols: number) {
    if (!working) return;
    picker = null;
    working = withCols(working, cols);
  }

  // ---- The size picker ----
  function openPicker(id: string) {
    const button = area?.querySelector<HTMLElement>(`[data-size="${CSS.escape(id)}"]`);
    if (!working || !button) return;
    chosen = id;
    picker = { id, anchor: button.getBoundingClientRect() };
  }

  function closePicker(focusButton: boolean) {
    const open = picker;
    picker = null;
    // After the tiles are placed again: a new size can move the tile's element in the page, which takes its focus.
    if (open && focusButton) void tick().then(() => area?.querySelector<HTMLElement>(`[data-size="${CSS.escape(open.id)}"]`)?.focus({ preventScroll: true }));
  }

  function pickSpan(id: string, span: { cs: number; rs: number }) {
    if (!working) return;
    working = withSpan(inColumns(working, 'so the tile can be larger'), id, span);
    closePicker(true);
  }

  const pickerProps = $derived.by(() => {
    if (!picker || !working) return null;
    const camera = byId.get(picker.id);
    if (!camera) return null;
    return {
      name: camera.name,
      current: working.cols === 0 ? ONE : spanOf(working, picker.id),
      cols: pickerColumns(working, shownOrder(working, ids).length, space, draftPictures),
      switches: working.cols === 0,
      anchor: picker.anchor,
    };
  });
  // A new size of the grid area (the bar coming in, a window resized) moves the size button: the picker moves with it.
  $effect(() => {
    void size.width;
    void size.height;
    untrack(() => {
      if (!picker) return;
      void tick().then(() => {
        const open = picker;
        if (!open) return;
        const button = area?.querySelector<HTMLElement>(`[data-size="${CSS.escape(open.id)}"]`);
        picker = button ? { id: open.id, anchor: button.getBoundingClientRect() } : null;
      });
    });
  });

  // A camera leaving the grid (its grant taken away, hidden) takes its picker, its drag and its being chosen with it, so
  // it comes back not chosen; focus, which was in the picker, goes to the bar's first control, so the keys go on working.
  $effect(() => {
    const shown = new Set(ids);
    untrack(() => {
      if (drag && !shown.has(drag.id)) endDrag(true);
      if (chosen && !shown.has(chosen)) chosen = null;
      if (picker && !shown.has(picker.id)) {
        picker = null;
        void tick().then(() => document.querySelector<HTMLElement>('[data-arrange-bar] button')?.focus());
      }
    });
  });

  // ---- Keys while arranging ----
  function focusedTile(target: Element | null): string | null {
    const holder = target?.closest<HTMLElement>('a.tile[data-camera], [data-arrange-for]');
    return holder?.dataset.camera ?? holder?.dataset.arrangeFor ?? null;
  }

  // The keys while arranging (the key table's Arranging section; `arrangeKeyAction` says which does what).
  function arrangeKey(event: KeyboardEvent, target: Element | null) {
    const id = focusedTile(target);
    // Enter belongs to the control with the focus: a link, button or field handles its own. On the grid (a tile, or
    // the grid area itself) it is Done; anywhere else it does nothing here.
    const onGrid = Boolean(target?.closest('[data-grid-area]') && !target.closest('a[href], button, input, select, textarea'));
    const action = arrangeKeyAction(event, target, { busy: drag !== null || picker !== null, tile: id, onGrid });
    if (action === 'none') return;
    // Esc takes one step back: a drag goes back, then the picker closes, then arranging is cancelled.
    if (action === 'back') {
      event.preventDefault();
      if (drag) endDrag(true);
      else if (picker) closePicker(true);
      else leave(false);
      return;
    }
    if (action === 'done') {
      event.preventDefault();
      leave(true);
      return;
    }
    if (!arrangement) return;
    event.preventDefault();
    if ((action === 'earlier' || action === 'later') && id) {
      const current = inColumns(working!, 'so the order can be kept');
      const order = shownOrder(current, ids);
      working = withShownOrder(current, ids, moveTo(order, id, order.indexOf(id) + (action === 'earlier' ? -1 : 1)));
      // The tile's element moves in the page with its place, which takes focus from it: it gets it back.
      void tick().then(() => tileElement(id)?.focus({ preventScroll: true }));
    } else if (action === 'focus') {
      const next = id === null ? (arrangement.tiles[0]?.id ?? null) : neighbour(arrangement.tiles, id, event.key as 'ArrowLeft');
      if (next) tileElement(next)?.focus();
    } else if (action === 'size' && id) {
      openPicker(id);
    }
  }

  // ---- Pointers: entering by right-click and long press, moving, framing ----
  type Drag = {
    readonly id: string;
    readonly pointer: number;
    readonly kind: 'move' | 'frame';
    readonly started: boolean;
    readonly x0: number;
    readonly y0: number;
    readonly scroll0: number;
    readonly origin: { readonly x: number; readonly y: number };
    readonly box: { readonly w: number; readonly h: number; readonly cs: number; readonly rs: number };
    readonly before: Working;
    readonly frame0: FramePosition;
    readonly at: { readonly x: number; readonly y: number };
    readonly over: string | null;
    readonly lastX: number;
    readonly lastY: number;
  };
  let drag = $state.raw<Drag | null>(null);
  let longPress: { id: string; pointer: number; x: number; y: number; timer: ReturnType<typeof setTimeout> } | null = null;
  /** The pointer last pressed ('mouse', 'touch', 'pen'), or 'key' after a key: what a context menu was asked for with. */
  let lastPointer = 'mouse';
  // A click right after a drag does nothing (the tile is no link by then, but its lift still clicks); after a long press,
  // `swallowLift`.
  let swallowClickUntil = 0;
  let autoScroll = 0;

  function cancelLongPress() {
    if (longPress) clearTimeout(longPress.timer);
    longPress = null;
  }

  // The click of the finger's lift after a long press does nothing, wherever it lands: the Arrange bar opens above the
  // grid and can open under a finger held near the top of a tile (Fill makes the tiles of a phone shorter). Only
  // the mouse press and click the browser makes for that finger's lift are swallowed (the press would move the focus):
  // within 400 ms of the lift and near where it lifted, made by no key (a click from a key has `detail` 0), no mouse
  // and no pen. Anything before the lift, and any press after it (a later tap), goes through; a pointer cancelled, or
  // 400 ms after the lift with no click, ends the guard.
  let stopLiftSwallow = () => {};
  function swallowLift(pointer: number) {
    stopLiftSwallow();
    let lifted: { x: number; y: number } | null = null;
    let timer = setTimeout(() => stopLiftSwallow(), 10_000);
    const lift = (event: PointerEvent) => {
      if (event.pointerId !== pointer || lifted) return;
      if (event.type === 'pointercancel') return stopLiftSwallow();
      lifted = { x: event.clientX, y: event.clientY };
      clearTimeout(timer);
      timer = setTimeout(() => stopLiftSwallow(), 400);
    };
    const later = (event: PointerEvent) => { if (lifted && event.pointerId !== pointer) stopLiftSwallow(); };
    const ours = (event: MouseEvent) => {
      if (!lifted || Math.hypot(event.clientX - lifted.x, event.clientY - lifted.y) > 24) return false;
      // A click that names its pointer (a PointerEvent with a type) must be the lift's own;
      // a compatibility mousedown names none, and goes by the rest.
      if (typeof PointerEvent !== 'undefined' && event instanceof PointerEvent && event.pointerType && event.pointerId !== pointer) return false;
      const type = (event as PointerEvent).pointerType;
      return type !== 'mouse' && type !== 'pen' && (event.type === 'mousedown' || event.detail > 0);
    };
    const press = (event: MouseEvent) => {
      if (!ours(event)) return;
      event.preventDefault();
      event.stopPropagation();
    };
    const click = (event: MouseEvent) => {
      if (!ours(event)) return;
      event.preventDefault();
      event.stopPropagation();
      stopLiftSwallow();
    };
    stopLiftSwallow = () => {
      clearTimeout(timer);
      removeEventListener('pointerup', lift, true);
      removeEventListener('pointercancel', lift, true);
      removeEventListener('pointerdown', later, true);
      removeEventListener('mousedown', press, true);
      removeEventListener('click', click, true);
      stopLiftSwallow = () => {};
    };
    addEventListener('pointerup', lift, true);
    addEventListener('pointercancel', lift, true);
    addEventListener('pointerdown', later, true);
    addEventListener('mousedown', press, true);
    addEventListener('click', click, true);
  }
  $effect(() => () => { cancelLongPress(); stopLiftSwallow(); cancelAnimationFrame(autoScroll); });
  // The page hidden (another tab, the screen locked, the page left) ends a press being held and the guard: no long
  // press fires on its return, and nothing it does later is swallowed.
  $effect(() => {
    const hidden = () => { if (document.visibilityState === 'hidden') { cancelLongPress(); stopLiftSwallow(); } };
    const left = () => { cancelLongPress(); stopLiftSwallow(); };
    document.addEventListener('visibilitychange', hidden);
    addEventListener('pagehide', left);
    return () => { document.removeEventListener('visibilitychange', hidden); removeEventListener('pagehide', left); };
  });

  function onPointerDown(event: PointerEvent) {
    lastPointer = event.pointerType;
    const target = event.target instanceof Element ? event.target : null;
    const id = focusedTile(target);
    if (!working) {
      // A second finger (or any other pointer) joining disarms the press: a pinch or a two-finger touch is no long press.
      if (longPress && event.pointerId !== longPress.pointer) {
        cancelLongPress();
        return;
      }
      if (event.pointerType !== 'touch' || !id || !event.isPrimary || !signedIn) return;
      cancelLongPress();
      const pointer = event.pointerId;
      longPress = {
        id, pointer, x: event.clientX, y: event.clientY,
        timer: setTimeout(() => {
          longPress = null;
          swallowLift(pointer);
          void enter(id);
        }, LONG_PRESS_MS),
      };
      return;
    }
    // A second finger while a tile or its picture is being dragged puts it back as it was, as Esc does.
    if (drag && event.pointerId !== drag.pointer && event.pointerType === 'touch') {
      endDrag(true);
      return;
    }
    if (picker && !target?.closest('[data-size]')) closePicker(false);
    if (!id || !arrangement || drag || (event.pointerType === 'mouse' && event.button !== 0)) return;
    if (target?.closest('[data-size]')) return;
    const placed = arrangement.tiles.find((tile) => tile.id === id);
    if (!placed) return;
    const onGrip = Boolean(target?.closest('[data-grip]'));
    // A finger frames only the chosen tile; on any other it scrolls the grid.
    const isFramed = working.cols !== 0 && framed(placed, pictureAspect(drawnHealth.get(id)), minShown)
      && (event.pointerType !== 'touch' || chosen === id);
    const kind = onGrip ? 'move' : isFramed ? 'frame' : event.pointerType === 'mouse' ? 'move' : null;
    if (!kind) return;
    event.preventDefault();
    // Preventing the press's default also keeps focus where it was; the tile pressed (or whose grip was) takes it, as a
    // click would give it, so Enter after a drag is Done and the arrows go on from this tile.
    area.querySelector<HTMLElement>(`a.tile[data-camera="${CSS.escape(id)}"]`)?.focus({ preventScroll: true });
    // A pointer the browser no longer knows (it ended as this ran) cannot be captured; the drag still follows it here.
    try { area.setPointerCapture(event.pointerId); } catch { /* not capturable */ }
    drag = {
      // A move starts only once the pointer has moved past the threshold, so a press on a grip let go where it was changes
      // nothing, not even Fit all to columns. Framing starts at once: it is only offered in columns.
      id, pointer: event.pointerId, kind, started: kind === 'frame',
      x0: event.clientX, y0: event.clientY, scroll0: area.scrollTop,
      origin: { x: placed.x, y: placed.y }, box: { w: placed.w, h: placed.h, cs: placed.cs, rs: placed.rs },
      before: working, frame0: frameOf(working, id), at: { x: placed.x, y: placed.y }, over: null,
      lastX: event.clientX, lastY: event.clientY,
    };
  }

  /** Where the dragged tile is drawn and which tile it is over, for the pointer at `(x, y)` in the window. */
  function follow(current: Drag, x: number, y: number) {
    if (!working || !arrangement) return;
    const scrolled = area.scrollTop - current.scroll0;
    if (current.kind === 'frame') {
      const camera = drawnHealth.get(current.id);
      const next = draggedFrame(current.frame0, x - current.x0, y - current.y0, current.box.w, current.box.h,
        { cs: current.box.cs, rs: current.box.rs }, pictureAspect(camera), minShown);
      working = withFrame(working, current.id, next);
      drag = { ...current, lastX: x, lastY: y };
      return;
    }
    const at = { x: current.origin.x + x - current.x0, y: current.origin.y + y - current.y0 + scrolled };
    const grid = area.querySelector<HTMLElement>('[data-grid]')?.getBoundingClientRect();
    let over: string | null = null;
    if (grid) {
      const px = x - grid.left, py = y - grid.top;
      over = arrangement.tiles.find((tile) => tile.id !== current.id && px >= tile.x && px <= tile.x + tile.w && py >= tile.y && py <= tile.y + tile.h)?.id ?? null;
    }
    // The others move aside as it passes over them: it takes the place of the tile under the pointer, once per tile, but
    // only where that moves something on screen. Spanned tiles are placed first, so a 1×1 over a 2×2 would go back
    // where it was: that tile is not offered as a target.
    if (over !== null && over !== current.over) {
      const order = shownOrder(working, ids);
      const next = dropOver(order, current.id, over);
      if (changesPlacement(working, ids, next, size.width)) working = withShownOrder(working, ids, next);
      else over = null;
    }
    drag = { ...current, at, over, lastX: x, lastY: y };
  }

  function onPointerMove(event: PointerEvent) {
    if (longPress && event.pointerId === longPress.pointer && Math.hypot(event.clientX - longPress.x, event.clientY - longPress.y) > 8) cancelLongPress();
    const current = drag;
    if (!current || event.pointerId !== current.pointer) return;
    if (!current.started) {
      if (Math.hypot(event.clientX - current.x0, event.clientY - current.y0) < 4) return;
      const before = working;
      if (current.kind === 'move' && before) working = inColumns(before, 'so the order can be kept');
      const placed = arrangement?.tiles.find((tile) => tile.id === current.id);
      drag = { ...current, started: true, origin: placed ? { x: placed.x, y: placed.y } : current.origin };
    }
    follow(drag!, event.clientX, event.clientY);
    // Near the top or bottom of a grid that scrolls, it scrolls while the tile is held there.
    if (drag!.kind === 'move') {
      const box = area.getBoundingClientRect();
      const edge = 48;
      const speed = event.clientY < box.top + edge ? -1 : event.clientY > box.bottom - edge ? 1 : 0;
      cancelAnimationFrame(autoScroll);
      if (speed !== 0 && area.scrollHeight > area.clientHeight) {
        const step = () => {
          const held = drag;
          if (!held || held.kind !== 'move') return;
          area.scrollTop += speed * 8;
          follow(held, held.lastX, held.lastY);
          autoScroll = requestAnimationFrame(step);
        };
        autoScroll = requestAnimationFrame(step);
      }
    }
  }

  function endDrag(cancel: boolean) {
    const current = drag;
    if (!current) return;
    cancelAnimationFrame(autoScroll);
    drag = null;
    if (cancel) working = current.before;
    if (current.started) swallowClickUntil = performance.now() + 400;
    if (area?.hasPointerCapture(current.pointer)) area.releasePointerCapture(current.pointer);
  }

  function onPointerUp(event: PointerEvent) {
    if (longPress?.pointer === event.pointerId) cancelLongPress();
    if (drag?.pointer === event.pointerId) endDrag(false);
  }

  function onPointerCancel(event: PointerEvent) {
    if (longPress?.pointer === event.pointerId) cancelLongPress();
    if (drag?.pointer === event.pointerId) endDrag(true);
  }

  function onContextMenu(event: MouseEvent) {
    const id = focusedTile(event.target instanceof Element ? event.target : null);
    if (!id || !signedIn || !hasTiles) return;
    event.preventDefault();
    // From the keyboard, or from assistive technology, which presses no key here and gives no place.
    const placeless = lastPointer === 'key' || (event.clientX === 0 && event.clientY === 0);
    // A finger's long press is handled on its own; a right-click opens the tile's menu, or its size picker while arranging.
    if (!placeless && (lastPointer === 'touch' || lastPointer === 'pen')) return;
    if (working) {
      openPicker(id);
      return;
    }
    // Then it opens on the tile: browsers give a key's event different places.
    const box = placeless ? tileElement(id)?.getBoundingClientRect() : null;
    tileMenu = { id, at: box ? { x: box.left + box.width / 2, y: box.top + box.height / 2 } : { x: event.clientX, y: event.clientY } };
  }

  // ---- A tile's right-click menu, as the Mac app's (`tile-menu.ts`) ----
  let tileMenu = $state.raw<{ readonly id: string; readonly at: { x: number; y: number } } | null>(null);
  const menuCamera = $derived(tileMenu && signedIn && !working ? byId.get(tileMenu.id) ?? null : null);
  // Its camera gone from the grid, or the session ended: the menu goes with it, and does not come back.
  $effect(() => { if (tileMenu && !menuCamera) tileMenu = null; });
  // The tile with the focus gone from the grid, or its menu with it: the focus goes to the first tile, not to nothing.
  let focusOnTile = false;
  $effect.pre(() => {
    void ids;
    void menuCamera;
    untrack(() => { focusOnTile = document.activeElement?.closest('a.tile, [data-tile-menu]') != null; });
  });
  $effect(() => {
    void ids;
    void menuCamera;
    if (untrack(() => focusOnTile)) void tick().then(() => { if (document.activeElement === document.body) area?.querySelector<HTMLElement>('a.tile')?.focus({ preventScroll: true }); });
  });
  const ENTRY_ICONS: Record<TileEntry['id'], string> = {
    open: ICONS.open, window: ICONS.window, snapshot: ICONS.snapshot, share: ICONS.share, arrange: ICONS.arrange, hide: ICONS.hide,
  };
  const shares = sharesPictures();
  const menuItems = $derived.by((): MenuItem[] => {
    const camera = menuCamera;
    if (!camera) return [];
    const address = tileAddress(camera.id);
    const run: Record<TileEntry['id'], () => void> = {
      open: () => { if (address) navigate(address); },
      window: () => { if (address) window.open(address, '_blank', 'noopener,popup,width=1280,height=720'); },
      snapshot: () => void saveSnapshot(camera),
      share: () => void saveSnapshot(camera, true),
      arrange: () => void enter(camera.id, true),
      hide: () => void setVisible(camera, false),
    };
    return tileEntries({
      opens: address !== null,
      picture: !gridRecorded && pictured.has(camera.id) && tileStates?.get(camera.id)?.tone === 'live',
      shares,
      admin: mayHide,
      writable,
    }).map((entry) => ({ ...entry, icon: ENTRY_ICONS[entry.id], run: run[entry.id] }));
  });

  /** The live picture on a tile at its stream's full size, saved as the camera screen saves one, or shared. */
  async function saveSnapshot(camera: { readonly id: string; readonly name: string }, share = false) {
    const bound = bind();
    const shot = await pictures?.snapshot(camera.id, $deviceSettings.snapshotBoxes, $deviceSettings.snapshotCameraText);
    if (!bound()) return;
    if (!shot) {
      notify('There is no picture to save right now. Try again when a picture is showing.', 5000);
      return;
    }
    const name = snapshotFileName(camera.name, shot.ptsUs, timeZone);
    if (share) {
      if (!await sharePicture(shot.blob, name) && bound()) notify('The picture could not be shared. Save a snapshot instead.', 5000);
      return;
    }
    saveBlob(shot.blob, name);
    notify(`Snapshot saved · ${name}`, 4000);
  }

  /** Hidden or shown on every device, as from Settings → Cameras; the tile goes or comes when the server's change arrives. */
  async function setVisible(camera: ListedCamera, visible: boolean) {
    const bound = bind();
    const outcome = await changeCameraState(session.client, camera.id, visible ? 'active' : 'hidden', $cameraVersions.get(camera.id));
    if (!bound()) return;
    if (outcome.kind === 'forbidden') void session.checkAccess();
    else if (outcome.kind === 'done') notify(visibilityChanged(camera.name, visible), 5000);
    else notify(outcome.line, 5000);
  }

  // While arranging a tile never opens; its size button opens and closes its picker.
  function onClickCapture(event: MouseEvent) {
    const target = event.target instanceof Element ? event.target : null;
    if (performance.now() < swallowClickUntil && target?.closest('a.tile')) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (!working) return;
    const sizeButton = target?.closest<HTMLElement>('[data-size]');
    if (sizeButton) {
      const id = sizeButton.dataset.size!;
      if (picker?.id === id) closePicker(false);
      else openPicker(id);
      return;
    }
    const tile = target?.closest<HTMLElement>('a.tile');
    if (!tile) return;
    event.preventDefault();
    // A click or tap on a tile chooses it (and focuses it, as the arrows would).
    chosen = tile.dataset.camera ?? null;
    tile.focus({ preventScroll: true });
  }

  // A press outside the picker closes it (the size buttons toggle it themselves).
  function onDocumentPointerDown(event: PointerEvent) {
    const target = event.target instanceof Element ? event.target : null;
    if (picker && !target?.closest('[data-span-picker], [data-size]')) closePicker(false);
  }

  function tileArrange(tile: { id: string; w: number; h: number; cs: number; rs: number }): TileArrange | null {
    if (!working) return null;
    const span = working.cols === 0 ? ONE : spanOf(working, tile.id);
    const moving = drag !== null && drag.kind === 'move' && drag.started && drag.id === tile.id;
    return {
      size: `${span.cs}×${span.rs}`,
      framed: working.cols !== 0 && framed(tile, pictureAspect(drawnHealth.get(tile.id)), minShown),
      dragging: moving,
      framing: drag !== null && drag.kind === 'frame' && drag.id === tile.id,
      target: drag !== null && drag.started && drag.over === tile.id,
      picking: picker?.id === tile.id,
      chosen: chosen === tile.id,
      dragAt: moving ? drag!.at : null,
    };
  }

  function tileFrame(id: string): FramePosition | null {
    if (arrangement?.kind !== 'layout') return null;
    if (working) return frameOf(working, id);
    return saved ? frameForCamera(saved, id) : null;
  }

  // ⌘ or Ctrl with the wheel up over a tile (or a trackpad's pinch, which comes as one) opens its camera zoomed in on the
  // point under the pointer, where the same scroll goes on (`ScrollOn`). Only where a click opens the camera; a plain
  // wheel scrolls the grid as ever.
  const tileWheel = new TileWheel();
  function onWheel(event: WheelEvent) {
    const zoomKey = event.ctrlKey || event.metaKey;
    const element = zoomKey && !working && event.target instanceof Element ? event.target.closest<HTMLElement>('a.tile[href]') : null;
    const id = element && !layerOpen() ? element.dataset.camera : undefined;
    const placed = arrangement?.tiles.find((tile) => tile.id === id);
    let under = null;
    if (element && placed) {
      // Else the browser zooms the page.
      event.preventDefault();
      const picture = pictureBox(placed.w, placed.h, { cs: placed.cs, rs: placed.rs }, tileFrame(placed.id), pictureAspect(drawnHealth.get(placed.id)), minShown);
      const { left, top } = element.getBoundingClientRect();
      under = { left, top, picture, part: shownPart(picture, placed.w, placed.h) };
    }
    const opening = tileWheel.wheel({ x: event.clientX, y: event.clientY, dy: event.deltaY, mode: event.deltaMode, zoomKey, t: event.timeStamp }, under);
    const address = opening && placed ? tileAddress(placed.id) : null;
    if (!opening || !placed || address === null) return;
    keepZoom(placed.id, opening);
    navigate(address);
  }
  $effect(() => {
    const element = area;
    element.addEventListener('wheel', onWheel, { passive: false });
    return () => element.removeEventListener('wheel', onWheel);
  });

  // The grid's keys (the key table's Grid section, `keys.ts`; `gridKeyAction`): A Arrange, T the all-cameras timeline,
  // Esc closes it, I the readout, B the boxes, W Fill or Whole, V Events, F full screen, 1 to 9 and 0 the first ten cameras in the order drawn. Never
  // while typing, with a modifier, held down, signed out, or with a sheet or menu open over the grid. While arranging
  // the keys are Arrange's (`arrangeKeyAction`).
  function onKeydown(event: KeyboardEvent) {
    lastPointer = 'key';
    const target = event.target instanceof Element ? event.target : null;
    if (working) {
      arrangeKey(event, target);
      return;
    }
    const action = gridKeyAction(event, target, {
      recorded: gridRecorded, eventSteps: eventSteps && overviewShown, signedIn: session.current.phase === 'signed-in', overviewPossible, overviewShown, hasTiles,
      events: $sessionEvents !== null, layer: layerOpen(), arranging: working !== null,
    });
    if (action === 'none') return;
    if (action === 'open') {
      openByKey(event);
      return;
    }
    event.preventDefault();
    if (action === 'arrange') void enter();
    else if (action === 'overview') setOverview(!overviewOpen);
    else if (action === 'overview-close') setOverview(false);
    else if (action === 'readout') readoutSwitch.set(!readoutSwitch.on);
    else if (action === 'boxes') deviceSettings.set('boxes', !$deviceSettings.boxes);
    else if (action === 'pictures') setPictures(pictureFit === 'fill' ? 'whole' : 'fill');
    else if (action === 'events') navigate('/events');
    else if (action === 'full-screen') toggleFullScreen();
    else if (action === 'play') toggleGridPlayback();
    else if (action === 'previous' || action === 'next') stepGrid(action);
  }

  // 1 to 9 and 0 open the first ten cameras in the order drawn.
  function openByKey(event: KeyboardEvent) {
    if (!arrangement) return;
    const id = cameraForKey(event.key, arrangement.tiles);
    const address = id === null ? null : tileAddress(id);
    if (address === null) return;
    event.preventDefault();
    navigate(address);
  }
</script>

<svelte:document onkeydown={onKeydown} onpointerdown={onDocumentPointerDown} />

<h1 class="visually-hidden">Cameras</h1>
{#if working}
  <ArrangeBar
    choices={barChoices}
    cols={working.cols}
    result={barResult}
    onCols={setColumns}
    pictures={draftPictures}
    onPictures={(next) => { draftPictures = next; }}
    onReset={() => { picker = null; working = resetWorking(ids); }}
    onCancel={() => leave(false)}
    onDone={() => leave(true)}
  />
{/if}
{#if signedIn && selectedUs !== null && !overviewShown && !working}
  <GridStrip {playing} steps={transport} onplay={toggleGridPlayback} onstep={stepGrid} onlive={() => seekGrid(null)} />
{/if}
<!-- The area takes the tiles' pointers for Arrange (a press held on a tile, a right-click, a drag); every one of them
     has a key as well (A, S, the arrows), and the tiles are the targets a screen reader meets. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="area"
  class:arranging={working !== null}
  class:edge={inset === 0}
  class:gutter={size.gutter}
  data-grid-area
  bind:this={area}
  onpointerdown={onPointerDown}
  onpointermove={onPointerMove}
  onpointerup={onPointerUp}
  onpointercancel={onPointerCancel}
  onlostpointercapture={(event) => { if (drag?.pointer === event.pointerId) endDrag(true); }}
  oncontextmenu={onContextMenu}
  onclickcapture={onClickCapture}
  onfocusin={(event) => { const id = working && focusedTile(event.target instanceof Element ? event.target : null); if (id) chosen = id; }}
  onscroll={() => { if (picker) closePicker(false); }}
>
  <div class="room-gauge" aria-hidden="true" bind:this={roomGauge}></div>
  {#if arrangement && arrangement.tiles.length}
    <div
      class="grid"
      data-grid
      data-arranging={working ? '' : undefined}
      data-kind={arrangement.kind}
      data-mode={arrangement.mode}
      data-cols={arrangement.cols}
      style:width="{arrangement.width}px"
      style:height="{arrangement.height}px"
      style:margin-top="{topOffset(arrangement, size.height, sheetMounted)}px"
    >
      {#each arrangement.tiles as tile, index (tile.id)}
        {@const camera = byId.get(tile.id)}
        {#if camera}
          <GridTile
            {camera}
            box={tile}
            numberKey={working ? null : numberKeyFor(index)}
            href={tileAddress(camera.id)}
            state={gridRecorded ? null : tileStates?.get(camera.id) ?? null}
            stale={!gridRecorded && staleSince !== null}
            activity={!gridRecorded && states && staleSince === null ? (activity.get(camera.id) ?? null) : null}
            {pictures}
            {archive}
            timeUs={tileTimeUs}
            scrubbing={previewTimeUs !== null}
            {playing}
            keepFrame={pausedAt !== null && selectedUs === pausedAt}
            player={players.has(camera.id)}
            subSize={drawnHealth.get(camera.id)?.streams.sub.probe}
            showRecordedStream={readoutOn && !working}
            {timeZone}
            streams={tileTimeUs === null ? 'waiting' : archiveStreams(camera.id, tileTimeUs)}
            {minShown}
            pictured={pictured.has(camera.id)}
            saved={signedIn && !gridRecorded ? $savedPictures.get(camera.id) ?? null : null}
            savedOld={isOld($savedPictures.get(camera.id)?.atMs ?? 0, now)}
            readout={!gridRecorded && !working && tileStates?.get(camera.id)?.tone === 'live' ? (figures?.tiles.get(camera.id) ?? null) : null}
            frame={tileFrame(camera.id)}
            aspect={pictureAspect(drawnHealth.get(camera.id))}
            lit={overviewShown && (overviewHover ?? steppedId) === camera.id}
            arrange={tileArrange(tile)}
            text={texts.get(camera.id) ?? null}
            health={drawnHealth.get(camera.id)?.streams}
            clockOffsetMs={session.clockOffsetMs()}
            talker={gridRecorded || working || staleSince !== null ? null : $talking.get(camera.id)?.name ?? null}
          />
        {/if}
      {/each}
    </div>
  {:else if empty?.kind === 'no-cameras'}
    <div class="empty">
      {#if empty.role === 'admin'}
        <p class="lead">No cameras yet.</p>
        <p>Add one in Settings → Cameras.</p>
        <a class="add" href="/settings/cameras">Add a camera</a>
      {:else}
        <p class="lead">No cameras are shared with you yet.</p>
        <p>Ask the owner.</p>
      {/if}
    </div>
  {:else if empty?.kind === 'none-active'}
    <div class="empty" data-grid-empty="none-active">
      <p class="lead">No cameras in the grid.</p>
      {#if empty.hidden.length}
        <p>Hidden cameras still record and open from here:</p>
        <ul class="hidden-cameras" data-grid-hidden-cameras>
          {#each empty.hidden as camera (camera.id)}
            {@const address = tileAddress(camera.id)}
            {#if address}
              <li><button type="button" class="hidden-camera" data-grid-hidden-camera={camera.id} onclick={() => navigate(address)}>{camera.name}</button></li>
            {/if}
          {/each}
        </ul>
      {:else if empty.allDisabled}
        <p>All cameras are disabled.</p>
      {/if}
      {#if empty.admin}<p class="empty-actions"><a class="settings" href="/settings/cameras">Settings → Cameras</a></p>{/if}
    </div>
  {/if}
  <!-- The grid's line: what Arrange, a snapshot or a change of visibility did. -->
  {#if notice && (hasTiles || empty)}
    <div class="notice-dock"><div class="notice" role="status" data-arrange-notice>{notice}</div></div>
  {/if}
</div>
{#if pickerProps && picker}
  {@const id = picker.id}
  <SpanPicker {...pickerProps} onPick={(span) => pickSpan(id, span)} onClose={() => closePicker(true)} />
{/if}
{#if tileMenu && menuCamera}
  {#key tileMenu}
    <ActionMenu label={menuCamera.name} items={menuItems} at={tileMenu.at} opener={tileElement(tileMenu.id)} onclose={() => { tileMenu = null; }} data-tile-menu={menuCamera.id} />
  {/key}
{/if}
{#if overviewShown && sheetMounted}
  <AllCamerasTimeline rows={stableRows} timeUs={gridTimeUs} {playing}
    steps={transport} onplay={toggleGridPlayback} onstep={stepGrid} onpause={pauseGrid} onseek={seekGrid} onpreview={(at) => { previewTimeUs = at; }}
    onhover={(id) => { overviewHover = id; }} onclose={() => setOverview(false)} />
{/if}

<style>
  .area {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-x: hidden;
    overflow-y: auto;
    padding: var(--sw-grid-gap);
  }

  /* Fill runs to the edges of the area. */
  .area.edge {
    padding: 0;
  }

  .area.gutter {
    scrollbar-gutter: stable;
  }

  /* Across the area inside its scrollbar, no height: what a scrollbar taking room narrows. */
  .room-gauge {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 0;
    pointer-events: none;
  }

  .empty {
    min-height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-2);
    padding: var(--sw-6);
    text-align: center;
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
  }

  .empty p {
    margin: 0;
  }

  .empty .lead {
    color: var(--sw-text);
    font-size: var(--sw-size-title);
    font-weight: var(--sw-weight-semibold);
  }

  .add {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--sw-hit-pointer);
    margin-top: var(--sw-5);
    padding: 0 var(--sw-6);
    border-radius: var(--sw-r-control);
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font-weight: var(--sw-weight-semibold);
    text-decoration: none;
    touch-action: manipulation;
  }

  .hidden-cameras {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--sw-2);
    margin: var(--sw-2) 0 0;
    padding: 0;
    list-style: none;
  }

  .hidden-camera {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    cursor: pointer;
    touch-action: manipulation;
  }

  /* A control with the keyboard's focus looks as it does under the pointer: never a ring. */

  .add:is(:hover, :focus-visible) {
    background: var(--sw-accent-hover);
  }

  .empty-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: var(--sw-4);
    margin-top: var(--sw-4) !important;
  }

  .settings {
    color: var(--sw-accent);
  }

  @media (pointer: coarse) {
    .add,
    .hidden-camera {
      min-height: var(--sw-hit-touch);
    }
  }

  .grid {
    position: relative;
    margin-left: auto;
    margin-right: auto;
  }

  /* What Arrange did on its own, what Done kept, or what a tile's menu did: a line at the bottom of what shows, for a moment. */
  .notice-dock {
    position: sticky;
    bottom: 0;
    z-index: 25;
    height: 0;
  }

  .notice {
    position: absolute;
    left: 50%;
    bottom: var(--sw-6);
    transform: translateX(-50%);
    padding: var(--sw-3) var(--sw-5);
    width: max-content;
    max-width: calc(100% - 2 * var(--sw-5));
    border-radius: var(--sw-r-panel);
    background: var(--sw-glass-strong);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong), var(--sw-shadow-panel);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    text-align: center;
    overflow-wrap: anywhere;
    pointer-events: none;
  }
</style>
