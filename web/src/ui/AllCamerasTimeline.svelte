<script lang="ts" module>
  import type { OverviewView } from './timeline/overview';
  import type { OverviewRow } from './timeline/overview-rows';
  import { passFocus } from './pass-focus';

  /** Where the focus goes when a control of the header goes away or can't be pressed any more. */
  const TRACK = ['[data-overview] [role="slider"]'];

  // Keep the span for the visit. The address supplies the shared time when the sheet is mounted.
  let visitSpanUs: number | null = null;

  function initialView(): OverviewView {
    return { spanUs: visitSpanUs ?? OVERVIEW_DEFAULT_SPAN_US, endUs: null };
  }
</script>

<script lang="ts">
  // The all-cameras timeline: a sheet docked under the grid, one thin row per camera in the camera
  // list's order (timeline/overview-rows.ts: the grid's cameras, then the Hidden ones and the Disabled ones, each
  // group under a divider). Hover highlights a tile, clicking or dragging the rows seeks the whole grid, and a pinch
  // or wheel zooms. Coverage comes in one request per group of cameras (OverviewCoverage);
  // with analysis a density strip in each row comes from GET /activity, one request per local day for the rows' cameras.
  import { tick, untrack } from 'svelte';
  import { classCodeToPrimary } from './timeline/track-events';
  import { coverageInRange } from './timeline/coverage';
  import type { ActivityBuckets } from './events/counts';
  import { ICONS } from './grid-icons';
  import { cameraAddress } from './grid-screen';
  import { pageVisible } from './page-visible';
  import { useSession } from './session-context';
  import { classNames } from './tile-activity';
  import { vehicleTypesText } from './events/vehicle-types';
  import {
    activityResolutionUs, densityBins, offlineTailFrom, OVERVIEW_AXIS_PX, OVERVIEW_DEFAULT_SPAN_US,
    OVERVIEW_DENSITY_PX, OVERVIEW_EDGE_PX, OVERVIEW_PRESETS_US, OVERVIEW_ROW_PX, OVERVIEW_SLIDER_MAX, overviewCard, overviewDayUs, overviewHit,
    overviewTimeAt, overviewRange, placeOverviewCard, overviewRangeLabel, overviewSliderToSpan, overviewSpanToSlider, panOverview,
    rowCoverageAt, rowStretches, zoomOverview, type DensityBin, type DensityClass, type RowFootage,
  } from './timeline/overview';
  import { fitRow, HEAD_STEPS } from './timeline/row-fit';
  import { SettledActivityQuery } from './timeline/overview-activity';
  import { OverviewGesture } from './timeline/overview-gesture';
  import { OverviewHold } from './timeline/overview-hold';
  import { OverviewCoverage } from './timeline/overview-loader';
  import { buildOverviewScene, overviewHeightPx, paintOverviewScene, type OverviewRowInput } from './timeline/overview-paint';
  import { readTrackTokens, type TrackTokens } from './timeline/track-tokens';
  import { formatSpanLabel, wheelDeltaPx, wheelIntent, ZOOM_STEP_FACTOR, zoomSpanByWheel } from './timeline/zoom';
  import { formatDayLabel, formatTime } from './timeline/timezone';
  import { calendar, calendarOutcome } from './camera-transport';
  import DayCalendar from './timeline/DayCalendar.svelte';
  import ShortLabel from './timeline/ShortLabel.svelte';
  import SpanPresets from './timeline/SpanPresets.svelte';
  import TimelinePopover from './timeline/TimelinePopover.svelte';
  import ZoomSlider from './timeline/ZoomSlider.svelte';
  import { SEC_US } from './timeline/units';
  import { timeFormat } from './time-format';
  import { diagnosticsOn, testHook } from '../test-hooks';

  let { rows, timeUs, playing, steps, onplay, onstep, onpause, onseek, onpreview, onhover, onclose }: {
    rows: readonly OverviewRow[];
    timeUs: number | null;
    playing: boolean;
    /** What ‹ and › go between (events, or on a server without them recordings), and whether each has somewhere to go. */
    steps: { readonly events: boolean; readonly previous: boolean; readonly next: boolean };
    onplay: () => void;
    onstep: (direction: 'previous' | 'next') => void;
    onpause: () => void;
    onseek: (timeUs: number | null) => void;
    onpreview: (timeUs: number | null) => void;
    /** The camera whose row the pointer is over, or null. */
    onhover: (id: string | null) => void;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const recorder = session.recorder;
  const footage = session.footage;
  const sessionEvents = session.events;

  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const rowPx = OVERVIEW_ROW_PX;

  let nowUs = $state(session.serverNowUs());
  let view = $state.raw<OverviewView>(untrack(() => {
    const initial = initialView();
    const range = overviewRange(initial, nowUs);
    return timeUs !== null && timeUs < range.startUs
      ? zoomOverview(initial, initial.spanUs, nowUs, { timeUs, fraction: 0.5 })
      : initial;
  }));
  $effect(() => { visitSpanUs = view.spanUs; });
  let wasRecorded = false;
  $effect(() => {
    const at = timeUs;
    if (at === null && wasRecorded) untrack(backToNow);
    if (at !== null) untrack(() => {
      if (at < range.startUs || at > range.endUs) {
        view = zoomOverview(view, view.spanUs, session.serverNowUs(), { timeUs: at, fraction: 0.5 });
      }
    });
    wasRecorded = at !== null;
  });
  $effect(() => { if (playing) nowUs = session.serverNowUs(); });
  const following = $derived(view.endUs === null);
  const range = $derived(overviewRange(view, nowUs));
  const rangeLabel = $derived(overviewRangeLabel(range, following, nowUs, timeZone));
  let scrub = $state.raw<{ timeUs: number | null } | null>(null);
  const selectedUs = $derived(scrub ? scrub.timeUs : timeUs);
  $effect(() => { onpreview(scrub?.timeUs ?? null); });
  $effect(() => () => onpreview(null));
  const playheadUs = $derived(selectedUs ?? nowUs);
  const playheadLabel = $derived(selectedUs === null ? 'Live'
    : `${formatDayLabel(selectedUs, nowUs, timeZone)} ${formatTime(selectedUs, timeZone, true)}`);

  let track: HTMLElement;
  let canvas: HTMLCanvasElement;
  let widthPx = $state(0);
  let dpr = $state(window.devicePixelRatio || 1);
  $effect(() => {
    const observer = new ResizeObserver(([entry]) => {
      const width = entry.contentRect.width;
      if (width > 0 && width !== widthPx) widthPx = width;
      dpr = window.devicePixelRatio || 1;
    });
    observer.observe(track);
    return () => observer.disconnect();
  });

  // Now moves on its own: the rows are drawn again when it has moved half a device pixel, at most once a second. The
  // effect reads `nowUs`, so each tick arms the next one. Not in a hidden tab, which is up to date as soon as it shows.
  $effect(() => {
    if (playing || !pageVisible()) return;
    const delayMs = widthPx > 0 ? Math.min(30_000, Math.max(1_000, (view.spanUs / (widthPx * dpr)) / 2 / 1_000)) : 1_000;
    const timer = setTimeout(() => { nowUs = session.serverNowUs(); }, delayMs - (session.serverNowUs() - nowUs) / 1_000);
    return () => clearTimeout(timer);
  });

  // ---- Coverage: one loader for the sheet, one request per group of cameras ----
  const playable = $derived(rows.filter((row) => row.kind !== 'divider' && row.playback).map((row) => row.id));
  let playableKey = '';
  let coverageTick = $state(0);
  const clock = { now: () => performance.now(), after: (ms: number, run: () => void) => { const t = setTimeout(run, ms); return () => clearTimeout(t); } };
  const loader = new OverviewCoverage({
    timeZone: untrack(() => timeZone),
    maxCameras: untrack(() => $recorder?.info.limits?.coverage_max_cameras ?? null),
    maxBuckets: untrack(() => $recorder?.info.limits?.coverage_max_buckets ?? null),
    clock,
    fetchSummary: (query, signal) => session.client.coverageSummary(query, signal),
  });
  $effect(() => loader.subscribe(() => { coverageTick++; }));
  $effect(() => () => loader.dispose());
  $effect(() => {
    const key = playable.join(',');
    if (key === playableKey) return;
    playableKey = key;
    untrack(() => loader.setCameras(playable));
  });
  $effect(() => { loader.setFootage($footage); });
  $effect(() => { if (widthPx > 0) loader.setView(range, view.spanUs, widthPx, nowUs); });

  // ---- Grants: a reset can mean this person's grants changed (the server resets the mirror when they do) ----
  // From the start of a reset (or at once, if the sheet opens during one) until the session has read /session for it
  // (OverviewHold, SessionStore.grants), nothing is asked: the coverage loader lets go of its requests and the activity
  // query names no camera. Then the rows follow the grants (a camera that lost playback turns live-only and leaves its
  // group), and everything is asked for again, once. So no request names a camera that may no longer be played back,
  // which would make the server refuse the whole group, and the other cameras' rows keep loading.
  let holding = $state(false);
  let alive = true;
  $effect(() => () => { alive = false; });
  const holdQuery = () => ({ cameras: [], filter: { kinds: ['object' as const] }, startUs: range.startUs, endUs: Math.min(range.endUs, nowUs + SEC_US), resolutionUs: activityResolution });
  const gate = new OverviewHold(session.grants, {
    hold: () => {
      holding = true;
      loader.suspend();
      activity?.set(holdQuery());
    },
    // After the rows have followed the grants the session just read.
    resume: () => void tick().then(() => {
      if (!alive || gate.held) return;
      holding = false;
      loader.reload();
    }),
  });
  $effect(() => () => gate.dispose());

  // ---- Density: one ActivityBuckets for the rows' cameras ----
  const density = $derived($sessionEvents !== null);
  let buckets = $state.raw<ActivityBuckets | null>(null);
  // The query waits for the view to settle after the first, so a drag or a pan asks once where it stops.
  let activity: SettledActivityQuery | null = null;
  let bucketsTick = $state(0);
  $effect(() => {
    const events = $sessionEvents;
    if (!events) return;
    const made = events.activityBuckets();
    const settled = new SettledActivityQuery(made, clock);
    buckets = made;
    activity = settled;
    const unsubscribe = made.subscribe(() => { bucketsTick++; });
    return () => {
      unsubscribe();
      settled.dispose();
      made.dispose();
      buckets = null;
      activity = null;
    };
  });
  const activityResolution = $derived(activityResolutionUs(view.spanUs, widthPx));
  $effect(() => {
    if (!buckets || widthPx <= 0) return;
    // A change of cameras (holding for a grants change, letting go of it, a visibility refresh) applies at once.
    activity?.set({ cameras: holding ? [] : playable, filter: { kinds: ['object'] }, startUs: range.startUs, endUs: Math.min(range.endUs, nowUs + SEC_US), resolutionUs: activityResolution });
  });
  const names = $derived(classNames($recorder?.info.classes));
  const parents = $derived($sessionEvents?.live.parents ?? new Map());
  const classOf = $derived.by(() => {
    return (code: number): DensityClass => classCodeToPrimary(code, parents, names) ?? 'unknown';
  });

  // ---- What each row draws ----
  const bins = $derived.by((): ReadonlyMap<string, readonly DensityBin[]> | null => {
    void bucketsTick;
    const from = buckets;
    return density && from ? new Map(playable.map((id) => [id, densityBins(from.bucketsFor(id), classOf)])) : null;
  });
  const kept = $derived.by((): (RowFootage | null)[] => {
    void coverageTick;
    return rows.map((row) => {
      if (row.kind === 'divider' || !row.playback) return null;
      const history = loader.historyFor(row.id, nowUs);
      const shown = history ? coverageInRange(history, nowUs, range.startUs, range.endUs) : null;
      return {
        main: shown?.main ?? [],
        subOnly: shown?.subOnly ?? [],
        earliestUs: shown?.earliestUs ?? null,
        loadedFromUs: loader.loadedFrom(row.id),
        loadedUntilUs: loader.loadedUntil(row.id),
        bins: bins?.get(row.id) ?? null,
        // A group the server refused draws its empty well only, as a row without access does.
        noAccess: loader.stateOf(row.id) === 'unavailable',
      };
    });
  });
  // Worked out when the footage, the events, the hours in view or now change, and not as the pointer moves: the track
  // and the card both take it from here.
  const inputs = $derived(rows.map((row, i): OverviewRowInput => ({
    ...rowStretches(kept[i], range, nowUs),
    offlineFromUs: kept[i] && row.kind !== 'divider' ? offlineTailFrom($footage?.get(row.id) ?? null, row.offline) : null,
    faded: row.kind === 'disabled',
    divider: row.kind === 'divider',
  })));

  // ---- Pointing ----
  // The card and tile highlight follow the mouse.
  let hover = $state.raw<{ row: number; x: number; sheetX: number; rowTop: number; headBottom: number } | null>(null);
  $effect(() => {
    const row = hover ? rows[hover.row] : undefined;
    const id = row && row.kind !== 'divider' ? row.id : null;
    untrack(() => onhover(id));
  });
  $effect(() => () => onhover(null));

  const layout = $derived({ widthPx, rowHeightPx: rowPx, axisPx: OVERVIEW_AXIS_PX, rows: rows.length });
  // The range, clock, span and width the canvas last painted, taken as one: a click's time and the live threshold both
  // resolve against what is drawn under the pointer, never a fresher clock or a span still waiting for its frame, so a
  // click after an idle spell or a zoom selects the time it was over.
  type Shown = { range: { startUs: number; endUs: number }; nowUs: number; spanUs: number; widthPx: number };
  let painted: Shown | null = null;
  const shown = (): Shown => painted ?? { range, nowUs, spanUs: range.endUs - range.startUs, widthPx };
  const shownRange = () => shown().range;
  const shownNow = () => shown().nowUs;
  const shownLayout = (at: Shown) => ({ ...layout, widthPx: at.widthPx });
  const local = (event: { clientX: number; clientY: number }) => {
    const box = canvas.getBoundingClientRect();
    return { x: event.clientX - box.left, y: event.clientY - box.top, box };
  };

  function pendingOf(id: string): 'loading' | 'retrying' | 'unavailable' {
    const state = loader.stateOf(id);
    return state === 'loaded' ? 'loading' : state;
  }

  const card = $derived.by(() => {
    if (!hover) return null;
    const row = rows[hover.row];
    const input = inputs[hover.row];
    if (!row || row.kind === 'divider' || !input) return null;
    // The time under the pointer now, whatever has moved under it since it came to rest.
    const at = range.startUs + (hover.x / widthPx) * (range.endUs - range.startUs);
    const there = rowCoverageAt(input, at, nowUs, pendingOf(row.id));
    return overviewCard({ name: row.name, timeUs: at, nowUs, timeZone, density, ...there, vehicleTypes: (byType) => vehicleTypesText(byType, names, parents), disabled: row.kind === 'disabled' });
  });
  // Beside the pointer, inside the sheet's visible box and under its header, with one camera or many and wherever the
  // rows have scrolled. Hidden until it has been measured once.
  let sheet: HTMLElement;
  let head: HTMLElement;
  let headText: HTMLElement;
  let headFit = $state('');
  $effect(() => fitRow(head, headText, HEAD_STEPS, (steps) => { headFit = steps; }, '.range'));
  let sheetWidth = $state(0);
  let sheetHeight = $state(0);
  let cardWidth = $state(0);
  let cardHeight = $state(0);
  const cardPlace = $derived(hover && cardWidth > 0 ? placeOverviewCard({
    x: hover.sheetX, rowTop: hover.rowTop, rowBottom: hover.rowTop + rowPx, headBottom: hover.headBottom,
    width: cardWidth, height: cardHeight, boundsWidth: sheetWidth, boundsHeight: sheetHeight,
  }) : null);
  function hoverAt(at: { x: number; y: number; box: DOMRect }) {
    const snapshot = shown();
    const hit = overviewHit(at.x, at.y, shownLayout(snapshot), snapshot.range);
    // A divider is a line between groups, not a row to point at.
    if (!hit || rows[hit.row]?.kind === 'divider') return null;
    const sheetBox = sheet.getBoundingClientRect();
    return {
      row: hit.row, x: at.x,
      sheetX: at.box.left - sheetBox.left - sheet.clientLeft + at.x,
      rowTop: at.box.top - sheetBox.top - sheet.clientTop + OVERVIEW_AXIS_PX + hit.row * rowPx,
      headBottom: head.offsetTop + head.offsetHeight,
    };
  }

  const gesture = new OverviewGesture({
    view: () => view,
    setView: (next) => { view = next; },
    nowUs: () => nowUs,
    widthPx: () => widthPx,
    shownRange,
  });
  const pointerOf = (event: PointerEvent) => ({ id: event.pointerId, ...local(event), kind: event.pointerType === 'mouse' ? 'mouse' as const : 'touch' as const });

  function seekAt(x: number) {
    const at = shown();
    return overviewTimeAt(x, at.range, at.nowUs, at.widthPx);
  }

  function onpointerdown(event: PointerEvent) {
    if (event.button !== 0 && event.pointerType === 'mouse') return;
    const point = pointerOf(event);
    // Drag the axis or Shift-drag to pan. A second finger turns either kind of press into a pinch.
    if (gesture.pressed) scrub = null;
    const seeks = point.y >= OVERVIEW_AXIS_PX && !event.shiftKey;
    if (seeks) onpause();
    gesture.down(point, seeks);
    try {
      track.setPointerCapture(event.pointerId);
    } catch {
      // A pointer the browser no longer tracks cannot be captured.
    }
  }

  function onpointermove(event: PointerEvent) {
    const pointer = pointerOf(event);
    const did = gesture.move(pointer);
    if (did === 'pan' || did === 'pinch' || did === 'scrub') hover = null;
    if (did === 'scrub') scrub = { timeUs: seekAt(pointer.x) };
    if (did === 'hover' && event.pointerType === 'mouse') hover = hoverAt(pointer);
  }

  function onpointerup(event: PointerEvent) {
    if (gesture.up(event.pointerId, event.type !== 'pointerup')) {
      hover = null;
      onseek(seekAt(local(event).x));
    }
    scrub = null;
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const key = event.key;
    if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'].includes(key)) return;
    event.preventDefault();
    const step = Math.max(SEC_US, Math.round(view.spanUs / 100));
    const delta = key === 'ArrowLeft' || key === 'ArrowDown' ? -step : step;
    const at = key === 'Home' ? range.startUs : playheadUs + delta;
    onseek(key === 'End' || at >= nowUs ? null : Math.round(Math.max(0, range.startUs, at)));
  }

  function onpointerleave(event: PointerEvent) {
    if (event.pointerType === 'mouse' && !gesture.pressed) hover = null;
  }

  $effect(() => {
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      nowUs = session.serverNowUs();
      const intent = wheelIntent(event.deltaX, event.deltaY, event.shiftKey);
      const delta = wheelDeltaPx(intent.deltaPx, event.deltaMode, widthPx);
      if (intent.kind === 'pan') {
        view = panOverview(view, (delta / widthPx) * view.spanUs, nowUs);
        return;
      }
      const at = local(event);
      const fraction = Math.min(1, Math.max(0, at.x / widthPx));
      const shown = shownRange();
      view = zoomOverview(view, zoomSpanByWheel(view.spanUs, delta, event.ctrlKey), nowUs, { timeUs: shown.startUs + fraction * (shown.endUs - shown.startUs), fraction });
    };
    track.addEventListener('wheel', onWheel, { passive: false });
    return () => track.removeEventListener('wheel', onWheel);
  });

  // ---- Zoom and now ----
  function zoomTo(spanUs: number) {
    nowUs = session.serverNowUs();
    view = zoomOverview(view, spanUs, nowUs);
  }
  function backToNow() {
    nowUs = session.serverNowUs();
    view = { spanUs: view.spanUs, endUs: null };
  }

  // ---- Days ----
  const dayUs = $derived(overviewDayUs(range, following, selectedUs, nowUs));
  // The oldest footage of any row that can be played back: the footage mirror's, or without one the coverage read.
  const earliestUs = $derived.by(() => {
    const times = playable.flatMap((id) => { const kept = $footage?.get(id); return [kept?.main?.earliest_us, kept?.sub?.earliest_us]; });
    const known = [times, kept.map((row) => row?.earliestUs)].map((each) => each.filter((us): us is number => us != null)).find((each) => each.length);
    return known ? Math.min(...known) : null;
  });
  // The calendar goes by where the grid is, not by the hours in view: the day it is on, and its time of day.
  const dayFrom = $derived({ live: timeUs === null, playheadUs: timeUs ?? nowUs, nowUs, earliestUs, timeZone });
  /** The hours in view are not the grid's own, so that picking the day it is on brings them back (`pickDay`). */
  const away = $derived(timeUs === null ? !following : timeUs < range.startUs || timeUs > range.endUs);
  /** That day at the same time of day, as the camera's calendar does; for the day the grid is on, the hours it is at. */
  function pickDay(key: string) {
    nowUs = session.serverNowUs();
    const outcome = calendarOutcome(dayFrom, key);
    if (outcome.kind === 'none') {
      if (timeUs === null) backToNow();
      else if (away) view = zoomOverview(view, view.spanUs, nowUs, { timeUs, fraction: 0.5 });
      return;
    }
    onpause();
    if (outcome.kind === 'live') backToNow();
    onseek(outcome.kind === 'live' ? null : outcome.timeUs);
  }

  // ---- Drawing ----
  let tokens: TrackTokens | null = null;
  let bad = '';
  const heightPx = $derived(overviewHeightPx(rows.length, rowPx, OVERVIEW_AXIS_PX));
  let frame = 0;
  let drawn: { kind: string; row: number | null; x: number; w: number; fill: string; cls: string | null }[] = [];
  let drawnLabels: string[] = [];
  $effect(() => {
    // The tick labels are written in the frame below: a change of the time format draws them again.
    void timeFormat();
    const scene = widthPx > 0 ? { range, nowUs, widthPx, dpr, rows: inputs, hoverRow: hover?.row ?? null, hoverX: hover?.x ?? null, selectedUs, dragging: scrub !== null, rowPx } : null;
    if (!scene) return;
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      if (!tokens) {
        const style = getComputedStyle(canvas);
        tokens = readTrackTokens((name) => style.getPropertyValue(name));
        bad = style.getPropertyValue('--sw-bad').trim();
      }
      const built = buildOverviewScene({
        range: scene.range, nowUs: scene.nowUs, widthPx: scene.widthPx, dpr: scene.dpr, rowHeightPx: scene.rowPx,
        selectedUs: scene.selectedUs, dragging: scene.dragging, axisPx: OVERVIEW_AXIS_PX, densityPx: OVERVIEW_DENSITY_PX, edgePx: OVERVIEW_EDGE_PX, hatchPx: tokens.sizes.hatch, timeZone,
        rows: scene.rows, hoverRow: scene.hoverRow, hoverX: scene.hoverX,
        colours: { ...tokens.colours, bad },
        font: { family: tokens.fonts.family, sizePx: tokens.sizes.tickLabelSize, weightMedium: tokens.fonts.weightMedium, weightBold: tokens.fonts.weightBold },
      });
      if (canvas.width !== built.width) canvas.width = built.width;
      if (canvas.height !== built.height) canvas.height = built.height;
      const ctx = canvas.getContext('2d');
      if (ctx) paintOverviewScene(ctx, built, scene.dpr, tokens.sizes.hatch);
      painted = { range: scene.range, nowUs: scene.nowUs, spanUs: scene.range.endUs - scene.range.startUs, widthPx: scene.widthPx };
      // What was drawn, for the tests' `swOverview` only.
      if (__SW_TEST_HOOKS__) drawnLabels = built.labels.map((label) => label.text);
      if (__SW_TEST_HOOKS__) drawn = built.fills.filter((fill) => fill.kind === 'density' || fill.kind === 'recorded' || fill.kind === 'sub-only' || fill.kind === 'offline')
        .map((fill) => ({ kind: fill.kind, row: fill.row, x: fill.x / scene.dpr, w: fill.w / scene.dpr, fill: fill.fill, cls: fill.cls ?? null }));
    });
    return () => cancelAnimationFrame(frame);
  });

  // For tests, with the diagnostics switch on: requests made, the view, the layout, and what was drawn (fills by kind,
  // in CSS pixels), never a picture.
  if (__SW_TEST_HOOKS__) $effect(() => {
    if (!diagnosticsOn()) return;
    return testHook('swOverview', () => ({
      requests: loader.requests, inFlight: loader.inFlight, failed: [...loader.failed],
      painted: painted !== null, range: { ...shownRange() }, spanUs: shown().spanUs, pendingSpanUs: view.spanUs, following, nowUs: shownNow(), playheadUs: selectedUs ?? shownNow(), widthPx, rowPx, axisPx: OVERVIEW_AXIS_PX,
      rows: rows.map((row) => ({ id: row.id, loadedFrom: loader.loadedFrom(row.id) })),
      density, activityResolutionUs: activityResolution, activityLoaded: buckets ? [...buckets.loadedDays] : [],
      drawn, labels: drawnLabels,
    }));
  });

  const legend = [{ cls: 'recorded', text: 'Recorded' }];
  const activityLegend = [
    { cls: 'person', text: 'Person' },
    { cls: 'vehicle', text: 'Vehicle' },
    { cls: 'animal', text: 'Animal' },
    { cls: 'unknown', text: 'Motion' },
  ];
  const stepWord = $derived(steps.events ? 'event' : 'recording');
  const spanLabel = $derived(formatSpanLabel(view.spanUs));
