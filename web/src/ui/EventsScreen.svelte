<script module lang="ts">
  import type { DayCounts, IncidentHistory, Arrivals } from './events';
  import type { EventsBrowserList as BrowserList } from './events/browser-list';
  import type { SearchList } from './events/search-list';
  import type { SessionEvents } from './session';
  import { passFocus } from './pass-focus';

  /**
   * What the browser keeps for one sign-in while the person goes to a camera and back: its loaders (so the list and
   * the counts come back at once, without a request), how far the list was paged and where it was scrolled. The
   * loaders are the session's own (disposed at sign-out); a new sign-in has a new events handle and starts afresh.
   */
  type Kept = {
    readonly history: IncidentHistory;
    readonly strip: DayCounts;
    readonly checklist: DayCounts;
    readonly arrivals: Arrivals;
    readonly list: BrowserList;
    readonly search: SearchList;
    listKey: string;
    pages: number;
    scrollTop: number;
  };
  const kept = new WeakMap<SessionEvents, Kept>();
</script>

<script lang="ts">
  // The events browser at `/events`, laid out as the Mac app's: on the left a column with
  // the days and filters over the list of every chosen camera's events, and on the right, the full height, the picked
  // event playing in the camera's own view (CameraScreen, embedded: the same picture, timeline, recorded lane and marks
  // as the camera screen). On a phone the list fills the screen and a row opens the camera view at its event. The
  // filters and the picked event are in the address, written in place. The models are plain TypeScript:
  // events/browser.ts (filters, strip, words), events/browser-list.ts (the list), events/thumbs.ts (thumbnails).
  import { tick, untrack } from 'svelte';
  import { innerHeight } from 'svelte/reactivity/window';
  import type { IncidentItem } from '../lib/sw/api';
  import { cameraEventAddress, rowTarget } from './camera-event-route';
  import CameraScreen from './CameraScreen.svelte';
  import { CameraEar } from './camera-ear';
  import { hearingAllowed } from './camera-sound';
  import { RECORDED_SOUND_CAPABILITY, saveSound, someIn, soundsOf } from './recorded-sound';
  import EventRow from './EventRow.svelte';
  import EventRowMenu, { type OpenRowMenu } from './EventRowMenu.svelte';
  import { rowSaves, saveFrom, saveRow } from './event-row-menu';
  import { rowEvent, type EventPart, type ExportAbility } from './camera-save';
  import { SEND_A_LINK, sendsLinks, type ClipSource } from './clip-links';
  import SendLinkSheet from './SendLinkSheet.svelte';
  import EventsSearchField from './EventsSearchField.svelte';
  import EventSnapshot from './EventSnapshot.svelte';
  import { SETTINGS_CAMERAS } from './camera-page';
  import { thumbnailsFor } from './event-thumbs';
  import { diagnosticsOn, testHook } from '../test-hooks';
  import { coveredByLayer, holdTab, tabbable, inertOutside } from './modal-focus';
  import { layerOpen, plainEscape, typingIn } from './keys';
  import { EventLookup, LOOKUP_IDLE, type LookupState } from './event-lookup';
  import { placeIn, withPlace } from './events-place';
  import { foundLaterLine } from './events/found-later';
  import { latestIncident } from './events/live';
  import {
    buildEventRows,
    classNamesMap,
    classParents,
    daysEndingWith,
    newEventsText,
    noEventsMessage,
    rowDurationText,
    rowIndexOf,
    rowOpenTarget,
    type EventRow as EventRowModel,
    type EventSection,
  } from './events';
  import {
    BROWSER_CLASS_CHIPS,
    BROWSER_DAYS,
    browserIncidentFilter,
    camerasLabel,
    classesWords,
    daysWords,
    DAY_MODES,
    dayClickFor,
    cameraCounts,
    canPageWeek,
    canStepFrom,
    checklistCameras,
    checklistQuery,
    chooseAllDays,
    classChoices,
    detectionBanner,
    eventsPlainMotion,
    listPlainMotion,
    linkedEventDay,
    MOTION_CHIP,
    clearFilters,
    clickDay,
    filterBadge,
    filtersFromQuery,
    isDefaultFilters,
    knownFilters,
    listIdentity,
    playerCamera,
    listDays,
    noMatchesMessage,
    pageWeek,
    queryFromFilters,
    shiftDay,
    filtersToKeep,
    isBareEventsQuery,
    opensFresh,
    knownRemembered,
    sameRemembered,
    type RememberedFilters,
    stepDay,
    stripDays,
    stripTiles,
    summaryText,
    toggleCamera,
    toggleClass,
    totalOf,
    weekFor,
    withRememberedFilters,
    type BrowserFilters,
    type DayMode,
  } from './events/browser';
  import { EventsBrowserList } from './events/browser-list';
  import { resultDay, SEARCH_CAPABILITY, nothingFound, opensSearch, searchOf, searchSummary, similarOff, stillFilling, withSearch, type EventSearch } from './events/search';
  import { SearchList as Results, type SearchAsk, type SearchProblem } from './events/search-list';
  import { localDaySpan } from './timeline/days';
  import { classTotals, vehiclesText, vehicleTypesText } from './events/vehicle-types';
  import { deviceSettings } from './device-settings';
  import { ICONS } from './grid-icons';
  import { realClock } from './grid-pictures';
  import { currentLayout, watchLayout, type Layout } from './layout';
  import { warmRecordings } from '../lib/sw/media-proxy';
  import { pageVisible } from './page-visible';
  import { currentRoute, formatRoute, lastRouteChange, lastRouteWasArrival, navigate, replace, subscribeRoute, type EventsQuery, type Route, type RouteChange } from './router';
  import { useSession } from './session-context';
  import { streamFor } from './tile-state';
  import type { PlainMotionSetting } from './timeline/events';
  import { formatDayLabel, formatTime, localDayKeyOf } from './timeline/timezone';
  import { becameHidden, HIDDEN_MOTION_NOTE, hiddenMotionNoted, viewingKnown } from './viewing-rules';

  let { plainMotion: setting = 'faint' }: { plainMotion?: PlainMotionSetting } = $props();

  const SCROLL_TOP_THRESHOLD_PX = 20;
  const LOAD_MORE_MARGIN_PX = 200;
  const SKELETONS = 8;
  const SEARCH_PAGE_ROWS = 50;
  const SWIPE_PX = 60;
  const NOW_TICK_MS = 30_000;

  const session = useSession();
  const recorder = session.recorder;
  const catalog = session.catalog;
  const health = session.health;
  const goneCameras = session.goneCameras;
  const zones = session.zones;
  const footage = session.footage;
  const sessionEvents = session.events;
  const viewingItem = session.viewing;
  const serverNow = () => session.serverNowUs();

  let route = $state<Route>(currentRoute());
  $effect(() => subscribeRoute((next, change) => onRoute(next, change)));
  let layout = $state<Layout>(currentLayout());
  $effect(() => watchLayout((next) => { layout = next; }));
  // A clip is about to be picked: its socket is made ready on arrival here, and again as the pointer goes over the list.
  warmRecordings();
  let warmedAt = performance.now();
  function warm() {
    if (performance.now() - warmedAt < 5_000) return;
    warmedAt = performance.now();
    warmRecordings();
  }
  const compact = $derived(layout.compact);

  // Server time for today, the day labels and the counting length of active events: every 30 s is enough for the
  // first two; active rows count each second in the row itself.
  let nowUs = $state(serverNow());
  $effect(() => {
    if (!pageVisible()) return;
    nowUs = serverNow();
    const timer = setInterval(() => { nowUs = serverNow(); }, NOW_TICK_MS);
    return () => clearInterval(timer);
  });
  let activeNowUs = $state(serverNow());

  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const today = $derived(localDayKeyOf(nowUs, zone));
  /** The server can search now. It comes and goes while the server runs (its setting, or the model arriving). */
  const searchable = $derived($recorder?.info.capabilities.includes(SEARCH_CAPABILITY) ?? false);
  // Where it can't, a search in the address is as if it weren't there, days included, and the event playing plays on.
  const query = $derived<EventsQuery>(route.screen !== 'events' ? {} : searchable ? route.query : withSearch(route.query, null));
  const searchKey = $derived(JSON.stringify(searchOf(query)));
  const search = $derived<EventSearch | null>(JSON.parse(searchKey));
  const searching = $derived(search !== null);
  const asked = $derived(filtersFromQuery(query, today));
  // The server's plain motion setting once it is known; until then a Motion link keeps its filter.
  const settingKnown = $derived(viewingKnown($recorder?.info, $viewingItem));
  const plainMotion = $derived(eventsPlainMotion(setting, settingKnown, asked));
  /** The list's own: Listed for a Motion bookmark unless plain motion is Hidden. */
  const listMotion = $derived(listPlainMotion(setting, settingKnown, asked));
  const choices = $derived(classChoices($recorder?.info.classes, listMotion));
  // The cameras this person may play back (the checklist offers no other), current ones and Disabled ones apart.
  const offered = $derived(checklistCameras($catalog ?? [], $recorder?.session ?? null));
  const cameras = $derived(offered.current);
  const disabledCameras = $derived(offered.disabled);
  const disabledIds = $derived(new Set(disabledCameras.map((camera) => camera.id)));
  const cameraNames = $derived(new Map([...cameras, ...disabledCameras].map((camera) => [camera.id, camera.name])));
  const admin = $derived($recorder?.session.role === 'admin');
  const cameraIds = $derived($catalog && $recorder ? new Set(cameraNames.keys()) : null);

  const filters = $derived(knownFilters(asked, choices, cameraIds));
  const selectedId = $derived(query.ev ?? null);
  // Cameras that left the catalog during this sign-in are left out of the rows and counts at once (`removed`).
  const filter = $derived(browserIncidentFilter(filters, choices, listMotion, $goneCameras));
  const days = $derived(listDays(filters, today));
  const listKey = $derived(search ? `${searchKey}|${listIdentity(filter, days)}` : listIdentity(filter, days));
  const windowDays = $derived(daysEndingWith(today, BROWSER_DAYS));

  /** Writes the filters (and the picked event) to the address in place: back leaves the browser in one step. */
  function write(next: BrowserFilters, ev: string | null = selectedId, keepState = false, from: EventsQuery = query) {
    go(() => replace({ screen: 'events', query: queryFromFilters(next, today, ev, from) }, { keepState }));
  }
  /** Words typed in the field, in place; null ends the search, and the days are what they were before it. */
  function searchFor(words: string | null) {
    if (scrollEl) scrollEl.scrollTop = 0;
    release();
    data?.search.cancelPendingStep();
    const next = withSearch(query, words === null ? null : { kind: 'words', words });
    write(filtersFromQuery(next, today), selectedId, false, next);
  }
  /** Find similar, for the event a row shows the picture of. A new entry, so Back is what was here before. */
  function findSimilar(item: IncidentItem) {
    // The pick that opened the player wrote this entry without the list's place.
    remember();
    writePlace();
    likeItem = item;
    const next = withSearch(query, { kind: 'like', id: item.id });
    go(() => navigate({ screen: 'events', query: queryFromFilters(filtersFromQuery(next, today), today, selectedId, next) }));
    if (scrollEl) scrollEl.scrollTop = 0;
  }
  /**
   * Every change of address the screen makes itself goes through here, so the hold for kept cameras (below) can tell
   * its own changes, which it carries on through, from anyone else's, which end it.
   */
  function go(change: () => void) {
    const was = ownChange;
    ownChange = true;
    try {
      change();
    } finally {
      ownChange = was;
    }
    heldAddress = formatRoute(currentRoute());
  }
  // Classes and cameras this server does not know are taken out of the address (in place: the entry's own state stays).
  $effect(() => {
    if (filters !== asked) untrack(() => write(filters, selectedId, true));
  });

  // The class and camera filters are kept between visits, per device ("Compound filters"). A bare
  // /events opens with the kept ones, on today (the days are not kept), when the screen is opened fresh: the Events tab or
  // a link in the app, or a page opened by address. Back and Forward, a reload, and an entry that holds the list's place
  // keep the address as it was, and an address that names days, a class, a camera or an event is its own.
  // Kept cameras are asked for only once the catalog and this person's grants say they exist and are theirs: until
  // then the list is held (it is not loaded at all) rather than shown unfiltered and narrowed after, and the hold ends
  // with the person's first change of filters, a move to another address, or a few seconds' wait (nothing is then
  // written to what is kept).
  const HOLD_MS = 4_000;
  const grants = session.grants;
  // The hold belongs to the history entry it was made for: any change of address that is not its own (a Back or Forward,
  // a push, a replace to anything, whatever its query holds) ends it.
  let holding = $state(false);
  let waitingCams: readonly string[] = [];
  let ownChange = false;
  /** The address the hold was made for, or last moved to by the screen itself: a change to the same address changes nothing. */
  let heldAddress = '';
  function release() {
    holding = false;
    waitingCams = [];
  }
  function openWithRemembered() {
    if (route.screen !== 'events' || !isBareEventsQuery(route.query)) return;
    const kept = deviceSettings.current;
    const known = $recorder
      ? knownRemembered({ classes: kept.eventsClasses, cams: kept.eventsCameras }, $recorder.info.classes, setting, settingKnown, cameraIds)
      : { classes: kept.eventsClasses, cams: [] };
    const catalogIn = cameraIds !== null && $grants.ready;
    if (!catalogIn && kept.eventsCameras.length) {
      waitingCams = kept.eventsCameras;
      holding = true;
    }
    const opened = withRememberedFilters(route.query, { classes: known.classes, cams: catalogIn ? known.cams : [] });
    heldAddress = formatRoute(route);
    if (opened === route.query) return;
    go(() => replace({ screen: 'events', query: opened }, { keepState: true }));
    route = currentRoute();
  }
  let opened = false;
  $effect.pre(() => {
    if (opened || route.screen !== 'events') return;
    opened = true;
    untrack(() => {
      const navigation = (performance.getEntriesByType('navigation')[0] as PerformanceNavigationTiming | undefined)?.type;
      if (opensFresh(lastRouteChange(), navigation, history.state, lastRouteWasArrival())) openWithRemembered();
    });
  });
  // The Events tab pressed on the Events screen (a link, or another list's address): the screen stays, and opens fresh.
  function onRoute(next: Route, change: RouteChange) {
    route = next;
    // Back or Forward to another list of this screen (the one Find similar was pressed on): it has its place in its entry.
    if (change === 'pop' && next.screen === 'events' && data) placeFor = data;
    // The same address again (the Events tab pressed where it is) changes nothing, and the hold goes on.
    if (holding && !ownChange && (change === 'pop' || formatRoute(next) !== heldAddress)) release();
    if (change === 'push' && opened && next.screen === 'events') {
      openWithRemembered();
      // The screen stays mounted when a hold starts here, from another Events address: what its loaders hold is not
      // this query, so they are paused as they are on mounting (they are resumed when the hold is over).
      if (holding && data) for (const loader of [data.history, data.strip, data.checklist]) loader.pause();
    }
  }
  $effect(() => {
    if (!holding) return;
    const timer = setTimeout(release, HOLD_MS);
    return () => clearTimeout(timer);
  });
  // The catalog and the grants are in: the kept cameras they confirm go into the address, and the list loads once.
  $effect(() => {
    if (!holding || !cameraIds || !$recorder || !$grants.ready) return;
    const confirmed = waitingCams.filter((id) => cameraIds.has(id));
    untrack(() => {
      release();
      if (confirmed.length && !asked.cams.length && !query.ev) write({ ...asked, cams: [...confirmed].sort() }, selectedId, true);
    });
  });
  /** Keeps the classes and cameras the person chose. */
  function keepFilters(kept: RememberedFilters) {
    const now = deviceSettings.current;
    if (sameRemembered(kept, { classes: now.eventsClasses, cams: now.eventsCameras })) return;
    deviceSettings.set('eventsClasses', [...kept.classes]);
    deviceSettings.set('eventsCameras', [...kept.cams]);
  }
  // A kept class or camera that no longer exists, or that this person cannot play back, is dropped from what is kept as
  // well, once the server's classes, its plain motion setting and the catalog are in (the address loses it by `knownFilters`).
  $effect(() => {
    if (!$recorder || !cameraIds || !settingKnown) return;
    const classes = $recorder.info.classes;
    const known = knownRemembered({ classes: untrack(() => deviceSettings.current.eventsClasses), cams: untrack(() => deviceSettings.current.eventsCameras) }, classes, setting, settingKnown, cameraIds);
    untrack(() => keepFilters(known));
  });

  // A step (Next or ↓ waiting for a page) belongs to the event it was made from: another event selected, the player
  // closed, or the layout taking it away (a phone's has none) leaves nothing to step from, so it is let go (the step's
  // own pick has already used it).
  $effect(() => {
    void selectedId;
    void compact;
    untrack(() => { data?.list.cancelPendingStep(); data?.search.cancelPendingStep(); });
  });

  // The loaders, kept per sign-in (see `kept`).
  let data = $state.raw<Kept | null>(null);
  const thumbs = $derived(thumbnailsFor($sessionEvents, session.client.origin));
  type ListView = {
    readonly rows: readonly EventRowModel[];
    readonly sections: readonly EventSection[];
    readonly loading: boolean;
    readonly loadingMore: boolean;
    readonly canLoadMore: boolean;
    readonly complete: boolean;
    readonly error: boolean;
    readonly failing: boolean;
    readonly heldUntil: number | null;
    readonly newEventCount: number;
    readonly hasActive: boolean;
  };
  const NO_LIST: ListView = {
    rows: [], sections: [], loading: true, loadingMore: false, canLoadMore: false, complete: false, error: false, failing: false, heldUntil: null,
    newEventCount: 0, hasActive: false,
  };
  let listView = $state.raw<ListView>(NO_LIST);
  type SearchView = ListView & { readonly total: number | null; readonly searchedFromUs: number | null; readonly problem: SearchProblem | null; readonly current: boolean };
  // Where the days and the classes would leave the results no room for three rows, they fold away behind a button while
  // a search is on, as in the apps (`EventSearchRoom`).
  const FOLD_BELOW_PX = 580;
  const cramped = $derived(searching && (layout.short || (compact && (innerHeight.current ?? FOLD_BELOW_PX) < FOLD_BELOW_PX)));
  let unfolded = $state(false);
  $effect(() => {
    void searchKey;
    void layout;
    unfolded = false;
  });
  const folded = $derived(cramped && !unfolded);
  let searchView = $state.raw<SearchView>({ ...NO_LIST, total: null, searchedFromUs: null, problem: null, current: false });
  /** What the list shows: the events, or what a search found. */
  const view = $derived<ListView>(searching ? searchView : listView);
  let stripCounts = $state.raw<ReadonlyMap<string, { count: number; by_class: Record<string, number>; by_type?: Record<string, number> | null; by_camera: Record<string, number> }>>(new Map());
  let checklistCounts = $state.raw<ReadonlyMap<string, { count: number; by_camera: Record<string, number> }>>(new Map());
  let restoreScroll = $state<number | null>(null);
  /** A list shown without anything kept in memory for it: its place is looked for in the history entry once the sign-in is known. */
  let placeFor = $state.raw<Kept | null>(null);
  const principal = $derived($recorder?.session?.principal_id ?? null);

  $effect(() => {
    const events = $sessionEvents;
    if (!events) {
      data = null;
      listView = NO_LIST;
      return;
    }
    let made = kept.get(events);
    if (!made) {
      const history = events.history();
      const arrivals = events.arrivals();
      made = {
        history,
        arrivals,
        strip: events.dayCounts(),
        checklist: events.dayCounts(),
        list: new EventsBrowserList({
          live: events.live, history, arrivals, nowUs: serverNow,
          classes: untrack(() => $recorder?.info.classes), zones: untrack(() => $zones),
        }),
        search: events.own(new Results({
          fetch: (ask, signal) => session.client.searchIncidents(ask, signal), timeZone: () => events.live.timeZone, live: events.live,
          onUnavailable: () => void session.refreshInfo(), clock: realClock,
        })),
        listKey: '', pages: 1, scrollTop: 0,
      };
      kept.set(events, made);
    }
    const mine = made;
    // On screen its loaders ask; off it they wait, keeping what they have.
    // (While the kept cameras are held, nothing asks: what a loader kept from the last visit is not this one's query.)
    if (!untrack(() => holding)) for (const loader of [mine.history, mine.strip, mine.checklist]) loader.resume();
    // Back from the camera view to the same list: the same extent, and the same place once it is drawn. When this page
    // has nothing kept for it (it was loaded again: a reload of the camera, then Back), the entry's own state may.
    if (mine.listKey === untrack(() => listKey)) {
      restoreScroll = mine.scrollTop;
      if (!untrack(() => holding || searching)) mine.list.setQuery({ filter: untrack(() => filter), days: untrack(() => days) }, mine.pages);
    } else {
      placeFor = mine;
    }
    const syncList = () => {
      const list = mine.list;
      listView = {
        rows: list.rows, sections: list.sections, loading: list.loading, loadingMore: list.loadingMore,
        canLoadMore: list.canLoadMore, complete: list.complete, error: list.error, failing: list.failing, heldUntil: list.heldUntil,
        newEventCount: list.newEventCount, hasActive: list.hasActive,
      };
    };
    const syncSearch = () => {
      const found = mine.search;
      searchView = {
        rows: found.rows, sections: found.sections, loading: found.waiting, loadingMore: found.loadingMore,
        canLoadMore: found.canLoadMore, complete: found.current && !found.canLoadMore && !found.loadingMore, error: found.moreFailed || found.problem !== null,
        failing: false, heldUntil: null, newEventCount: 0, hasActive: found.hasActive,
        total: found.current ? found.total : null, searchedFromUs: found.searchedFromUs, problem: found.problem, current: found.current,
      };
    };
    const syncStrip = () => { stripCounts = mine.strip.days; };
    const syncChecklist = () => { checklistCounts = mine.checklist.days; };
    const unsubs = [mine.search.subscribe(syncSearch), mine.list.subscribe(syncList), mine.strip.subscribe(syncStrip), mine.checklist.subscribe(syncChecklist)];
    syncList();
    syncSearch();
    syncStrip();
    syncChecklist();
    data = mine;
    return () => {
      for (const unsub of unsubs) unsub();
      // The list's key and place were kept as they changed (`remember`): by now the address and the page are the next screen's.
      mine.pages = mine.list.pageCount;
      mine.list.setScrolledDown(false);
      mine.list.cancelPendingStep();
      mine.search.cancelPendingStep();
      mine.checklist.setQuery(checklistQuery(false, {}, []));
      for (const loader of [mine.history, mine.strip, mine.checklist]) loader.pause();
      data = null;
    };
  });
  $effect(() => {
    data?.list.setTables($recorder?.info.classes, $zones);
    data?.search.setTables($recorder?.info.classes, $zones);
  });
  // The seconds left of the server’s Retry-After, counting down on Retry now, on the loaders’ clock
  // (the session’s, performance.now()).
  let heldLeft = $state(0);
  $effect(() => {
    const until = listView.heldUntil;
    if (until === null) {
      heldLeft = 0;
      return;
    }
    const tick = () => { heldLeft = Math.max(0, Math.ceil((until - performance.now()) / 1_000)); };
    tick();
    const timer = setInterval(tick, 250);
    return () => clearInterval(timer);
  });
  $effect(() => {
    const target = data;
    // During a search the list behind it stays as it was, for when the search ends.
    if (!target || holding || searching) return;
    const next = { filter, days };
    untrack(() => target.list.setQuery(next));
  });
  const ask = $derived.by<SearchAsk | null>(() => {
    if (!search) return null;
    const from = localDaySpan(days[days.length - 1], zone), to = localDaySpan(days[0], zone);
    return { search, filter, days, startUs: from.startUs, endUs: to.endUs, gaps: shiftDay(days[days.length - 1], days.length - 1) !== days[0] };
  });
  $effect(() => {
    const target = data, next = ask;
    if (target && !holding) untrack(() => target.search.setAsk(next));
  });
  // Whether the server can search is read again as the screen opens, and every few minutes while it shows, as the apps do.
  const INFO_EVERY_MS = 300_000;
  $effect(() => {
    if (!pageVisible() || !$sessionEvents) return;
    void session.refreshInfo();
    const timer = setInterval(() => void session.refreshInfo(), INFO_EVERY_MS);
    return () => clearInterval(timer);
  });
  $effect(() => { if (!holding) data?.strip.setQuery({ filter, days: windowDays }); });
  // The hold over, the loaders ask again, and only now: after the effects above have given them the query the hold ended
  // on, so nothing is asked for what an earlier visit left in them.
  $effect(() => {
    if (holding) return;
    const target = data;
    if (target) for (const loader of [target.history, target.strip, target.checklist]) loader.resume();
  });

  // What is open over the list, one at a time: the Filters panel (under its button, or a bottom sheet on a phone), whose
  // camera counts for the chosen days and classes are asked for only while it is open, or the day menu.
  let open = $state<'filters' | 'days' | null>(null);
  /** A bottom sheet on a phone, held sideways too, and in a window too short for the panel under its button. */
  const filtersInSheet = $derived(compact || layout.short);
  /** Filters opened with C starts on its cameras; from its button, on its first control. */
  let onCameras = false;
  function focusInside(layer: HTMLElement) {
    const first = open === 'days' ? '[aria-checked="true"]' : onCameras ? '[data-camera-option]' : null;
    (first ? layer.querySelector<HTMLElement>(first) : tabbable(layer)[0])?.focus();
  }
  // The phone's filter sheet is modal: the screen and the frame's bars behind it are inert, focus goes into it and
  // stays there, and comes back to the Filters button when it closes, however it was opened (a click in WebKit
  // leaves the button unfocused, and the C key opens it from anywhere).
  let sheetLayer: HTMLElement | undefined = $state();
  let filtersButton: HTMLButtonElement | undefined = $state();
  let daysButton: HTMLButtonElement | undefined = $state();
  $effect(() => {
    const layer = sheetLayer;
    if (!layer) return;
    const restore = inertOutside(layer);
    const sheet = layer.querySelector<HTMLElement>('[data-filter-sheet]');
    if (sheet) untrack(() => focusInside(sheet));
    return () => {
      restore();
      const back = untrack(() => filtersButton);
      if (back?.isConnected) back.focus({ preventScroll: true });
    };
  });
  // The checklist's counts are asked for only while it is shown (a change of layout closes it and pauses it too): hidden, its query has no day and asks nothing, and what was out is
  // let go. Leaving the screen does the same (below).
  $effect(() => { if (!holding) data?.checklist.setQuery(checklistQuery(open === 'filters' && !searching, filter, days)); });
  // The counts are of all events, so they are hidden during a search.
  const perCamera = $derived(searching ? null : cameraCounts(days, checklistCounts));
  const total = $derived(searching ? (search?.kind === 'like' ? null : searchView.total) : totalOf(days, stripCounts));
  const allTotal = $derived(totalOf(windowDays, stripCounts));
  const inWords = $derived({
    classes: filters.classes.length ? classesWords(filters.classes, choices) : '', cameras: camerasLabel(filters.cams, cameraNames), days: daysWords(filters, zone, nowUs),
  });
  const summary = $derived(search ? searchSummary(search, total, inWords.classes, inWords.cameras, inWords.days)
    : summaryText(total, filters, choices, cameraNames, zone, nowUs));
  const narrowed = $derived(searching || !isDefaultFilters(filters, today));
  const nothing = $derived(search ? nothingFound(search, inWords.classes, filters.cams.length ? inWords.cameras : '', inWords.days) : null);
  const filling = $derived(ask && searchView.current ? stillFilling(searchView.searchedFromUs, ask.startUs, nowUs, zone) : null);

  // The day strip: a week at a time on a wide screen (the arrows and a sideways swipe page it), all 30 days
  // scrolling sideways on a phone. It follows the chosen days to their week.
  let weekEnd = $state(untrack(() => today));
  /** The day a range grows from, and the chosen days it was clicked in: it goes with any change of them made elsewhere. */
  let anchor: { readonly day: string | null; readonly days: string } | null = null;
  const daysKey = $derived(String(filters.days));
  // Only a change of the chosen days moves the week: one the person paged to stays through any other change.
  $effect(() => {
    if (anchor?.days !== daysKey) anchor = null;
    untrack(() => { weekEnd = weekFor(weekEnd, filters, today); });
  });
  const tiles = $derived(stripTiles(stripDays(weekEnd, today, compact), filters, stripCounts, today, zone, nowUs));
  // The kinds behind the Vehicles count, while the counts hold every vehicle: with no class chosen, or Vehicles among
  // them. Any other choice (People) counts only the vehicles that came with it, so no Vehicles figure is given.
  const countsVehicles = $derived(!searching && (!filters.classes.length || filters.classes.includes('vehicle')));
  const typeNames = $derived(classNamesMap($recorder?.info.classes));
  const typeParents = $derived(classParents($recorder?.info.classes));
  const chosenCounts = $derived(classTotals(days, stripCounts));
  const vehiclesHint = $derived(countsVehicles && chosenCounts ? vehiclesText(chosenCounts, typeNames, typeParents) : null);
  const dayVehicles = $derived(new Map(!countsVehicles ? [] : tiles.flatMap(({ key }) => {
    const counts = stripCounts.get(key);
    const text = counts ? vehiclesText(counts, typeNames, typeParents) : null;
    return text ? [[key, text] as const] : [];
  })));
  // Beside the summary when Vehicles alone is chosen, where the summary's number is the Vehicles count.
  const vehicleTypes = $derived(filters.classes.length === 1 && countsVehicles && chosenCounts
    ? vehicleTypesText(chosenCounts.by_type, typeNames, typeParents) : null);
  /** What a plain click on a day does, from the calendar menu (wide screens). */
  let dayMode = $state<DayMode>('single');
  function onDayClick(event: MouseEvent, day: string) {
    const held = { shift: event.shiftKey, toggle: event.metaKey || event.ctrlKey };
    // A phone has no menu to see or change the mode with.
    const result = clickDay(filters, anchor?.day ?? null, day, dayClickFor(compact ? 'single' : dayMode, held));
    anchor = { day: result.anchor, days: String(result.filters.days) };
    changeFilters(result.filters);
  }
  function chooseDayMode(mode: DayMode) {
    dayMode = mode;
    anchor = null;
    closePopover();
  }
  let stripEl: HTMLElement | undefined = $state();
  let swipeX: number | null = null;
  function onStripDown(event: PointerEvent) {
    swipeX = event.pointerType !== 'mouse' && !compact ? event.clientX : null;
  }
  function onStripUp(event: PointerEvent) {
    if (swipeX === null) return;
    const dx = event.clientX - swipeX;
    swipeX = null;
    if (Math.abs(dx) > SWIPE_PX) weekEnd = pageWeek(weekEnd, dx > 0 ? -1 : 1, today);
  }
  // On a phone the strip starts at today, its right end.
  $effect(() => {
    if (!compact || !stripEl) return;
    const el = stripEl;
    void tick().then(() => { el.scrollLeft = el.scrollWidth; });
  });

  /** A change of filters; `clearing` for Clear, which also forgets what was remembered. */
  function changeFilters(next: BrowserFilters, clearing = false, from: EventsQuery = query) {
    if (scrollEl) scrollEl.scrollTop = 0;
    release();
    // Only a choice of classes or cameras is remembered: a change of days, on a link's own filters or not, is not.
    const choice = filtersToKeep(filters, next, clearing);
    if (choice) keepFilters(choice);
    write(next, selectedId, false, from);
  }
  /** Clear (X): everything back to today and all, a search ended, and a click on a day back to choosing that day. */
  function clearAll() {
    dayMode = 'single';
    weekEnd = today;
    changeFilters(clearFilters(today), true, {});
  }

  // The list, or what a search found.
  const shownList = () => (searching ? data?.search : data?.list);
  let scrollEl: HTMLDivElement | undefined = $state();
  $effect(() => {
    void view.rows;
    const el = scrollEl;
    if (restoreScroll === null || !el || view.loading || (searching && !searchView.current)) return;
    const top = restoreScroll;
    // Pages still coming in: wait until they are drawn, unless the rows already reach the place.
    void tick().then(() => {
      if (restoreScroll !== top) return;
      if (view.loadingMore && el.scrollHeight - el.clientHeight < top) return;
      restoreScroll = null;
      el.scrollTop = top;
    });
  });
  $effect(() => {
    const mine = data;
    const who = principal;
    if (!mine || !who || placeFor !== mine) return;
    untrack(() => {
      placeFor = null;
      const place = placeIn(history.state, who, listKey);
      if (!place) return;
      restoreScroll = place.scrollTop;
      if (ask) mine.search.setAsk(ask, { rows: (place.pages - 1) * SEARCH_PAGE_ROWS + 1 });
      else mine.list.setQuery({ filter, days }, place.pages);
    });
  });
  /** Keeps which list this is and where it is scrolled while it is on screen, for coming back to it. */
  function remember() {
    if (!data || route.screen !== 'events') return;
    data.listKey = listKey;
    data.scrollTop = scrollEl?.scrollTop ?? 0;
    schedulePlace();
  }
  // The same place written into this entry's history state (for Back after the page is loaded again), a moment after
  // the last change (browsers limit how often history may be written), and at once before anything can leave the entry:
  // any click (a row, a link, a tab) and opening the camera from the keyboard. Nothing is written while a place is
  // still to be restored, or once the address is another screen's.
  let placeTimer: ReturnType<typeof setTimeout> | null = null;
  function schedulePlace() {
    if (placeTimer !== null) clearTimeout(placeTimer);
    placeTimer = setTimeout(writePlace, 250);
  }
  function writePlace() {
    if (placeTimer !== null) clearTimeout(placeTimer);
    placeTimer = null;
    const who = principal;
    if (!data || !who || restoreScroll !== null || placeFor !== null || currentRoute().screen !== 'events') return;
    const place = { principal: who, key: data.listKey, pages: searching ? Math.max(1, Math.ceil(data.search.rows.length / SEARCH_PAGE_ROWS)) : data.list.pageCount, scrollTop: data.scrollTop };
    try {
      history.replaceState(withPlace(history.state, place), '');
    } catch {
      // A browser refusing to write history loses only the place after a reload.
    }
  }
  function flushPlace() { if (placeTimer !== null) writePlace(); }
  $effect(() => () => {
    if (placeTimer !== null) clearTimeout(placeTimer);
    placeTimer = null;
  });
  $effect(() => {
    void listKey;
    void data;
    untrack(remember);
  });
  function onScroll() {
    remember();
    if (!scrollEl || !data) return;
    if (!searching) data.list.setScrolledDown(scrollEl.scrollTop > SCROLL_TOP_THRESHOLD_PX);
    if (view.canLoadMore && scrollEl.scrollTop + scrollEl.clientHeight >= scrollEl.scrollHeight - LOAD_MORE_MARGIN_PX) shownList()?.loadMore();
  }
  // Pages on while the rows do not fill the box.
  $effect(() => {
    void view.rows;
    const el = scrollEl;
    const list = shownList();
    if (!view.canLoadMore || !el || !list) return;
    const frame = requestAnimationFrame(() => {
      if (el.clientHeight > 0 && el.scrollTop + el.clientHeight >= el.scrollHeight - LOAD_MORE_MARGIN_PX) list.loadMore();
    });
    return () => cancelAnimationFrame(frame);
  });
  function onRevealClick() {
    if (scrollEl) scrollEl.scrollTop = 0;
    data?.list.revealNewEvents();
  }
  // Active rows count up once a second, only while one is shown.
  $effect(() => {
    if (!(view.hasActive || selectedRow?.active) || !pageVisible()) return;
    activeNowUs = serverNow();
    const timer = setInterval(() => { activeNowUs = serverNow(); }, 1_000);
    return () => clearInterval(timer);
  });

  // The picked event: from a row, from ↑ ↓, or from the address (a reload or a shared link asks the server for it).
  // It belongs to the sign-in it was picked under: when the session ends nothing picked is kept, and after the next
  // sign-in (another account, or the same one at the sheet) an event in the address is asked for again under it, so
  // what shows is only what that person may see.
  let selected = $state.raw<IncidentItem | null>(null);
  let pickCount = $state(0);
  // The event in the address while it is not in the list, looked up under this sign-in (EventLookup): being asked
  // for, asked again after a failure that may pass, or refused (gone, or not this person's to play). A row picked
  // meanwhile wins.
  let lookup = $state.raw<EventLookup | null>(null);
  let lookupState = $state.raw<LookupState>(LOOKUP_IDLE);
  $effect(() => {
    const events = $sessionEvents;
    selected = null;
    if (!events) return;
    const made = new EventLookup({
      fetch: (id, signal) => session.client.incident(id, signal),
      clock: realClock,
      onChange: (state) => {
        lookupState = state;
        // The player's own pick is gone or not this person's: the player's missing state, for that pick.
        if (state.kind === 'missing' && adopting === state.id) {
          adopting = null;
          selected = null;
        }
        if (state.kind === 'found' && untrack(() => selectedId) === state.id) {
          selected = state.item;
          // One the player opened itself (a mark on its track) is playing already.
          if (adopting === state.id) {
            adopting = null;
            return;
          }
          resumeAt = null;
          pickCount++;
          // A link to an earlier day's event (a notification) opens on that day, with its row in the list; one behind
          // the list's first page is paged on to.
          const day = untrack(() => linkedEventDay(query, state.item, zone, today));
          if (day) untrack(() => write({ ...filters, days: [day] }, state.id));
          if (!untrack(() => searching)) untrack(() => data?.list.findIncident(state.item));
        }
      },
    });
    lookup = made;
    return () => {
      made.dispose();
      lookup = null;
      lookupState = LOOKUP_IDLE;
    };
  });
  $effect(() => {
    const finder = lookup;
    const id = selectedId;
    if (!finder) return;
    if (!id) {
      selected = null;
      finder.want(null);
      return;
    }
    if (untrack(() => selected?.id) === id) {
      finder.want(null);
      return;
    }
    const member = untrack(() => listMember(id));
    if (member) {
      finder.want(null);
      selected = member;
      resumeAt = null;
      pickCount++;
      return;
    }
    // While the player's own pick is looked up, the player stays as it is.
    if (untrack(() => adopting) !== id) selected = null;
    finder.want(id);
  });
  /**
   * An event the player opened itself, from a mark on its track: it plays already, so the browser only selects it (the
   * row's highlight, the address, where ↑ ↓ start from) and does not open it again. One the list does not hold
   * (another class, or a day not shown) is asked for, and taken as it is when it comes.
   */
  let adopting: string | null = null;
  function pickedInPlayer(event: { readonly id: string }) {
    // Each pick supersedes one still being asked for: its reply is dropped (the address no longer names it).
    adopting = null;
    shownList()?.cancelPendingStep();
    const member = listMember(event.id);
    if (member) selected = member;
    else if (event.id !== selected?.id) adopting = event.id;
    write(filters, event.id);
  }
  // The event Find similar goes by, for the field's words and picture: at hand when it was pressed here, else asked for.
  let likeItem = $state.raw<IncidentItem | null>(null);
  // It is of whoever was signed in when it was read.
  $effect(() => {
    void $sessionEvents;
    likeItem = null;
  });
  $effect(() => {
    const id = search?.kind === 'like' ? search.id : null;
    if (!$sessionEvents || !id || untrack(() => likeItem?.id) === id) return;
    const finder = new EventLookup({
      fetch: (each, signal) => session.client.incident(each, signal), clock: realClock,
      onChange: (state) => { if (state.kind === 'found') likeItem = state.item; },
    });
    finder.want(id);
    return () => finder.dispose();
  });
  const like = $derived.by(() => {
    if (search?.kind !== 'like') return null;
    const item = likeItem?.id === search.id ? likeItem : null;
    const row = item && buildEventRows([item], { timeZone: zone, classes: $recorder?.info.classes, zones: $zones })[0];
    return { item, text: row ? `Like ${row.headline}, ${row.timeText}` : 'Like this event' };
  });
  let field: ReturnType<typeof EventsSearchField> | undefined = $state();
  /** Return in the field: the keys are the screen's again, as when it opens; on a phone the keyboard goes. */
  function toResults() {
    (document.activeElement as HTMLElement | null)?.blur();
  }

  /** The incident `id` as the list holds it now: a member of one of its rows (a grouped row holds several). */
  function listMember(id: string): IncidentItem | null {
    const rows = view.rows;
    const row = rows[rowIndexOf(rows, id)];
    return row?.members.find((member) => member.id === id) ?? null;
  }
  // The incident's newer state (an active event that ended) without opening it again.
  $effect(() => {
    const id = selected?.id;
    if (!id) return;
    const member = listMember(id);
    if (member && member !== untrack(() => selected)) selected = member;
  });
  // One the list does not hold (a mark picked in the player outside the filter, looked up while it went on) follows
  // the sign-in's live incidents by ID, so it ends where it ended: the header's row, and what its Save event button
  // saves, end there too, as the player's own menu does. One the list holds follows the list.
  $effect(() => {
    const live = $sessionEvents?.live;
    const picked = selected;
    if (!live || !picked || picked.end_us != null) return;
    const refresh = () => {
      const item = untrack(() => selected);
      if (!item || untrack(() => listMember(item.id))) return;
      const next = latestIncident(item, live);
      if (next !== item) selected = next;
    };
    refresh();
    return live.subscribe(refresh);
  });
  // Plain motion turned Hidden: a motion incident playing leaves the player, as when its row is
  // removed. Only a change between known settings counts, so a direct link opened on a Hidden server stays open.
  let knownSetting: PlainMotionSetting | null = null;
  $effect(() => {
    const next = settingKnown ? setting : null;
    const previous = knownSetting;
    knownSetting = next;
    if (next === null || !becameHidden(previous, next)) return;
    untrack(() => { if (selected?.kind === 'motion') closePlayer(); });
  });
  // On a phone, where the list has no player beside it, a plain motion incident the address names and the list does
  // not hold (Hidden, or Faint without the Motion chip) opens in the camera view, where the player is,
  // with the Hidden note there. It replaces the link, so Back does not come here to open it again.
  $effect(() => {
    const item = selected;
    if (!compact || !item || item.kind !== 'motion' || !settingKnown || listMotion === 'listed') return;
    untrack(() => {
      if (listMember(item.id) || selectedId !== item.id) return;
      if (playerCamera(item.camera_id, disabledIds, $goneCameras) === 'gone') return;
      const address = cameraEventAddress(item.camera_id, item.id);
      if (!address) return;
      flushPlace();
      go(() => replace(address));
    });
  });
  /** The row that holds the selected incident, for the highlight and the player's header (a grouped row's whole span). */
  const selectedRow = $derived.by(() => {
    const item = selected;
    if (!item) return null;
    return view.rows[rowIndexOf(view.rows, item.id)] ??
      buildEventRows([item], { timeZone: zone, classes: $recorder?.info.classes, zones: $zones })[0] ?? null;
  });
  /** Of a row's events, the one its picture is of: what Find similar goes by. */
  const pictured = $derived(selectedRow ? selectedRow.members.find((each) => each.snapshot?.id === selectedRow.snapshot?.id) ?? selectedRow.item : null);
  const similarWhyNot = $derived(pictured ? similarOff(pictured, nowUs) : null);
  const selectedRowId = $derived(view.rows[rowIndexOf(view.rows, selectedId)]?.id ?? null);
  // The player opens at the selected incident (a row's first clip) and its timeline spans the row to its last clip's
  // end; playback carries on through the later clips, as the recorded lane plays across the gaps between them.
  // The header's row goes with it: the player's Save event button saves that row.
  /**
   * Where the player starts in the event instead of its first picture, and whether it plays from there: the time it
   * held while its camera was disabled, in the same play or pause state.
   */
  let resumeAt = $state.raw<{ readonly atUs: number; readonly playing: boolean } | null>(null);
  // Its tracks (the row's, a grouped row's clips together) are drawn in full in the player, any other faint (17.3).
  const embed = $derived(selected && !compact ? {
    event: rowTarget(selected, selectedRow), pick: pickCount, row: selectedRow, item: selected,
    tracks: [...new Set([...selected.track_ids, ...(selectedRow?.members.flatMap((member) => member.track_ids) ?? [])])],
    atUs: resumeAt?.atUs ?? null, paused: resumeAt ? !resumeAt.playing : false,
  } : null);
  // The selected event's camera: playable, Disabled (the note with the snapshot) or gone from the catalog.
  const selectedCamera = $derived(selected ? playerCamera(selected.camera_id, disabledIds, $goneCameras) : 'playable');
  // A player whose camera is disabled keeps the time it showed, and goes back there when the camera is active again,
  // or to the event's start if it had not been played. Read before the player goes: this runs
  // before the page is drawn again.
  let heldAt = $state.raw<{ readonly id: string; readonly at: { readonly atUs: number; readonly playing: boolean } | null } | null>(null);
  let shownCamera: { id: string | null; state: typeof selectedCamera } = { id: null, state: 'playable' };
  $effect.pre(() => {
    const id = selected?.id ?? null;
    const state = selectedCamera;
    untrack(() => {
      const before = shownCamera;
      shownCamera = { id, state };
      if (id === null) {
        heldAt = null;
        return;
      }
      if (state === 'disabled' && heldAt?.id !== id) {
        const wasInPlayer = before.id === id && before.state === 'playable';
        heldAt = { id, at: wasInPlayer ? playerView?.placeOnScreen() ?? null : null };
      } else if (state === 'playable' && before.id === id && before.state === 'disabled') {
        resumeAt = heldAt?.id === id ? heldAt.at : null;
        heldAt = null;
        pickCount++;
      }
    });
  });
  /** What the player shows, for the page and its tests. */
  const playerState = $derived(
    selected && selectedRow ? (selectedCamera === 'gone' ? 'missing' : selectedCamera === 'disabled' ? 'disabled' : 'playing')
      : !selectedId ? 'idle'
      : lookupState.kind === 'missing' ? 'missing'
      : lookupState.kind === 'retrying' ? 'retrying'
      : lookupState.kind === 'loading' ? 'loading'
      : 'idle',
  );

  /** A row: plays beside the list, or on a phone opens the camera view at the event (see `openFromRow`). */
  function pick(row: EventRowModel) {
    shownList()?.cancelPendingStep();
    data?.list.findIncident(null);
    adopting = null;
    if (compact) {
      openFromRow(row);
      return;
    }
    selected = row.item;
    resumeAt = null;
    pickCount++;
    write(filters, row.id);
  }
  /**
   * Opens the camera view at a row (a tap on a phone, or Enter): at the clip the address names when the row holds it
   * (a notification for a later clip), otherwise at the row's first clip. On a phone, opening any other clip first takes
   * the named one out of the address, so back on the list the link no longer counts.
   */
  function openFromRow(row: EventRowModel) {
    const item = rowOpenTarget(row, selectedId);
    if (compact && selectedId !== null && item.id !== selectedId) write(filters, null);
    openCamera(item);
  }
  /** ↑ ↓: on a phone only the selection moves (Enter opens it). */
  function stepTo(row: EventRowModel) {
    if (compact) write(filters, row.id);
    else pick(row);
    void tick().then(() => {
      scrollEl?.querySelector<HTMLElement>(`[data-event-row="${CSS.escape(row.id)}"]`)?.scrollIntoView({ block: 'nearest' });
    });
  }
  /** ↑ ↓ and the player's previous and next buttons: the row next to the one that holds the selection. */
  function stepPlayer(direction: 'older' | 'newer') {
    if (!data) return;
    const step = shownList()!.stepSelection(direction, selectedId, stepTo);
    if (step.kind === 'pick') stepTo(step.row);
  }
  /** Where the focus goes when a control of the list or the player goes away with it: the list, or the other step. */
  const LIST = ['[data-events-scroll] [data-event-row]', '[data-events-scroll]'];
  const STEPS = ['[data-player-previous]', '[data-player-next]', '[data-close-player]'];
  // The buttons are there to go, and are disabled where the key would do nothing (the Mac app's player header).
  // A page on its way counts as another page to come, so Next does not blink off while ↓ is waiting for one.
  const hasPrevious = $derived(canStepFrom(view.rows, selectedId, view.canLoadMore || view.loadingMore, 'newer'));
  const hasNext = $derived(canStepFrom(view.rows, selectedId, view.canLoadMore || view.loadingMore, 'older'));
  // Every way the browser opens the camera view is from a row (a row, Enter, the header's link): `pick=row`, so Save
  // event there saves the whole row, after a reload too.
  function openCamera(item: Pick<IncidentItem, 'id' | 'camera_id'>) {
    // An event of a camera that left the catalog opens nothing: Enter and clicks do nothing.
    if (playerCamera(item.camera_id, disabledIds, $goneCameras) === 'gone') return;
    const address = cameraEventAddress(item.camera_id, item.id, 'row');
    flushPlace();
    if (address) go(() => navigate(address));
  }
  function closePlayer() {
    shownList()?.cancelPendingStep();
    data?.list.findIncident(null);
    selected = null;
    write(filters, null);
  }
  // A row's right-click menu. Saving goes the way of the player's Save event, and says how it went at the foot of the list, over it.
  let rowMenu = $state.raw<OpenRowMenu | null>(null);
  const menuRow = $derived(rowMenu ? view.rows[rowIndexOf(view.rows, rowMenu.id)] ?? null : null);
  $effect(() => { if (rowMenu && !menuRow) rowMenu = null; });
  const ability = $derived<ExportAbility | null>($recorder
    ? { skipGaps: $recorder.info.capabilities.includes('export.skip_gaps'), limits: $recorder.info.limits } : null);
  const savesFrom = (cameraId: string) => (disabledIds.has(cameraId) ? null
    : saveFrom($recorder?.info.capabilities.includes('footage.mirror') ?? false, $footage, cameraId));
  let said = $state.raw<{ readonly text: string; readonly action?: { readonly label: string; readonly run: () => void } } | null>(null);
  $effect(() => {
    const line = said;
    if (!line) return;
    const timer = setTimeout(() => { said = null; }, line.action ? 12_000 : 6_000);
    return () => clearTimeout(timer);
  });
  /** Whether this person may hear what a camera recorded. */
  const hearsRecorded = (cameraId: string) => ($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false)
    && hearingAllowed($recorder?.session ?? null, cameraId, true, 'playback');
  let savingRow = false;
  async function saveFromRow(row: EventRowModel, part: EventPart | null = null) {
    const from = savesFrom(row.cameraId), events = $sessionEvents;
    if (savingRow || !from || !ability) return;
    savingRow = true;
    try {
      const outcome = await saveRow(session.client, row, { id: row.cameraId, name: cameraNames.get(row.cameraId) ?? 'Camera', from },
        { nowUs: serverNow(), timeZone: zone, ability }, part, undefined, (range) => saveSound({ may: hearsRecorded(row.cameraId), ...someIn(soundsOf(session, row.cameraId, 'main'), [range]), chosen: deviceSettings.current.saveSound }).asks);
      if ($sessionEvents !== events) return;
      const next = outcome.next ?? null;
      said = { text: outcome.text, ...(next ? { action: { label: `Save part ${next.part}`, run: () => void saveFromRow(row, next) } } : {}) };
    } finally {
      savingRow = false;
    }
  }

  // Send a link… in the player's header and in a row's menu, only for who may.
  let sending = $state.raw<ClipSource | null>(null);
  const sends = $derived(sendsLinks($recorder));
  function sendLink(row: EventRowModel) {
    const oldest = savesFrom(row.cameraId);
    if (oldest) sending = { cameraId: row.cameraId, cameraName: cameraNames.get(row.cameraId) ?? 'Camera', event: rowEvent(row), atUs: row.startUs, oldest };
  }

  const openAddress = $derived(selected ? cameraEventAddress(selected.camera_id, selected.id, 'row') : null);
  // Save event in the player's header: the embedded camera screen saves it, through the camera's own Save path
  // (its toasts too), and says when it can (`eventSave`): the row the header shows, with 3 s either side.
  let playerView: ReturnType<typeof CameraScreen> | undefined = $state();
  // The player's sound: once turned on it stays from event to event, until the player is closed.
  const playerEar = new CameraEar();
  const playerOpen = $derived(embed !== null);
  $effect(() => { if (!playerOpen) playerEar.turn(false); });
  $effect(() => () => playerEar.turn(false));
  let playerSave = $state<{ available: boolean; off: string | null; busy: boolean }>();
  const playerFoundLater = $derived(selectedRow ? foundLaterLine(selectedRow.members, zone) : null);
  const playerMeta = $derived.by(() => {
    const row = selectedRow;
    if (!row) return '';
    const name = cameraNames.get(row.cameraId) ?? 'Camera';
    return `${name} · ${formatDayLabel(row.startUs, nowUs, zone)} ${formatTime(row.startUs, zone, true)}${row.active ? '' : ` · ${row.durationText}`}`;
  });

  // Wide: the Filters panel and the day menu drop from their buttons. The keys and the focus follow the layer on screen:
  // a change of layout closes it.
  let popover: HTMLElement | undefined = $state();
  const sheetShown = $derived(open === 'filters' && filtersInSheet);
  const popoverShown = $derived(open !== null && !sheetShown);
  $effect(() => {
    void compact;
    void filtersInSheet;
    untrack(() => { open = null; });
  });
  const popoverButton = () => (open === 'days' ? daysButton : filtersButton);
  /** Closes the panel or the menu, and gives its button the focus back. */
  function closePopover() {
    const button = popoverButton();
    open = null;
    button?.focus();
  }
  $effect(() => {
    const layer = popover;
    if (!layer) return;
    const button = untrack(popoverButton);
    const away = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (layer.contains(target) || button?.contains(target))) return;
      // Covered by a layer (the cheat sheet), the press is that layer's.
      if (coveredByLayer(layer)) return;
      open = null;
    };
    document.addEventListener('pointerdown', away, true);
    untrack(() => focusInside(layer));
    return () => document.removeEventListener('pointerdown', away, true);
  });
  // ↑ ↓ move through the camera checklist's rows, or the day menu's, round from either end, as in
  // every menu; a held arrow keeps moving, one with a modifier or while composing doesn't.
  function onMenuKey(event: KeyboardEvent) {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.isComposing) return;
    const items = [...(event.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role^="menuitem"]')];
    if (!items.length) return;
    event.preventDefault();
    const at = items.indexOf(document.activeElement as HTMLElement);
    const step = event.key === 'ArrowDown' ? 1 : -1;
    items[at === -1 ? 0 : (at + step + items.length) % items.length].focus();
  }
  const offline = (id: string) => {
    const entry = $health.get(id);
    return entry !== undefined && streamFor(entry).state === 'offline';
  };

  // Keys: ↑ ↓ the previous or next event, Enter the camera view, P V A the classes, C
  // Filters, X clear, ← → the day with the list focused, Esc the panel or menu that is open, then the player.
  function onKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented) return;
    const sheet = sheetLayer?.querySelector<HTMLElement>('[data-filter-sheet]');
    if (sheet && holdTab(sheet, event)) return;
    // The panel and the menu keep the focus as the sheet does: Tab and Shift+Tab go round their controls.
    if (popover && holdTab(popover, event)) return;
    if (field && opensSearch(event, typingIn(event.target as Element | null)) && !layerOpen() && open === null) {
      event.preventDefault();
      field.focus();
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('input, textarea, select, [contenteditable="true"]')) return;
    if (session.current.phase !== 'signed-in' || !data) return;
    const inSheet = target?.closest('[data-filter-sheet]') != null;
    if (event.key === 'Escape') {
      // One press closes one layer: Esc alone, so a held Esc's repeats, Shift+Esc or one while composing close
      // nothing; a layer still takes them.
      if (!plainEscape(event)) {
        if (open !== null || (selected && !compact)) event.preventDefault();
        return;
      }
      if (popoverShown) closePopover();
      else if (sheetShown) open = null;
      else if (selected && !compact) { if (!playerView?.leaveCluster()) closePlayer(); }
      else if (searching) searchFor(null);
      else return;
      event.preventDefault();
      return;
    }
    // The phone's sheet open: none of the screen's keys act, wherever the focus is (the document too).
    if (sheetShown || inSheet || target?.closest('[role="dialog"]')) return;
    // The panel or the menu open: its keys are its own (its arrows, Enter, Space); none of the screen's acts.
    if (popoverShown) return;
    const inList = target?.closest('[data-events-scroll]') != null;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      stepPlayer(event.key === 'ArrowDown' ? 'older' : 'newer');
      return;
    }
    if (event.key === 'Enter') {
      if (target?.closest('a, button') && !target.closest('[data-event-row]')) return;
      const focused = target?.closest<HTMLElement>('[data-event-row]')?.dataset.eventRow;
      const row = focused ? view.rows.find((each) => each.id === focused) : null;
      if (!row && !selected) return;
      event.preventDefault();
      if (row) openFromRow(row);
      else if (selected) openCamera(selected);
      return;
    }
    if ((event.key === 'ArrowLeft' || event.key === 'ArrowRight') && inList) {
      event.preventDefault();
      changeFilters(stepDay(filters, event.key === 'ArrowLeft' ? -1 : 1, today));
      return;
    }
    if (event.repeat) return;
    const key = event.key.toLowerCase();
    const chip = BROWSER_CLASS_CHIPS.find((each) => each.key === key);
    if (chip) {
      event.preventDefault();
      changeFilters(toggleClass(filters, chip.slug));
    } else if (key === MOTION_CHIP.key && choices.has(MOTION_CHIP.slug)) {
      event.preventDefault();
      changeFilters(toggleClass(filters, MOTION_CHIP.slug));
    } else if (key === 'c') {
      event.preventDefault();
      onCameras = true;
      open = 'filters';
    } else if (key === 'x') {
      event.preventDefault();
      clearAll();
    }
  }

  // Species chosen in the address (deer, from a link) show as chips of their own beside the others.
  const speciesChips = $derived(filters.classes.filter((slug) => slug !== MOTION_CHIP.slug && !BROWSER_CLASS_CHIPS.some((chip) => chip.slug === slug)));
  // The Motion chip: only while plain motion is listed; it takes turns with the class chips (`toggleClass`).
  const motionChip = $derived(choices.has(MOTION_CHIP.slug));
  // A phone's row has room for the three most used: Other and Motion are in its Filters sheet, and here once chosen.
  const rowChips = $derived(BROWSER_CLASS_CHIPS.filter((chip) => !compact || chip.key !== null || filters.classes.includes(chip.slug)));
  const rowMotion = $derived(motionChip && (!compact || filters.classes.includes(MOTION_CHIP.slug)));

  // "No events yet": nothing in the 30 days with no class or camera chosen, in words that hold for the plain motion
  // setting. Any other empty list is "Nothing matches", with its ways out.
  const noEventsYet = $derived(!filters.classes.length && !filters.cams.length && (filters.days === 'all' || allTotal === 0));
  // Detection not running on some or all of the cameras this person may play back ("Analysis unavailable").
  const banner = $derived(detectionBanner($health, cameras));

  // A slow link: the list's request has been out for 2 s. Pages stay at 100 rows until the client can
  // measure the link; meanwhile the list says it is still loading, so a slow answer is not taken for none.
  const SLOW_LOAD_MS = 2_000;
  let slowLoad = $state(false);
  const waiting = $derived(view.loading || view.loadingMore || (searching && !searchView.current && !searchView.problem));
  $effect(() => {
    if (!waiting) {
      slowLoad = false;
      return;
    }
    const timer = setTimeout(() => { slowLoad = true; }, SLOW_LOAD_MS);
    return () => clearTimeout(timer);
  });

  // Read by tests on the page, with the page's diagnostics switch on; nothing on the page follows it.
  if (__SW_TEST_HOOKS__) $effect(() => {
    if (!diagnosticsOn()) return;
    return testHook('swEventsBrowser', () => ({
      rows: listView.rows.length, loading: listView.loading, complete: listView.complete, total, selectedId,
      pick: pickCount, filter, days,
    }));
  });

  // The page's title is the browser's for the whole visit: the embedded camera sets none of its own.
  const title = 'Events · Spywake';
  $effect(() => {
    document.title = title;
    return () => { if (document.title === title) document.title = 'Spywake'; };
  });
</script>

<svelte:document onkeydown={onKeydown} />
<svelte:window onclickcapture={flushPlace} onpagehide={flushPlace} />

{#snippet chipButton(slug: string, label: string, cls: string, keyHint: string | null, hint: string | null = null)}
  <button
    type="button"
    class="chipbtn"
    aria-pressed={filters.classes.includes(slug)}
    data-class-chip={slug}
    title={`${keyHint ? `${label} (${keyHint})` : label}${hint ? ` · ${hint}` : ''}`}
    onclick={() => changeFilters(toggleClass(filters, slug))}
  >
    <span class="swatch cls-{cls}" aria-hidden="true"></span>{label}
  </button>
{/snippet}

{#snippet speciesChip(slug: string)}
  {@const choice = choices.get(slug)}
  {@render chipButton(slug, choice?.name ?? slug, choice?.top === 1 ? 'person' : choice?.top === 2 ? 'vehicle' : choice?.top === 3 ? 'animal' : 'unknown', null)}
{/snippet}

<!-- What the Filters panel holds, under its button or in the phone's sheet. -->
{#snippet filterControls()}
  <div class="body">
    <h3>What</h3>
    <div class="chips">
      {#each BROWSER_CLASS_CHIPS as chip (chip.slug)}
        {@render chipButton(chip.slug, chip.label, chip.slug, chip.key?.toUpperCase() ?? null)}
      {/each}
      {#each speciesChips as slug (slug)}{@render speciesChip(slug)}{/each}
      {#if motionChip}{@render chipButton(MOTION_CHIP.slug, MOTION_CHIP.label, 'motion', MOTION_CHIP.key.toUpperCase())}{/if}
    </div>
    <h3>Cameras</h3>
    <div class="cams" role="menu" tabindex="-1" aria-label="Cameras" data-cameras-menu onkeydown={onMenuKey}>{@render cameraRows()}</div>
  </div>
  <div class="sheet-foot">
    <button type="button" class="btn" data-sheet-clear onclick={() => changeFilters({ ...clearFilters(today), days: filters.days }, true)}>Clear</button>
    <button type="button" class="btn accent" data-sheet-done onclick={closePopover}>
      Show {total ?? ''} {total === 1 ? 'event' : 'events'}
    </button>
  </div>
{/snippet}

{#snippet dayTiles()}
  <div class="days" bind:this={stripEl} onpointerdown={onStripDown} onpointerup={onStripUp} role="group" aria-label="Days">
    {#each tiles as tile (tile.key)}
      <button
        type="button"
        class="dayt"
        class:loading={tile.count === null && !searching}
        class:bare={searching}
        class:between={tile.between}
        aria-pressed={tile.pressed}
        aria-label={`${tile.label}${tile.count === null || searching ? '' : `, ${tile.count} ${tile.count === 1 ? 'event' : 'events'}${dayVehicles.has(tile.key) ? `, ${dayVehicles.get(tile.key)}` : ''}`}`}
        title={`${[tile.label, dayVehicles.get(tile.key)].filter(Boolean).join(' · ')} · Shift-click for a range, ${navigator.platform.startsWith('Mac') ? '⌘' : 'Ctrl'}-click to add a day`}
        data-day={tile.key}
        data-count={tile.count ?? ''}
        onclick={(event) => onDayClick(event, tile.key)}
      >
        <span class="wd">{tile.weekday}</span>
        <span class="dn">{tile.date}</span>
        {#if !searching}
          <span class="bar" aria-hidden="true">
            {#each tile.bar as part, i (i)}<i class="cls-{part.cls}" style:height="{Math.round(part.fraction * 100)}%"></i>{/each}
          </span>
          <span class="ct">{tile.count ?? ''}</span>
        {/if}
      </button>
    {/each}
  </div>
{/snippet}

{#snippet weekButton(direction: -1 | 1)}
  <button
    type="button"
    class="pager"
    aria-label={direction < 0 ? 'Earlier week' : 'Later week'}
    title={direction < 0 ? 'Earlier week' : 'Later week'}
    data-week={direction < 0 ? 'older' : 'newer'}
    use:passFocus={[`[data-week="${direction < 0 ? 'newer' : 'older'}"]`]}
    disabled={!canPageWeek(weekEnd, direction, today)}
    onclick={() => { weekEnd = pageWeek(weekEnd, direction, today); }}
  ><svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={direction < 0 ? 'M12.5 4.5 7 10l5.5 5.5' : 'M7.5 4.5 13 10l-5.5 5.5'} /></svg></button>
{/snippet}

{#snippet cameraRows()}
  <button
    type="button"
    class="camrow"
    role="menuitemcheckbox"
    aria-checked={filters.cams.length === 0}
    data-camera-option="all"
    onclick={() => changeFilters(toggleCamera(filters, null))}
  >
    <span class="box" aria-hidden="true">{#if filters.cams.length === 0}✓{/if}</span>
    <span class="camname">All cameras</span>
  </button>
  <hr />
  {#each cameras as camera (camera.id)}
    {@render cameraRow(camera, offline(camera.id))}
  {/each}
  {#if disabledCameras.length}
    <div role="group" aria-labelledby="disabled-cameras-label" data-disabled-cameras>
      <hr />
      <p class="group-label" id="disabled-cameras-label">Disabled cameras</p>
      {#each disabledCameras as camera (camera.id)}
        {@render cameraRow(camera, false)}
      {/each}
    </div>
  {/if}
{/snippet}

{#snippet cameraRow(camera: { id: string; name: string }, isOffline: boolean)}
  {@const on = filters.cams.includes(camera.id)}
  <button
    type="button"
    class="camrow"
    role="menuitemcheckbox"
    aria-checked={on}
    data-camera-option={camera.id}
    onclick={() => changeFilters(toggleCamera(filters, camera.id))}
  >
    <span class="box" aria-hidden="true">{#if on}✓{/if}</span>
    <span class="camname">{camera.name}</span>
    {#if isOffline}<span class="offline">Offline</span>{/if}
    <span class="n" data-camera-count>{perCamera ? (perCamera.get(camera.id) ?? 0) : ''}</span>
  </button>
{/snippet}

<!-- An event that goes on counts beside "Now", as its row does. -->
{#snippet playerLine()}
  <div class="p-meta" data-player-meta>{playerMeta}{#if selectedRow?.active}{' · '}<span aria-hidden="true" data-player-length>{rowDurationText(selectedRow, activeNowUs)}</span> <span class="p-now" data-player-now><i aria-hidden="true"></i>Now</span>{/if}</div>
{/snippet}

{#snippet failingNote()}
  <div class="failing" role="status" data-events-failing>
    <p>The server couldn’t send the events. Trying again…</p>
    <button type="button" class="btn" data-events-retry-now use:passFocus={LIST} disabled={heldLeft > 0} onclick={() => data?.list.retry()}>{heldLeft > 0 ? `Retry in ${heldLeft} s` : 'Retry now'}</button>
  </div>
{/snippet}

{#snippet skeletonRow()}
  <div class="skeleton-row" aria-hidden="true" data-events-skeleton>
    <div class="skel-thumb sheen"></div>
    <div class="skel-txt"><div class="skel-line wide sheen"></div><div class="skel-line narrow sheen"></div></div>
  </div>
{/snippet}

<div class="eb" class:compact data-events-browser data-compact={compact ? 'true' : 'false'}>
  <!-- For screen readers and the page outline: the Events tab already says it on screen. -->
  <h1 class="visually-hidden">Events</h1>
  {#if $sessionEvents === null}
    <div class="unavailable" data-events-unavailable>
      <p class="big">Detection is paused on this server</p>
      <p>Events appear when detection runs. Recorded footage still plays from each camera’s timeline.</p>
      <a class="btn" href="/">Back to the cameras</a>
    </div>
  {:else}
    <section class="filters" aria-label="Filters">
      {#if searchable}
        <EventsSearchField bind:this={field} words={search?.kind === 'words' ? search.words : null} {like} {thumbs} onsearch={searchFor} ondone={toResults}
          onstep={(direction) => { stepPlayer(direction); toResults(); }} />
      {/if}
      {#if !folded}
      <div class="strip" data-day-strip>
        {#if compact}
          <button
            type="button"
            class="dayt all"
            class:loading={allTotal === null && !searching}
            class:bare={searching}
            aria-pressed={filters.days === 'all'}
            data-day="all"
            title="Every day the server holds events for, newest first"
            onclick={() => changeFilters(chooseAllDays(filters))}
          >
            <span class="dn">All</span><span class="wd">{BROWSER_DAYS} days</span>{#if !searching}<span class="ct">{allTotal ?? ''}</span>{/if}
          </button>
          {@render dayTiles()}
        {:else}
          <div class="daybar">
            <button
              type="button"
              class="chipbtn"
              aria-pressed={filters.days === 'all'}
              data-day="all"
              title={`Every day the server holds events for, newest first${allTotal === null || searching ? '' : ` · ${allTotal} ${allTotal === 1 ? 'event' : 'events'}`}`}
              onclick={() => changeFilters(chooseAllDays(filters))}
            >All · {BROWSER_DAYS} days</button>
            <span class="spacer"></span>
            <button
              type="button"
              class="pager"
              class:on={dayMode !== 'single'}
              bind:this={daysButton}
              aria-label={`Day selection: ${DAY_MODES.find((each) => each.mode === dayMode)?.label}`}
              title="Choose one day, separate days or a range"
              aria-haspopup="menu"
              aria-expanded={open === 'days'}
              data-day-mode={dayMode}
              onclick={() => { open = open === 'days' ? null : 'days'; }}
            ><svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={dayMode === 'single' ? ICONS.calendar : ICONS.calendarDays} /></svg></button>
            {@render weekButton(-1)}
            {@render weekButton(1)}
            {#if open === 'days'}
              <div class="popover daymenu" role="menu" tabindex="-1" aria-label="Day selection" bind:this={popover} data-day-menu onkeydown={onMenuKey}>
                {#each DAY_MODES as each (each.mode)}
                  <button type="button" class="camrow" role="menuitemradio" aria-checked={dayMode === each.mode} data-day-mode-option={each.mode} onclick={() => chooseDayMode(each.mode)}>
                    <span class="tick" aria-hidden="true">{#if dayMode === each.mode}✓{/if}</span>{each.label}
                  </button>
                {/each}
              </div>
            {/if}
          </div>
          {@render dayTiles()}
        {/if}
      </div>

      <div class="fbar" data-filter-bar>
        <div class="chips row" role="group" aria-label="Classes">
          {#each rowChips as chip (chip.slug)}
            {@render chipButton(chip.slug, chip.label, chip.slug, chip.key?.toUpperCase() ?? null, chip.slug === 'vehicle' ? vehiclesHint : null)}
          {/each}
          {#each speciesChips as slug (slug)}{@render speciesChip(slug)}{/each}
          {#if rowMotion}{@render chipButton(MOTION_CHIP.slug, MOTION_CHIP.label, 'motion', MOTION_CHIP.key.toUpperCase())}{/if}
        </div>
        <button
          type="button"
          class="chipbtn"
          aria-pressed={filterBadge(filters) > 0}
          aria-haspopup="dialog"
          aria-expanded={open === 'filters'}
          title="Choose what and which cameras (C)"
          data-open-filters
          bind:this={filtersButton}
          onclick={() => { onCameras = false; open = open === 'filters' ? null : 'filters'; }}
        >
          <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.filters} /></svg>Filters
          {#if filterBadge(filters) > 0}<span class="badge" data-filter-badge>{filterBadge(filters)}</span>{/if}
        </button>
        {#if open === 'filters' && !filtersInSheet}
          <div class="popover fpanel" role="dialog" aria-label="Filters" bind:this={popover} data-filter-panel>{@render filterControls()}</div>
        {/if}
      </div>
      {/if}
      <div class="sumrow">
        <span class="sum" title={summary} data-events-summary>{summary}</span>
        {#if cramped}
          <button type="button" class="pager fold" aria-label="Days and filters" title="Days and filters" aria-expanded={!folded} data-search-unfold onclick={() => { unfolded = !unfolded; }}>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={folded ? 'M4.5 7.5 10 13l5.5-5.5' : 'M4.5 12.5 10 7l5.5 5.5'} /></svg>
          </button>
        {/if}
        {#if narrowed}
          <button type="button" class="clear" title="Clear all filters (X)" data-clear-filters use:passFocus={['[data-open-filters]']} onclick={clearAll}>Clear</button>
        {/if}
      </div>
      {#if vehicleTypes}<div class="sum kinds" data-vehicle-types title={vehicleTypes}>{vehicleTypes}</div>{/if}
    </section>

    <section class="listcol" aria-label={searching ? 'What the search found, best match first' : 'Events, newest first'}>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="scroll" bind:this={scrollEl} onscroll={onScroll} onpointerover={warm} tabindex="0" data-events-scroll data-events-list data-thumb-root>
        {#if view.newEventCount > 0}
          <div class="pill-wrap">
            <button type="button" class="newpill" data-new-events-pill use:passFocus={LIST} onclick={onRevealClick}>
              {newEventsText(view.newEventCount)}
            </button>
          </div>
        {/if}
        {#if banner}
          <div class="banner" role="status" data-events-banner>
            <p class="big">{banner.title}</p>
            <p>{banner.detail}</p>
          </div>
        {/if}
        {#if filling}<p class="note" role="status" data-search-filling>{filling}</p>{/if}
        {#if view.loading || holding}
          {#if view.failing}{@render failingNote()}{:else if slowLoad}<p class="slow" role="status" data-events-slow>Still loading. The link to the server is slow.</p>{/if}
          {#each Array(SKELETONS) as _, i (i)}{@render skeletonRow()}{/each}
        {:else if view.sections.length > 0}
          {#each view.sections as section (section.key)}
            <div class="sec" role="heading" aria-level={3} data-section={section.key}>
              <span>{section.label}</span><span class="sec-count">{section.countText}</span>
            </div>
            {#each section.rows as row (row.id)}
              <EventRow
                {row}
                selected={row.id === selectedRowId}
                nowUs={activeNowUs}
                cameraName={cameraNames.get(row.cameraId) ?? null}
                cameraDisabled={disabledIds.has(row.cameraId)}
                day={searching ? resultDay(row.startUs, nowUs, zone) : null}
                {thumbs}
                onpick={pick}
                onopen={(each) => openCamera(each.item)}
                onmenu={(menu) => { rowMenu = menu; }}
              />
            {/each}
          {/each}
          {#if view.loadingMore}
            <div data-events-loading-more>
              {#if view.failing}{@render failingNote()}{:else if slowLoad}<p class="slow" role="status" data-events-slow>Still loading. The link to the server is slow.</p>{/if}
              {#each Array(2) as _, i (i)}{@render skeletonRow()}{/each}
            </div>
          {:else if view.error}
            <div class="more-row" data-events-error>
              <span>Some events could not be loaded.</span>
              <button type="button" class="btn" data-events-retry use:passFocus={LIST} onclick={() => shownList()?.retry()}>Try again</button>
            </div>
          {:else if view.canLoadMore}
            <div class="more-row"><button type="button" class="btn" data-load-more onclick={() => shownList()?.loadMore()}>Load more</button></div>
          {:else if view.complete}
            <div class="more-row" data-events-end>{searching ? 'That’s everything that comes close' : filters.days === 'all' ? `That’s everything from the last ${BROWSER_DAYS} days` : 'End of the list'}</div>
          {/if}
        {:else if searching && searchView.problem && searchView.problem !== 'failed'}
          <div class="empty" data-events-empty={searchView.problem}>
            <p class="big">{searchView.problem === 'gone' ? 'This event isn’t available' : 'This event can’t be searched by yet'}</p>
            <p>{searchView.problem === 'gone' ? 'It may have been deleted, or this account can’t play back its camera.' : 'The server hasn’t gone through its picture.'}</p>
            <div class="empty-actions">
              {#if searchView.problem === 'not-yet'}<button type="button" class="btn" data-events-retry use:passFocus={LIST} onclick={() => shownList()?.retry()}>Try again</button>{/if}
              <button type="button" class="btn" data-search-end use:passFocus={LIST} onclick={() => searchFor(null)}>Clear search</button>
            </div>
          </div>
        {:else if view.error}
          <div class="empty" data-events-empty="error">
            <p class="big">Events could not be loaded</p>
            <p>The server didn’t give this list. Try again, or reload the page if it keeps happening.</p>
            <div class="empty-actions">
              <button type="button" class="btn" data-events-retry use:passFocus={LIST} onclick={() => shownList()?.retry()}>Try again</button>
            </div>
          </div>
        {:else if nothing}
          <div class="empty" data-events-empty="nothing-found">
            <p class="big">{nothing.title}</p>
            <p>{nothing.detail}</p>
            <div class="empty-actions">
              <button type="button" class="btn" data-search-end use:passFocus={LIST} onclick={() => searchFor(null)}>Clear search</button>
              {#if filters.classes.length || filters.cams.length}
                <button type="button" class="btn" data-empty-clear use:passFocus={['[data-open-filters]']} onclick={() => changeFilters({ ...clearFilters(today), days: filters.days }, true)}>Clear filters</button>
              {/if}
              {#if filters.days !== 'all'}
                <button type="button" class="btn" data-search-all use:passFocus={['[data-open-filters]']} onclick={() => changeFilters(chooseAllDays(filters))}>Search all {BROWSER_DAYS} days</button>
              {/if}
            </div>
          </div>
        {:else if noEventsYet}
          <div class="empty" data-events-empty="no-events"><p>{noEventsMessage(plainMotion)}</p></div>
        {:else}
          <div class="empty" data-events-empty="no-matches">
            <p class="big">Nothing matches</p>
            <p>{noMatchesMessage(filters, choices, cameraNames, zone, nowUs)}</p>
            <div class="empty-actions">
              {#if narrowed && (filters.classes.length || filters.cams.length)}
                <button type="button" class="btn" data-empty-clear use:passFocus={['[data-open-filters]']} onclick={() => changeFilters({ ...clearFilters(today), days: filters.days }, true)}>Clear filters</button>
              {/if}
              {#if filters.days !== 'all'}
                <button type="button" class="btn" data-search-all use:passFocus={['[data-open-filters]']} onclick={() => changeFilters(chooseAllDays(filters))}>Search all {BROWSER_DAYS} days</button>
              {/if}
            </div>
          </div>
        {/if}
      </div>
      {#if said}
        <div class="said" data-events-said>
          <span>{said.text}</span>
          {#if said.action}<button type="button" class="btn" data-events-said-action onclick={() => { const run = said?.action?.run; said = null; run?.(); }}>{said.action.label}</button>{/if}
          <button type="button" class="btn icon ghost" aria-label="Dismiss" onclick={() => { said = null; }}>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5 5l10 10M15 5 5 15" /></svg>
          </button>
        </div>
      {/if}
      <div class="visually-hidden" role="status">{said?.text ?? ''}</div>
      <div class="foot">
        <span data-events-total>{total === null ? '' : `${total} ${total === 1 ? 'event' : 'events'}${filters.days === 'all' && !searching ? ` in ${BROWSER_DAYS} days` : ''}`}</span>
        <span>Times are the server’s local time</span>
      </div>
    </section>

    {#if !compact}
      <section class="player" aria-label="Player" data-events-player={playerState}>
        {#if selected && selectedRow && selectedCamera === 'disabled'}
          <div class="p-head">
            <div class="p-txt">
              <h2 class="p-hl" data-player-headline>{selectedRow.headline}</h2>
              {@render playerLine()}
              {#if playerFoundLater}<div class="p-meta" data-player-found-later>{playerFoundLater}</div>{/if}
            </div>
            <div class="p-acts">
              <button type="button" class="step" aria-label="Previous event" title="Previous event (↑)" data-player-previous use:passFocus={STEPS} disabled={!hasPrevious} onclick={() => stepPlayer('newer')}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M4.5 12.5 10 7l5.5 5.5" /></svg>
              </button>
              <button type="button" class="step" aria-label="Next event" title="Next event (↓)" data-player-next use:passFocus={STEPS} disabled={!hasNext} onclick={() => stepPlayer('older')}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M4.5 7.5 10 13l5.5-5.5" /></svg>
              </button>
              <button type="button" class="btn icon ghost" aria-label="Close the player" title="Close the player (Esc)" data-close-player use:passFocus={LIST} onclick={closePlayer}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5 5l10 10M15 5 5 15" /></svg>
              </button>
            </div>
          </div>
          <div class="p-disabled" data-player-disabled>
            {#if hiddenMotionNoted(selected, plainMotion)}
              <p class="p-note" data-player-hidden-motion>{HIDDEN_MOTION_NOTE}</p>
            {/if}
            <EventSnapshot item={selected} lookup="found" showHeader={false} />
            <p class="note">{cameraNames.get(selected.camera_id) ?? 'This camera'} is disabled, so this event’s footage can’t be played.</p>
            {#if admin}
              <p class="note"><a href={SETTINGS_CAMERAS} data-player-make-active>Make it active in Settings</a> to watch it.</p>
            {/if}
          </div>
        {:else if selected && selectedRow && selectedCamera === 'gone'}
          <div class="p-empty" data-player-missing>
            <p class="big">This event isn’t available</p>
            <p>It may have been deleted, or this account can’t play back its camera.</p>
            <button type="button" class="btn" data-close-player use:passFocus={LIST} onclick={closePlayer}>Close</button>
          </div>
        {:else if selected && selectedRow && embed}
          {#if hiddenMotionNoted(selected, plainMotion)}
            <p class="p-note" data-player-hidden-motion>{HIDDEN_MOTION_NOTE}</p>
          {/if}
          <div class="p-head">
            <div class="p-txt">
              <h2 class="p-hl" data-player-headline>{selectedRow.headline}</h2>
              {@render playerLine()}
              {#if playerFoundLater}<div class="p-meta" data-player-found-later>{playerFoundLater}</div>{/if}
            </div>
            <div class="p-acts">
              <button type="button" class="step" aria-label="Previous event" title="Previous event (↑)" data-player-previous use:passFocus={STEPS} disabled={!hasPrevious} onclick={() => stepPlayer('newer')}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M4.5 12.5 10 7l5.5 5.5" /></svg>
              </button>
              <button type="button" class="step" aria-label="Next event" title="Next event (↓)" data-player-next use:passFocus={STEPS} disabled={!hasNext} onclick={() => stepPlayer('older')}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M4.5 7.5 10 13l5.5-5.5" /></svg>
              </button>
              <button type="button" class="btn" data-player-save-event disabled={!playerSave?.available || playerSave.off !== null || playerSave.busy}
                aria-busy={playerSave?.busy ?? false}
                title={playerSave?.off ?? 'Save the event with 3 seconds either side'}
                onclick={(e) => playerView?.saveShownEvent(e.currentTarget)}>Save event</button>
              {#if sends}
                {@const row = selectedRow}
                <button type="button" class="btn" data-player-send-link disabled={!playerSave?.available || playerSave.off !== null}
                  title={playerSave?.off ?? 'Send the event with a link'} onclick={() => sendLink(row)}>{SEND_A_LINK}</button>
              {/if}
              {#if searchable && pictured}
                <button type="button" class="btn" data-player-find-similar disabled={similarWhyNot !== null} title={similarWhyNot ?? 'Events that look like this one'}
                  onclick={() => findSimilar(pictured)}>Find similar</button>
              {/if}
              {#if openAddress}
                <a class="btn" href={openAddress} title="Open in the camera view (Enter)" data-open-camera>Open camera ›</a>
              {/if}
              <button type="button" class="btn icon ghost" aria-label="Close the player" title="Close the player (Esc)" data-close-player use:passFocus={LIST} onclick={closePlayer}>
                <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5 5l10 10M15 5 5 15" /></svg>
              </button>
            </div>
          </div>
          <div class="p-view">
            {#key selected.camera_id}
              <CameraScreen bind:this={playerView} bind:eventSave={playerSave} id={selected.camera_id} {plainMotion} {embed} ear={playerEar} onpicked={pickedInPlayer} />
            {/key}
          </div>
        {:else if playerState === 'missing'}
          <div class="p-empty" data-player-missing>
            <p class="big">This event isn’t available</p>
            <p>It may have been deleted, or this account can’t play back its camera.</p>
            <button type="button" class="btn" data-close-player use:passFocus={LIST} onclick={closePlayer}>Close</button>
          </div>
        {:else if playerState === 'loading'}
          <div class="p-empty" data-player-loading><p>Opening the event…</p></div>
        {:else if playerState === 'retrying'}
          <div class="p-empty" data-player-retrying>
            <p class="big">The event couldn’t be loaded</p>
            <p>The server didn’t answer. Trying again…</p>
          </div>
        {:else}
          <div class="p-empty" data-player-empty>
            <p class="big">Pick an event to play it here</p>
            <p>It opens at its first picture, in the camera’s own timeline.</p>
            <p class="keys"><kbd>↑</kbd> <kbd>↓</kbd> move through the list · <kbd>Enter</kbd> opens the camera view</p>
          </div>
        {/if}
      </section>
    {/if}
  {/if}
</div>

{#if rowMenu && menuRow}
  {@const row = menuRow}
  {#key rowMenu}
    <EventRowMenu menu={rowMenu} {row} cameraName={cameraNames.get(row.cameraId) ?? 'Camera'} timeZone={zone}
      saves={rowSaves(row, savesFrom(row.cameraId), serverNow(), ability)} onopen={(chosen) => pick(chosen)} onsave={(chosen) => void saveFromRow(chosen)}
      onsend={sends ? sendLink : undefined}
      onfailed={(text) => { said = { text }; }} onclose={() => { rowMenu = null; }} />
  {/key}
{/if}

{#if sending}
  <SendLinkSheet source={sending} onclose={() => { sending = null; }} />
{/if}

{#if sheetShown}
  <div class="sheet-layer" bind:this={sheetLayer}>
  <button type="button" class="scrim" tabindex="-1" aria-label="Close filters" onclick={() => { open = null; }}></button>
  <div class="fsheet" role="dialog" aria-modal="true" aria-label="Filters" data-filter-sheet>
    {@render filterControls()}
  </div>
  </div>
{/if}

<style>
  .eb {
    position: relative;
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-areas: "filters player" "list player";
    grid-template-rows: auto minmax(0, 1fr);
    grid-template-columns: 360px minmax(0, 1fr);
    background: var(--sw-base);
    color: var(--sw-text);
  }

  /* Breakpoint: medium (700 to 999 px wide; matches layout.ts) */
  @media (700px <= width < 1000px) {
    .eb { grid-template-columns: 320px minmax(0, 1fr); }
  }

  .eb.compact {
    grid-template-areas: "filters" "list";
    grid-template-columns: minmax(0, 1fr);
  }

  .ic { width: 18px; height: 18px; flex: none; stroke: currentColor; fill: none; stroke-width: 1.6; stroke-linecap: round; stroke-linejoin: round; }
  .ic.sm { width: 15px; height: 15px; }

  .filters {
    grid-area: filters;
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
    min-width: 0;
    padding: 10px var(--sw-5);
    border-right: 1px solid var(--sw-hairline);
    border-bottom: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
  }

  .eb.compact .filters { border-right: 0; }

  .strip {
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
    min-width: 0;
  }

  .eb.compact .strip { flex-direction: row; gap: var(--sw-3); }

  .daybar { position: relative; display: flex; align-items: center; gap: var(--sw-1); }

  .days {
    flex: 1;
    min-width: 0;
    display: grid;
    grid-template-columns: repeat(7, minmax(0, 1fr));
    gap: var(--sw-2);
  }

  .eb.compact .days {
    display: flex;
    gap: var(--sw-3);
    overflow-x: auto;
    scroll-snap-type: x proximity;
    scrollbar-width: none;
  }

  .eb.compact .days::-webkit-scrollbar { display: none; }
  .eb.compact .days .dayt { flex: 0 0 56px; scroll-snap-align: end; }

  .dayt {
    position: relative;
    display: grid;
    grid-template-rows: 12px 17px 12px 12px;
    row-gap: 1px;
    align-content: center;
    justify-items: center;
    align-items: center;
    min-width: 0;
    height: 60px;
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text-2);
    font: inherit;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .eb.compact .dayt { grid-template-rows: 13px 18px 16px 13px; height: 70px; }
  .dayt:is(:hover, :focus-visible) {
    background: var(--sw-control);
    color: var(--sw-text);
  }
  /* During a search the days have no counts, which would be of all events, and leave the room to the list. */
  .dayt.bare { grid-template-rows: 12px 17px; row-gap: var(--sw-1); height: 42px; }
  .dayt.all { flex: none; width: 64px; }
  .eb.compact .dayt.all { grid-template-rows: 18px 13px 30px; }
  .eb.compact .dayt.bare { grid-template-rows: 13px 18px; height: 46px; }
  .eb.compact .dayt.all.bare { grid-template-rows: 18px 13px; }
  .dayt.all .ct { align-self: end; }
  .dayt[aria-pressed='true'] { background: var(--sw-accent-tint); color: var(--sw-text); box-shadow: inset 0 0 0 1.5px var(--sw-accent); }
  .dayt.between { background: rgba(255, 116, 0, 0.09); box-shadow: inset 0 0 0 1px rgba(255, 116, 0, 0.4); }
  /* What is chosen goes one step lighter too, so the focus shows on it. */
  .dayt[aria-pressed='true']:is(:hover, :focus-visible), .chipbtn[aria-pressed='true']:is(:hover, :focus-visible) { background: var(--sw-accent-tint-hover); }
  /* No focus rings: a focused control looks like a hovered one, whose rules name both. */

  .wd { font-size: var(--sw-size-micro); font-weight: var(--sw-weight-medium); line-height: 12px; color: var(--sw-text-2); }
  .dayt[aria-pressed='true'] .wd { color: var(--sw-accent-text); }
  .dn { font-size: var(--sw-size-body); line-height: 17px; font-weight: var(--sw-weight-semibold); font-variant-numeric: tabular-nums; }
  .ct { min-height: 12px; font-size: var(--sw-size-micro); line-height: 12px; font-variant-numeric: tabular-nums; color: var(--sw-text-2); }

  .bar {
    display: flex;
    flex-direction: column-reverse;
    justify-content: flex-start;
    width: 12px;
    height: 12px;
  }

  .eb.compact .bar { height: 16px; }

  .bar i { display: block; width: 100%; background: currentColor; }
  .bar i:first-child { border-radius: 0 0 2px 2px; }
  .bar i:last-child { border-top-left-radius: 2px; border-top-right-radius: 2px; }

  .dayt.loading .ct,
  .dayt.loading .bar {
    border-radius: 3px;
    background: linear-gradient(100deg, var(--sw-raised) 30%, var(--sw-control) 50%, var(--sw-raised) 70%);
    background-size: 300% 100%;
    animation: sw-skel-sheen 1.4s linear infinite;
  }

  .dayt.loading .ct { width: 18px; }

  .pager {
    flex: none;
    display: grid;
    place-items: center;
    width: var(--sw-hit-pointer);
    min-height: var(--sw-hit-pointer);
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text-2);
    cursor: pointer;
    touch-action: manipulation;
  }

  .pager:not(:disabled):is(:hover, :focus-visible),
  .pager[aria-expanded='true'] {
    background: var(--sw-lift);
    color: var(--sw-text);
  }
  .pager.on { color: var(--sw-accent-text); }
  .pager:disabled { opacity: 0.3; cursor: default; }

  /* The player's previous and next buttons. A focused one looks hovered, and draws no ring. */
  .step {
    flex: none;
    display: grid;
    place-items: center;
    width: var(--sw-hit-pointer);
    height: var(--sw-hit-pointer);
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    cursor: pointer;
    touch-action: manipulation;
  }
  .step:disabled { opacity: 0.3; cursor: default; }

  .fbar {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--sw-2);
    min-width: 0;
  }

  .chips { display: flex; flex-wrap: wrap; gap: var(--sw-3); }
  /* The row over the list: what doesn't fit scrolls sideways under a fade, and Filters stays. The fades lie over the
     row's own padding, so nothing is dimmed at either end of the scroll. */
  .chips.row {
    flex: 1;
    min-width: 0;
    flex-wrap: nowrap;
    gap: var(--sw-2);
    margin-left: calc(-1 * var(--sw-5));
    padding: 0 18px 0 var(--sw-5);
    overflow-x: auto;
    overscroll-behavior-x: contain;
    scrollbar-width: none;
    mask-image: linear-gradient(to right, transparent, #000 var(--sw-5), #000 calc(100% - 18px), transparent);
  }
  .chips.row::-webkit-scrollbar { display: none; }
  .chips.row .chipbtn { flex: none; }
  .fbar .chipbtn { gap: 5px; padding: 0 9px; }
  .spacer { flex: 1; }

  .sumrow { display: flex; align-items: center; gap: var(--sw-4); min-height: 20px; }
  .sumrow .sum { flex: 1; }
  .clear {
    flex: none;
    min-height: var(--sw-hit-pointer);
    margin: -6px 0;
    padding: 0 var(--sw-2);
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-accent);
    font: inherit;
    font-size: var(--sw-size-caption);
    cursor: pointer;
    touch-action: manipulation;
  }
  .fold { margin: -6px 0; }
  .clear:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .sum {
    min-width: 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* The kinds behind the Vehicles count, on a line of their own under the summary. */
  .kinds { white-space: normal; }

  .chipbtn {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    padding: 0 11px;
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-raised);
    color: var(--sw-text-2);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .chipbtn:is(:hover, :focus-visible) {
    background: var(--sw-control);
    color: var(--sw-text);
  }
  .chipbtn[aria-pressed='true'] { background: var(--sw-accent-tint); color: var(--sw-text); box-shadow: inset 0 0 0 1.5px var(--sw-accent); }
  .swatch { width: 8px; height: 8px; border-radius: 50%; background: currentColor; }

  .badge {
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    line-height: 16px;
    text-align: center;
  }

  /* The Filters panel, as wide as the row it drops from, and the day menu under its button. */
  .popover {
    position: absolute;
    top: calc(100% + var(--sw-2));
    right: 0;
    z-index: 30;
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline-strong);
  }

  /* As high as the room under its button, which is at most 226 px down (under a finger). */
  .fpanel { left: 0; display: flex; flex-direction: column; max-height: min(520px, 100dvh - 236px - env(safe-area-inset-top) - env(safe-area-inset-bottom)); }
  .daymenu { min-width: 180px; padding: var(--sw-2); }
  .tick { width: 14px; color: var(--sw-accent); font-weight: var(--sw-weight-bold); }

  .cams hr { border: 0; height: 1px; margin: var(--sw-2) 0; background: var(--sw-hairline); }

  .camrow {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    width: 100%;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    text-align: left;
    cursor: pointer;
  }

  /* The rows' text lines up with the headings and chips over them. */
  .cams { margin: 0 calc(-1 * var(--sw-4)); }
  .box { display: grid; place-items: center; width: 16px; height: 16px; border-radius: 4px; box-shadow: inset 0 0 0 1.5px var(--sw-hairline-strong); color: var(--sw-accent); font-size: 12px; font-weight: var(--sw-weight-bold); }
  .camrow[aria-checked='true'] .box { box-shadow: inset 0 0 0 1.5px var(--sw-accent); background: var(--sw-accent-tint); }
  .group-label {
    margin: var(--sw-2) var(--sw-4) var(--sw-1);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text-2);
  }

  .camname { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .offline { padding: 0 6px; border-radius: var(--sw-r-pill); background: rgba(214, 69, 69, 0.18); color: var(--sw-bad); font-size: var(--sw-size-micro); font-weight: var(--sw-weight-semibold); line-height: 16px; }
  .n { min-width: 24px; color: var(--sw-text-3); font-size: var(--sw-size-caption); font-variant-numeric: tabular-nums; text-align: right; }

  .listcol {
    grid-area: list;
    position: relative;
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    border-right: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
  }

  .eb.compact .listcol { border-right: 0; }

  .scroll {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
  }

  /* Over the list's last rows, so the list stays where it is. */
  .said {
    position: absolute;
    left: var(--sw-4);
    right: var(--sw-4);
    bottom: 34px;
    z-index: 5;
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    padding: 6px 6px 6px 12px;
    border-radius: var(--sw-r-card);
    background: var(--sw-raised);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
    font-size: var(--sw-size-small);
  }

  .said span { flex: 1; min-width: 0; }

  .foot {
    flex: none;
    display: flex;
    justify-content: space-between;
    gap: var(--sw-4);
    padding: var(--sw-3) var(--sw-5);
    border-top: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-micro);
    color: var(--sw-text-3);
    font-variant-numeric: tabular-nums;
  }

  .sec {
    position: sticky;
    top: 0;
    z-index: 2;
    display: flex;
    justify-content: space-between;
    gap: var(--sw-4);
    padding: var(--sw-3) var(--sw-5) var(--sw-2);
    background: var(--sw-chrome);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text-2);
  }

  .sec-count { font-weight: var(--sw-weight-regular); font-variant-numeric: tabular-nums; }

  .pill-wrap {
    position: sticky;
    top: var(--sw-4);
    z-index: 4;
    display: flex;
    justify-content: center;
    height: 0;
    overflow: visible;
    pointer-events: none;
  }

  .newpill {
    pointer-events: auto;
    align-self: flex-start;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    cursor: pointer;
    box-shadow: var(--sw-shadow-panel);
  }

  .scroll:focus-visible {
    background: var(--sw-lift);
  }

  .newpill:is(:hover, :focus-visible) {
    background: var(--sw-accent-hover);
  }

  .skeleton-row { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 10px; align-items: center; padding: var(--sw-3) var(--sw-5); }
  .skel-thumb { width: var(--sw-ev-thumb-w); height: var(--sw-ev-thumb-h); border-radius: 6px; }
  .skel-txt { display: flex; flex-direction: column; gap: 6px; }
  .skel-line { height: 11px; border-radius: 4px; }
  .skel-line.wide { width: 72%; }
  .skel-line.narrow { width: 46%; }

  .sheen {
    background: linear-gradient(100deg, var(--sw-raised) 30%, var(--sw-control) 50%, var(--sw-raised) 70%);
    background-size: 300% 100%;
    animation: sw-skel-sheen 1.4s linear infinite;
  }

  @keyframes sw-skel-sheen {
    from { background-position: 100% 0; }
    to { background-position: -100% 0; }
  }

  .more-row { display: flex; justify-content: center; align-items: center; gap: var(--sw-4); padding: var(--sw-5); color: var(--sw-text-3); font-size: var(--sw-size-caption); }
  /* The server failed and the list tries again by itself: the words in the slow colour, and Retry now. */
  .failing { display: flex; align-items: center; gap: var(--sw-4); padding: var(--sw-3) var(--sw-5) 0; color: var(--sw-slow); font-size: var(--sw-size-caption); }
  .failing p { margin: 0; flex: 1; }

  .empty, .unavailable { padding: var(--sw-9) var(--sw-7); text-align: center; color: var(--sw-text-2); font-size: var(--sw-size-small); line-height: 1.5; }
  .unavailable { grid-column: 1 / -1; grid-row: 1 / -1; align-self: center; }
  .empty p, .unavailable p, .p-empty p { margin: 0; }
  .big { margin-bottom: var(--sw-2) !important; color: var(--sw-text); font-size: var(--sw-size-body); }
  /* Detection not running: a line over the list in the slow colour, the list still below it. */
  .banner { margin: var(--sw-4) var(--sw-5) var(--sw-2); padding: var(--sw-4) var(--sw-5); border-radius: 8px; border: 1px solid color-mix(in srgb, var(--sw-slow) 45%, transparent); background: color-mix(in srgb, var(--sw-slow) 10%, transparent); color: var(--sw-text-2); font-size: var(--sw-size-caption); line-height: 1.45; }
  .banner p { margin: 0; }
  .banner .big { color: var(--sw-slow); font-size: var(--sw-size-small); margin-bottom: var(--sw-1) !important; }
  .note { margin: var(--sw-4) var(--sw-5) var(--sw-1); padding: var(--sw-4) var(--sw-5); border-radius: var(--sw-r-card); background: var(--sw-raised); color: var(--sw-text-2); font-size: var(--sw-size-caption); line-height: 1.45; }
  .slow { margin: 0; padding: var(--sw-3) var(--sw-5) 0; color: var(--sw-slow); font-size: var(--sw-size-caption); }
  .empty-actions { display: flex; justify-content: center; flex-wrap: wrap; gap: var(--sw-4); margin-top: var(--sw-5); }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    white-space: nowrap;
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn.ghost { background: transparent; color: var(--sw-text-2); }
  .btn.ghost:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }
  .btn.icon { width: var(--sw-hit-pointer); padding: 0; }
  .btn.accent { background: var(--sw-accent); color: var(--sw-accent-ink); font-weight: var(--sw-weight-semibold); }

  .player {
    grid-area: player;
    position: relative;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--sw-video);
  }

  .p-head {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3) 10px;
    padding: var(--sw-4) var(--sw-5);
    border-bottom: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
  }

  /* The title keeps its line; where the buttons don't fit beside it they go under it, together, at the right. */
  .p-txt { flex: 1 1 240px; min-width: 0; }
  .p-acts { display: flex; flex-wrap: wrap; justify-content: flex-end; gap: var(--sw-2); margin-left: auto; }
  .p-hl { margin: 0; font-size: 14px; font-weight: var(--sw-weight-semibold); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .p-meta { font-size: var(--sw-size-caption); color: var(--sw-text-2); font-variant-numeric: tabular-nums; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  .p-now { display: inline-flex; align-items: center; gap: 4px; margin-left: var(--sw-2); color: var(--sw-live); font-weight: var(--sw-weight-semibold); }
  .p-now i { width: 6px; height: 6px; border-radius: 50%; background: currentColor; animation: p-now-pulse var(--sw-t-now-pulse) ease-in-out infinite; }
  @keyframes p-now-pulse { 50% { opacity: 0.35; } }
  @media (prefers-reduced-motion: reduce) { .p-now i { animation: none; } }

  .p-view { flex: 1; min-height: 0; display: flex; }

  .p-disabled {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-2);
    padding: var(--sw-5);
    text-align: center;
  }

  .p-disabled .note {
    margin: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
  }

  .p-disabled .note a {
    color: var(--sw-accent);
  }

  .p-empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-2);
    padding: var(--sw-7);
    text-align: center;
    color: var(--sw-text-3);
    font-size: var(--sw-size-small);
    line-height: 1.6;
  }

  .p-empty .big { color: var(--sw-text-2); }
  .p-note {
    flex: none;
    margin: 0;
    padding: var(--sw-2) var(--sw-5);
    border-bottom: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
  }
  kbd { padding: 0 5px; border-radius: 4px; background: var(--sw-raised); color: var(--sw-text-2); font: inherit; font-size: var(--sw-size-caption); box-shadow: inset 0 -1px 0 var(--sw-hairline-strong); }

  .scrim { position: fixed; inset: 0; z-index: 40; border: 0; background: rgba(0, 0, 0, 0.5); }

  .fsheet {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 41;
    display: flex;
    flex-direction: column;
    max-height: 80dvh;
    padding-bottom: env(safe-area-inset-bottom);
    border-radius: var(--sw-r-sheet) var(--sw-r-sheet) 0 0;
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel);
  }

  .body { flex: 1; min-height: 0; overflow-y: auto; padding: var(--sw-6) var(--sw-6) var(--sw-4); }
  .body h3 { margin: var(--sw-5) 0 var(--sw-4); font-size: var(--sw-size-caption); font-weight: var(--sw-weight-semibold); color: var(--sw-text-2); }
  .body h3:first-child { margin-top: 0; }
  .fpanel .body { padding: var(--sw-5) var(--sw-5) var(--sw-2); }
  .fpanel .sheet-foot { padding: var(--sw-4) var(--sw-5); }
  .sheet-foot { flex: none; display: flex; justify-content: space-between; gap: var(--sw-4); padding: var(--sw-5) var(--sw-6); border-top: 1px solid var(--sw-hairline); }

  .cls-person { color: var(--sw-person); }
  .cls-vehicle { color: var(--sw-vehicle); }
  .cls-animal { color: var(--sw-animal); }
  .cls-left_object { color: var(--sw-left-object); }
  .cls-other, .cls-unknown { color: var(--sw-unknown); }
  .cls-motion { color: var(--sw-text-2); }

  /* A finger has no keys to press. */
  @media (pointer: coarse) {
    .keys { display: none; }
  }

  @media (pointer: coarse) {
    .chipbtn, .btn, .camrow, .newpill, .pager, .clear { min-height: var(--sw-hit-touch); }
    /* 44 px: the row, the 8 px over it up to Filters, and 8 of the 10 px under it. */
    .sumrow { min-height: 28px; }
    .clear, .fold { margin: -8px 0; }
    .btn.icon, .pager, .step { width: var(--sw-hit-touch); }
    .step { height: var(--sw-hit-touch); }
  }

  /* Days 44 px wide under a finger in the narrow column: they meet, and the space between them is drawn inside them. */
  @media (pointer: coarse) and (700px <= width < 1000px) {
    .eb { grid-template-columns: 330px minmax(0, 1fr); }
    .days { gap: 0; margin: 0 calc(-1 * var(--sw-1)); }
    .days .dayt[data-day] { border: solid transparent; border-width: 0 var(--sw-1); background-clip: padding-box; }
  }

  @media (prefers-reduced-motion: reduce) {
    .sheen, .dayt.loading .ct, .dayt.loading .bar { animation: none; }
  }
</style>