</script>

{#snippet legendItems()}
  {#each density ? [...legend, ...activityLegend] : legend as item (item.cls)}
    <span><span class="swatch" data-cls={item.cls}></span>{item.text}</span>
  {/each}
{/snippet}

<section class="ov" aria-label="All-cameras timeline" data-overview bind:this={sheet} bind:clientWidth={sheetWidth} bind:clientHeight={sheetHeight}>
  <div class="head" class:recorded={timeUs !== null} class:away={!following} data-fit={headFit} bind:this={head}>
    <span class="text-size" aria-hidden="true" bind:this={headText}></span>
    <h2 class="title">All cameras</h2>
    <TimelinePopover role="dialog" label="Go to a day">
      {#snippet trigger({ open, toggle })}
        <button type="button" class="day" title="Go to a day" aria-haspopup="dialog" aria-expanded={open} onclick={() => { nowUs = session.serverNowUs(); toggle(); }} data-overview-day>
          <svg viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.calendar} /></svg>
          <ShortLabel text={formatDayLabel(dayUs, nowUs, timeZone)} />
        </button>
      {/snippet}
      {#snippet panel(close)}
        <DayCalendar calendar={calendar(dayFrom)} oldest={earliestUs === null ? '' : `${formatDayLabel(earliestUs, nowUs, timeZone)} ${formatTime(earliestUs, timeZone)}`}
          {away} onpick={(key) => { close(); pickDay(key); }} />
      {/snippet}
    </TimelinePopover>
    <span class="range" data-overview-range data-ticks>{rangeLabel}</span>
    <span class="spacer"></span>
    <span class="legend" data-overview-legend>{@render legendItems()}</span>
    <span class="legend-toggle">
      <TimelinePopover role="dialog" label="Timeline legend">
        {#snippet trigger({ open, toggle })}
          <button type="button" class="icon" aria-label="Timeline legend" title="Timeline legend" aria-haspopup="dialog" aria-expanded={open} onclick={toggle}>
            <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" /><path d="M8 7v4m0-6v.1" /></svg>
          </button>
        {/snippet}
        {#snippet panel()}<span class="legend expanded" data-overview-legend>{@render legendItems()}</span>{/snippet}
      </TimelinePopover>
    </span>
    <span class="zoom">
      <span class="slide">
        <button type="button" class="icon" aria-label="Zoom out" title="Zoom out" onclick={() => zoomTo(view.spanUs * ZOOM_STEP_FACTOR)}>
          <svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="8.5" cy="8.5" r="5" /><path d="M12.2 12.2 16.5 16.5M6.3 8.5h4.4" /></svg>
        </button>
        <ZoomSlider value={overviewSpanToSlider(view.spanUs)} max={OVERVIEW_SLIDER_MAX} valueText={spanLabel}
          onslide={(value) => zoomTo(overviewSliderToSpan(value))} data-overview-zoom />
        <button type="button" class="icon" aria-label="Zoom in" title="Zoom in" onclick={() => zoomTo(view.spanUs / ZOOM_STEP_FACTOR)}>
          <svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="8.5" cy="8.5" r="5" /><path d="M12.2 12.2 16.5 16.5M6.3 8.5h4.4M8.5 6.3v4.4" /></svg>
        </button>
      </span>
      <TimelinePopover role="menu" label="Timeline zoom">
        {#snippet trigger({ open, toggle })}
          <button type="button" class="span-label" aria-label="Timeline zoom, {spanLabel}" title="Timeline zoom" aria-haspopup="menu" aria-expanded={open}
            onclick={toggle} data-overview-span><ShortLabel text={spanLabel} /></button>
        {/snippet}
        {#snippet panel(close)}
          <SpanPresets options={OVERVIEW_PRESETS_US} spanUs={view.spanUs} onpick={(spanUs) => { close(); zoomTo(spanUs); }} />
        {/snippet}
      </TimelinePopover>
    </span>
    <!-- While live, ‹ goes back to the newest event; there is nothing to play or to step on to. -->
    {#if timeUs !== null || steps.events}
      <div class="play-controls">
        <button type="button" class="icon" aria-label="Previous {stepWord}" aria-keyshortcuts="[" title="Previous {stepWord} ([)" use:passFocus={TRACK}
          disabled={!steps.previous} onclick={() => onstep('previous')}>
          <svg class="solid" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.previousEvent} /></svg>
        </button>
        {#if timeUs !== null}
          <button type="button" class="icon play" use:passFocus={TRACK} aria-label={playing ? 'Pause' : 'Play'} aria-keyshortcuts="Space" title="{playing ? 'Pause' : 'Play'} (Space)" onclick={onplay}>
            {#if playing}
              <svg class="solid" viewBox="0 0 20 20" aria-hidden="true"><rect x="5.5" y="4.5" width="3" height="11" rx="1" /><rect x="11.5" y="4.5" width="3" height="11" rx="1" /></svg>
            {:else}
              <svg class="solid" viewBox="0 0 20 20" aria-hidden="true"><path d="M6.5 4.5v11l9-5.5z" /></svg>
            {/if}
          </button>
          <button type="button" class="icon" aria-label="Next {stepWord}" aria-keyshortcuts="]" title="Next {stepWord} (])" use:passFocus={TRACK}
            disabled={!steps.next} onclick={() => onstep('next')}>
            <svg class="solid" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.nextEvent} /></svg>
          </button>
        {/if}
      </div>
    {/if}
    {#if timeUs !== null}
      <button type="button" class="now" use:passFocus={TRACK} onclick={() => onseek(null)}>Go live</button>
    {/if}
    {#if !following}
      <button type="button" class="now to-now" use:passFocus={TRACK} title="Show the hours up to now" onclick={backToNow} data-overview-now>Now</button>
    {/if}
    <button type="button" class="icon close" aria-label="Close the all-cameras timeline" aria-keyshortcuts="T" title="Close (T or Esc)" onclick={onclose}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8" /></svg>
    </button>
  </div>
  <div class="body">
    <ul class="names" style:padding-top="{OVERVIEW_AXIS_PX}px">
      {#each rows as row, index (row.id)}
        <li style:height="{rowPx}px" class:divider={row.kind === 'divider'}>
          {#if row.kind === 'divider'}
            <span class="divider-words" data-overview-divider={row.name}>{row.name}</span>
          {:else if row.kind === 'disabled'}
            <span
              class="disabled"
              class:hovered={hover?.row === index}
              title="{row.name} is disabled"
              data-overview-row={row.id}
              data-overview-disabled
            >{row.name}</span>
          {:else}
          <a
            href={cameraAddress(row.id, row.playback ? timeUs : null, true) ?? undefined}
            class:hovered={hover?.row === index}
            title={row.name}
            aria-label="{row.name}, open with its timeline"
            data-overview-row={row.id}
            onpointerenter={(event) => { if (event.pointerType === 'mouse') onhover(row.id); }}
            onpointerleave={(event) => { if (event.pointerType === 'mouse') onhover(hover ? (rows[hover.row]?.id ?? null) : null); }}
          >{row.name}</a>
          {/if}
        </li>
      {/each}
    </ul>
    <div
      class="track"
      bind:this={track}
      role="slider"
      tabindex="0"
      aria-label="Timeline"
      aria-valuemin={Math.max(0, Math.round(range.startUs / SEC_US))}
      aria-valuemax={Math.round(nowUs / SEC_US)}
      aria-valuenow={Math.round(Math.min(nowUs, Math.max(0, range.startUs, playheadUs)) / SEC_US)}
      aria-valuetext={playheadLabel}
      {onkeydown}
      {onpointerdown}
      {onpointermove}
      {onpointerup}
      onpointercancel={onpointerup}
      onlostpointercapture={onpointerup}
      {onpointerleave}
    >
      <canvas bind:this={canvas} aria-hidden="true" data-overview-canvas style:height="{heightPx}px"></canvas>
    </div>
  </div>
  {#if card}
    <div
      class="card"
      class:measuring={!cardPlace}
      style:left="{cardPlace?.left ?? 0}px"
      style:top="{cardPlace?.top ?? 0}px"
      bind:offsetWidth={cardWidth}
      bind:offsetHeight={cardHeight}
      data-overview-card
    >
      <div class="card-line"><b title={card.title} data-overview-card-name>{card.title}</b><span class="num">· {card.time}</span></div>
      {#if card.parts.length || card.note}
        <div class="card-parts">
          {#each card.parts as part (part.cls)}<span><span class="swatch" data-cls={part.cls}></span>{part.text}</span>{/each}
          {#if card.note}<span>{card.note}</span>{/if}
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .ov {
    flex: none;
    position: relative;
    z-index: 3;
    display: flex;
    flex-direction: column;
    max-height: 45%;
    /* Room under the last row: a window's rounded bottom corners would otherwise clip the row against its edge. */
    padding: 0 var(--sw-3) max(var(--sw-5), env(safe-area-inset-bottom));
    background: var(--sw-chrome);
    border-top: 1px solid var(--sw-hairline-strong);
    box-shadow: var(--sw-shadow-panel);
    animation: ov-up var(--sw-t-panel-in) var(--sw-ease-out);
  }

  @keyframes ov-up {
    from { transform: translateY(24px); opacity: 0; }
    to { transform: none; opacity: 1; }
  }

  .head {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    min-height: 32px;
    padding: var(--sw-2) 0 var(--sw-1);
    font-size: var(--sw-size-small);
  }

  /* Each keeps its width, so what there is no room for runs past the end and is given up (`data-fit`, below). */
  .head > * {
    flex: none;
  }

  .text-size {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
  }

  .text-size::before {
    content: '0000';
  }

  .title {
    margin: 0;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    white-space: nowrap;
  }

  .head > .range {
    flex: 0 1 auto;
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    min-width: 0;
  }

  .head > .spacer {
    flex: 1;
  }

  .legend {
    display: flex;
    align-items: center;
    gap: var(--sw-1);
    color: var(--sw-text-2);
    font-size: var(--sw-size-micro);
    white-space: nowrap;
  }

  .swatch {
    display: inline-block;
    width: 8px;
    height: 8px;
    margin: 0 var(--sw-2) 0 var(--sw-3);
    border-radius: 2px;
    background: var(--sw-unknown);
  }

  .card .swatch {
    margin-left: 0;
  }

  .swatch[data-cls="person"] { background: var(--sw-person); }
  .swatch[data-cls="vehicle"] { background: var(--sw-vehicle); }
  .swatch[data-cls="animal"] { background: var(--sw-animal); }
  /* As a row draws footage: the grey band with its brighter edge. */
  .swatch[data-cls="recorded"] {
    background: linear-gradient(to top, var(--sw-coverage-edge) 3px, var(--sw-coverage) 3px);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .legend.expanded {
    flex-wrap: wrap;
    row-gap: var(--sw-3);
    padding: var(--sw-3) var(--sw-2);
  }

  .legend-toggle { display: none; }

  .play-controls {
    display: flex;
    align-items: center;
    gap: var(--sw-1);
    white-space: nowrap;
  }

  button:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  .zoom,
  .slide {
    --zoom-slider-w: 110px;

    display: flex;
    align-items: center;
    gap: var(--sw-1);
  }

  .span-label {
    justify-content: flex-start;
    /* Room for "12 h 30 min", so the slider beside it stays while it is dragged. */
    min-width: 84px;
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: var(--sw-hit-pointer);
    min-height: 32px;
    padding: 0 var(--sw-2);
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text-2);
    font: inherit;
    cursor: pointer;
    touch-action: manipulation;
  }

  /* A focused control looks like a hovered one: no ring. */
  button:is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  button.icon {
    padding: 0;
  }

  button svg {
    flex: none;
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Play and pause, drawn 11.5 px high, as the Mac's. */
  button svg.solid {
    width: 21px;
    height: 21px;
    fill: currentColor;
    stroke: none;
  }

  .day {
    gap: var(--sw-3);
    min-width: 48px;
    padding: 0 var(--sw-4);
    background: var(--sw-raised);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    white-space: nowrap;
  }

  .day:is(:hover, :focus-visible),
  .day[aria-expanded="true"] {
    background: var(--sw-control-hover);
    color: var(--sw-text);
  }

  .play {
    color: var(--sw-text);
  }

  .now {
    flex: none;
    padding: 0 var(--sw-4);
    color: var(--sw-text);
    white-space: nowrap;
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .body {
    display: grid;
    grid-template-columns: 124px minmax(0, 1fr);
    gap: var(--sw-2);
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
  }

  .names {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .names li {
    display: flex;
    align-items: center;
    min-width: 0;
  }

  /* The whole cell answers, not only the letters. */
  .names a,
  .names .disabled {
    flex: 1;
    min-width: 0;
    height: 100%;
    overflow: hidden;
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-medium);
    line-height: 22px;
    text-decoration: none;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .names a {
    color: var(--sw-text-2);
  }

  .names a:is(:hover, :focus-visible),
  .names a.hovered {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .names .disabled {
    color: var(--sw-text-3);
  }

  .names li.divider {
    border-top: 1px solid var(--sw-hairline-strong);
  }

  .divider-words {
    overflow: hidden;
    color: var(--sw-text-3);
    font-size: var(--sw-size-micro);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .track {
    position: relative;
    min-width: 0;
    cursor: crosshair;
    touch-action: pan-y;
    user-select: none;
    -webkit-user-select: none;
  }

  .track:focus-visible {
    background: var(--sw-lift);
  }

  canvas {
    display: block;
    width: 100%;
  }

  /* At most the sheet's width less 4 px each side (placeOverviewCard's edge): a long name is cut short (its full text
     in the title) and the counts wrap, so the card fits whatever its text. */
  .card {
    position: absolute;
    z-index: 5;
    box-sizing: border-box;
    max-width: calc(100% - 8px);
    padding: 7px 10px;
    border-radius: var(--sw-r-card);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline-strong);
    font-size: var(--sw-size-caption);
    white-space: nowrap;
    pointer-events: none;
  }

  .card.measuring {
    visibility: hidden;
  }

  .card-line {
    display: flex;
    gap: 0.3em;
  }

  .card-line {
    font-weight: var(--sw-weight-semibold);
  }

  .card-line b {
    min-width: 0;
    font-weight: inherit;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .card-line .num {
    flex: none;
  }

  .card-parts {
    display: flex;
    flex-wrap: wrap;
    gap: 2px var(--sw-2);
    margin-top: 3px;
    color: var(--sw-text-2);
  }

  .num {
    font-variant-numeric: tabular-nums;
  }

  /* What the header gives up, a step at a time (timeline/row-fit.ts has the order). */
  .head[data-fit~='range'] .range,
  .head[data-fit~='legend'] .legend:not(.expanded),
  .head[data-fit~='slide'] .slide,
  .head[data-fit~='title'] .title,
  .head[data-fit~='words'] :global([data-drop]),
  .head[data-fit~='day-word'] .day :global(span),
  .recorded[data-fit~='now'] .to-now {
    display: none;
  }

  .head[data-fit~='legend'] .legend-toggle { display: inline-flex; }

  .head[data-fit~='info'] .legend-toggle,
  .head[data-fit~='day'] .day {
    display: none;
  }

  /* Nothing given up may change the header's height: that would move the grid while the header is being fitted. */
  .head[data-fit~='tight'] { gap: var(--sw-1); }

  .head[data-fit~='tight']:not([data-fit~='day-word']) .day svg { display: none; }

  .head[data-fit~='tight'] .span-label {
    justify-content: center;
    min-width: 44px;
    padding: 0 var(--sw-2);
  }

  .head[data-fit~='tight'] .now { padding: 0 var(--sw-3); }

  .head[data-fit~='day-word'] .day {
    min-width: 44px;
    padding: 0;
  }

  @media (max-width: 699px) {
    .head { padding: 0; }

    .ov {
      max-height: 50%;
      padding: var(--sw-1) var(--sw-2) max(var(--sw-2), env(safe-area-inset-bottom));
    }

    .body {
      grid-template-columns: 76px minmax(0, 1fr);
    }
  }

  @media (pointer: coarse) {
    button {
      min-width: var(--sw-hit-touch);
      min-height: var(--sw-hit-touch);
    }

    .head {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
