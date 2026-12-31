<!--
  A lab page for the timeline track, at /#timeline-lab: invented cases, a fixed "now", and the span, track model,
  pointer sizes and clock to choose from. It makes no server calls and needs no sign-in. The browser tests and the
  owner use it until the camera view can show the track. Remove this folder and its line in App.svelte then.

  With gestures on (the default; `gestures=0` turns them off and shows the bare TimelineTrack) the track can be driven
  with a mouse, a finger, a trackpad and a wheel, and the lab shows what the track reports: the time under the playhead
  while scrubbing and whether it is snapped, the last committed time, whether the view is live, and how many commits
  and go-live reports there have been. The lab owns the view and the live flag, as the camera view will: it follows now
  while live and no gesture is under way, and takes the view a gesture leaves. `tall=1` makes the page tall enough to
  scroll, `wide=1` wide enough to scroll sideways, and the track can be removed and put back.

  The preview card: with gestures on, the track is PreviewTrack (the track, its gestures and the card
  together, as a camera view will place it), and the card's state is on its layer as data attributes for the tests;
  every hover report is logged as `hovers`. `card=compact` picks the compact card of the phone landscape overlay, and
  `gallery=1` lays out every state the card can show with its worst-case content, each a real card, for the measured
  check. The card's picture here is a drawn placeholder (an SVG with the frame's time on it), never an image or video.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import PreviewCard from '../PreviewCard.svelte';
  import type { CardPicture } from '../card-place';
  import { testHook } from '../../../test-hooks';
  import type { TrackDrawKind } from '../track-redraw';
  import PreviewTrack from '../PreviewTrack.svelte';
  import type { HoverPoint } from '../track-gestures';
  import TimelineTrack from '../TimelineTrack.svelte';
  import { prepareCoverageHistory } from '../coverage';
  import { isPlainMotion, trackItemsBuilds, type ClusterPill, type TimelineEvent } from '../events';
  import { formatTime, zonedParts } from '../timezone';
  import { GALLERY } from './gallery';
  import type { TimelineView } from '../view';
  import { formatSpanLabel } from '../zoom';
  import { motionWakeDelayMs } from '../track-redraw';
  import {
    formatCardLabExtras,
    formatLabHashWith,
    LAB_CASES,
    LAB_FAST_CLOCK_MS,
    LAB_SPANS_US,
    labCase,
    labView,
    parseCardLabExtras,
    parseLabExtras,
    parseLabHash,
    type CardLabExtras,
    type LabExtras,
    type LabSettings,
  } from './cases';

  /** One thing the track reported, stamped with performance.now(). */
  type LabReport =
    | { kind: 'scrub'; timeUs: number; snapped: boolean; at: number }
    | { kind: 'scrub-end' | 'live'; at: number }
    | { kind: 'commit'; timeUs: number; at: number };

  interface LabHooks {
    draws: number;
    drawMs: number[];
    /** Draws that built the scene (the rest painted the scene the track had again), and the times of each kind. */
    scenes: number;
    /** Total buildTrackItems calls in the page (to prove hover and live ticks reuse TimelineTrack's layout). */
    readonly itemBuilds: number;
    sceneMs: number[];
    repaintMs: number[];
    pulseMs: number[];
    width: number;
    /** The now the lab last handed the track, and how many times it has changed. */
    nowUs: number;
    nowChanges: number;
    /** Draws `count` times in a row, whatever changed, and returns each draw's time in milliseconds. */
    redraw(count: number): number[];
    /** The view the lab holds and whether it is live. */
    view: TimelineView | null;
    live: boolean;
    busy: boolean;
    /** Everything the track reported, in order. */
    reports: LabReport[];
    commits: number;
    lives: number;
    /** Event marks or motion ticks picked by tap/click, in order. */
    picks: Array<{ event: TimelineEvent; at: number }>;
    /** Cluster pills tapped, with their target zoomed view, in order. */
    clusters: Array<{ cluster: ClusterPill; view: TimelineView; at: number }>;
    mounted: boolean;
    /** Removes the track (false) or puts it back (true). */
    setMounted(on: boolean): void;
    /** Takes away any gesture under way, through the track's own cancel(). */
    cancel(): void;
    /** Every hover report, in order, stamped with performance.now(); null for a hover's end. */
    hovers: Array<{ hover: HoverPoint | null; at: number }>;
    /** What the track's card gave its picture snippet, each time it changed. */
    pictures: Array<CardPicture & { at: number }>;
    /** Every size a resize observer reported for the element the track's card's picture snippet draws. */
    pictureSizes: string[];
  }

  let settings = $state<LabSettings>(parseLabHash(location.hash));
  let extras = $state<LabExtras>(parseLabExtras(location.hash));
  let cardExtras = $state<CardLabExtras>(parseCardLabExtras(location.hash));
  const chosen = $derived(labCase(settings.caseId));
  let width = $state(0);
  let nowUs = $state(labCase(parseLabHash(location.hash).caseId).nowUs);
  let draws = $state(0);
  let lastMs = $state(0);
  let track: ReturnType<typeof TimelineTrack> | ReturnType<typeof PreviewTrack> | undefined = $state();

  // The lab owns the view and the live flag, as the camera view will.
  const first = parseLabHash(location.hash);
  let live = $state(labCase(first.caseId).live);
  let view = $state<TimelineView>(labView(labCase(first.caseId), first, 1, labCase(first.caseId).nowUs));
  let busy = $state(false);
  let mounted = $state(true);
  let scrub = $state<{ timeUs: number; snapped: boolean } | null>(null);
  let committedUs = $state<number | null>(null);
  let commits = $state(0);
  let lives = $state(0);
  // The lab is the track's parent: it prepares coverage once per case, at the case's now (the clock only runs on
  // from there), and hands the same history to every draw.
  const coverage = $derived(
    prepareCoverageHistory({
      ...chosen.coverage,
      nowUs: chosen.nowUs,
      loadedDays: chosen.loadedDays,
      timeZone: chosen.timeZone,
    }),
  );

  const EMPTY_EVENTS: readonly TimelineEvent[] = [];
  const events = $derived.by(() => {
    const raw = chosen.events;
    if (!raw || raw.length === 0) return EMPTY_EVENTS;
    if (chosen.plainMotion === 'hidden') return raw.filter((e) => !isPlainMotion(e));
    return raw;
  });
  const selectedEventId = $derived(chosen.selectedEventId ?? null);
  const plainMotion = $derived(chosen.plainMotion ?? 'faint');

  const hooks: LabHooks = {
    draws: 0,
    drawMs: [],
    scenes: 0,
    get itemBuilds() {
      return trackItemsBuilds();
    },
    sceneMs: [],
    repaintMs: [],
    pulseMs: [],
    width: 0,
    nowUs: 0,
    nowChanges: 0,
    redraw(count) {
      const out: number[] = [];
      for (let i = 0; i < count; i++) out.push(track?.redrawNow() ?? 0);
      return out;
    },
    view: null,
    live: false,
    busy: false,
    reports: [],
    commits: 0,
    lives: 0,
    picks: [],
    clusters: [],
    mounted: true,
    setMounted(on) {
      mounted = on;
      hooks.mounted = on;
    },
    cancel() {
      if (track && 'cancel' in track) track.cancel();
    },
    hovers: [],
    pictures: [],
    pictureSizes: [],
  };

  // The time under a hovering mouse, for the key picture the lab makes up (`key=` seconds before the card's time).
  let hoverUs = $state<number | null>(null);
  const keyPictureTimeUs = $derived.by(() => {
    const before = cardExtras.keyBeforeS ?? 0;
    const at = scrub?.timeUs ?? hoverUs;
    return before > 0 && at !== null ? at - before * 1_000_000 : null;
  });

  /** Records what the track's card gives its picture snippet (the gallery's cards are left out). */
  function recordPicture(el: Element, p: CardPicture): void {
    if (!el.closest('.sw-card-layer')) return;
    hooks.pictures.push({ frameTimeUs: p.frameTimeUs, up: p.up, size: p.size, at: performance.now() });
    if (hooks.pictures.length > 4_000) hooks.pictures.splice(0, 2_000);
  }

  /** Watches the size of the element the track's card's picture snippet draws, as a canvas there would. */
  function watchPictureSize(el: Element): (() => void) | void {
    if (!el.closest('.sw-card-layer')) return;
    const observer = new ResizeObserver((entries) => {
      for (const e of entries) hooks.pictureSizes.push(`${Math.round(e.contentRect.width)}×${Math.round(e.contentRect.height)}`);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }

  function onhover(hover: HoverPoint | null): void {
    hoverUs = hover?.timeUs ?? null;
    hooks.hovers.push({ hover, at: performance.now() });
    if (hooks.hovers.length > 4_000) hooks.hovers.splice(0, 2_000);
  }
  if (__SW_TEST_HOOKS__) testHook('swTrackLab', hooks);

  function ondraw(ms: number, kind: TrackDrawKind): void {
    hooks.draws += 1;
    hooks.drawMs.push(ms);
    if (hooks.drawMs.length > 2_000) hooks.drawMs.splice(0, 1_000);
    if (kind === 'scene') {
      hooks.scenes += 1;
      hooks.sceneMs.push(ms);
      if (hooks.sceneMs.length > 2_000) hooks.sceneMs.splice(0, 1_000);
    } else if (kind === 'pulse') {
      hooks.pulseMs.push(ms);
      if (hooks.pulseMs.length > 2_000) hooks.pulseMs.splice(0, 1_000);
    } else {
      hooks.repaintMs.push(ms);
      if (hooks.repaintMs.length > 2_000) hooks.repaintMs.splice(0, 1_000);
    }
    draws = hooks.draws;
    lastMs = ms;
  }

  $effect(() => {
    hooks.width = width;
  });

  $effect(() => {
    hooks.view = view;
    hooks.live = live;
    hooks.busy = busy;
  });

  // A new case or setting puts the case's own view and live flag back.
  $effect(() => {
    const c = chosen;
    const s = settings;
    untrack(() => {
      live = c.live;
      view = labView(c, s, Math.max(1, width), nowUs);
      scrub = null;
      committedUs = null;
    });
  });

  // The view is kept at the track's measured width, so what the lab holds is what the track shows.
  $effect(() => {
    const w = width;
    untrack(() => {
      if (w > 0 && view.widthPx !== w) view = { ...view, widthPx: w };
    });
  });

  // While live and no gesture is under way, the view follows now, at whatever span it has been zoomed to.
  $effect(() => {
    if (!live || busy) return;
    const n = nowUs;
    untrack(() => {
      view = labView(chosen, { ...settings, spanUs: view.spanUs }, Math.max(1, width), n, true);
    });
  });

  function log(r: LabReport): void {
    hooks.reports.push(r);
    if (hooks.reports.length > 4_000) hooks.reports.splice(0, 2_000);
  }

  function onscrub(s: { timeUs: number; snapped: boolean } | null): void {
    scrub = s;
    log(s ? { kind: 'scrub', ...s, at: performance.now() } : { kind: 'scrub-end', at: performance.now() });
  }

  function oncommit(timeUs: number): void {
    committedUs = timeUs;
    live = false;
    commits += 1;
    hooks.commits = commits;
    log({ kind: 'commit', timeUs, at: performance.now() });
  }

  function onlive(): void {
    live = true;
    lives += 1;
    hooks.lives = lives;
    log({ kind: 'live', at: performance.now() });
  }

  function onpick(event: TimelineEvent): void {
    hooks.picks.push({ event, at: performance.now() });
    if (hooks.picks.length > 2_000) hooks.picks.splice(0, 1_000);
  }

  function oncluster(hit: { cluster: ClusterPill; view: TimelineView }): void {
    hooks.clusters.push({ cluster: hit.cluster, view: hit.view, at: performance.now() });
    if (hooks.clusters.length > 2_000) hooks.clusters.splice(0, 1_000);
  }

  const timeText = (us: number | null) => (us === null ? '–' : formatTime(us, chosen.timeZone, true));

  // Counts each new now the track is given, so a test can check a clock really ticked as often as it claims.
  $effect(() => {
    hooks.nowUs = nowUs;
    hooks.nowChanges += 1;
  });

  // A new address fragment (typed, or a test going to another case) picks new settings without a page load.
  $effect(() => {
    const onHash = () => {
      settings = parseLabHash(location.hash);
      extras = parseLabExtras(location.hash);
      cardExtras = parseCardLabExtras(location.hash);
    };
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  });

  function address(): string {
    return '/' + formatLabHashWith(settings, extras) + formatCardLabExtras(cardExtras);
  }

  function change(next: Partial<LabSettings>): void {
    settings = { ...settings, ...next };
    history.replaceState(null, '', address());
  }

  function changeCard(next: Partial<CardLabExtras>): void {
    cardExtras = { ...cardExtras, ...next };
    history.replaceState(null, '', address());
  }

  /** Where the drawn sun stands across the placeholder picture: its share of the local day. */
  function dayShare(us: number): number {
    const p = zonedParts(us, chosen.timeZone);
    return (p.hour * 3600 + p.minute * 60 + p.second) / 86_400;
  }

  // The clock: fixed at the case's now, or running from it in real time. A running clock wakes only as often as the
  // track's picture would move by half a device pixel; a fast one every LAB_FAST_CLOCK_MS, whatever the span.
  $effect(() => {
    const base = chosen.nowUs;
    nowUs = base;
    if (settings.clock === 'fixed') return;
    const fast = settings.clock === 'fast';
    const started = performance.now();
    // Not view.spanUs: the view follows nowUs, and this effect must not run again on every tick.
    const spanUs = settings.spanUs ?? chosen.spanUs;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      nowUs = base + Math.round((performance.now() - started) * 1_000);
      if (fast) {
        timer = setTimeout(tick, LAB_FAST_CLOCK_MS);
        return;
      }
      // Until the track has been measured, look again shortly.
      const wait = hooks.width > 0 ? motionWakeDelayMs(spanUs, hooks.width, window.devicePixelRatio || 1) : 50;
      timer = setTimeout(tick, Math.max(16, Math.min(wait, 60_000)));
    };
    tick();
    return () => clearTimeout(timer);
  });
</script>

<main class="lab" data-screen="timeline-lab">
  <header>
    <h1>Timeline track lab</h1>
    <p class="note">Invented data, no server calls. {chosen.title}.</p>
  </header>

  <form class="controls" onsubmit={(e) => e.preventDefault()}>
    <label>
      <span>Case</span>
      <select name="case" value={settings.caseId} onchange={(e) => change({ caseId: e.currentTarget.value })}>
        {#each LAB_CASES as c (c.id)}
          <option value={c.id}>{c.title}</option>
        {/each}
      </select>
    </label>
    <label>
      <span>Span</span>
      <select
        name="span"
        value={String(settings.spanUs ?? '')}
        onchange={(e) => change({ spanUs: e.currentTarget.value ? Number(e.currentTarget.value) : null })}
      >
        <option value="">Case default ({formatSpanLabel(chosen.spanUs)})</option>
        {#each LAB_SPANS_US as s (s)}
          <option value={String(s)}>{formatSpanLabel(s)}</option>
        {/each}
      </select>
    </label>
    <label>
      <span>Track model</span>
      <select
        name="model"
        value={settings.model}
        onchange={(e) => change({ model: e.currentTarget.value === 'moving' ? 'moving' : 'fixed' })}
      >
        <option value="fixed">Fixed playhead</option>
        <option value="moving">Moving playhead</option>
      </select>
    </label>
    <label>
      <span>Moving playhead at</span>
      <select
        name="at"
        value={String(settings.playheadAt ?? '')}
        onchange={(e) => change({ playheadAt: e.currentTarget.value === '' ? null : Number(e.currentTarget.value) })}
      >
        <option value="">The model's place</option>
        <option value="0">The left end</option>
        <option value="1">The right end</option>
      </select>
    </label>
    <label>
      <span>Sizes</span>
      <select
        name="pointer"
        value={settings.pointer}
        onchange={(e) => change({ pointer: e.currentTarget.value === 'touch' ? 'touch' : 'mouse' })}
      >
        <option value="mouse">Mouse</option>
        <option value="touch">Touch</option>
      </select>
    </label>
    <label>
      <span>Clock</span>
      <select
        name="clock"
        value={settings.clock}
        onchange={(e) => {
          const v = e.currentTarget.value;
          change({ clock: v === 'running' || v === 'fast' ? v : 'fixed' });
        }}
      >
        <option value="fixed">Fixed now</option>
        <option value="running">Running from the case's now</option>
        <option value="fast">Running, new now every {LAB_FAST_CLOCK_MS} ms</option>
      </select>
    </label>
    <label class="toggle">
      <input type="checkbox" name="compact" checked={cardExtras.compact} onchange={(e) => changeCard({ compact: e.currentTarget.checked })} />
      <span>Compact card</span>
    </label>
    <label class="toggle">
      <input type="checkbox" name="gallery" checked={cardExtras.gallery} onchange={(e) => changeCard({ gallery: e.currentTarget.checked })} />
      <span>Card gallery</span>
    </label>
  </form>

  {#snippet labPicture(p: CardPicture)}
    <svg
      class="lab-picture"
      viewBox="0 0 172 97"
      preserveAspectRatio="none"
      aria-hidden="true"
      focusable="false"
      {@attach watchPictureSize}
      {@attach (el: SVGSVGElement) => recordPicture(el, p)}
    >
      <rect class="sky" width="172" height="97" />
      <circle class="sun" cx={12 + dayShare(p.frameTimeUs ?? 0) * 148} cy="30" r="7" />
      <rect class="ground" y="64" width="172" height="33" />
      <text class="stamp" x="6" y="91">{p.frameTimeUs === null ? '' : formatTime(p.frameTimeUs, chosen.timeZone, true)}</text>
    </svg>
  {/snippet}

  <div class="stage">
    {#if !mounted}
      <p class="note">The track is removed.</p>
    {:else if extras.gestures}
      <PreviewTrack
        bind:this={track}
        bind:width
        bind:view
        bind:busy
        {coverage}
        {nowUs}
        pointer={settings.pointer}
        {live}
        {events}
        {selectedEventId}
        {plainMotion}
        size={cardExtras.compact ? 'compact' : 'normal'}
        picture={cardExtras.noPicture ? undefined : labPicture}
        {keyPictureTimeUs}
        {ondraw}
        {onscrub}
        {oncommit}
        {onlive}
        {onpick}
        {oncluster}
        {onhover}
      />
    {:else}
      <TimelineTrack
        bind:this={track}
        bind:width
        {view}
        {coverage}
        {nowUs}
        pointer={settings.pointer}
        {live}
        {events}
        {selectedEventId}
        {plainMotion}
        {ondraw}
      />
    {/if}
  </div>

  <p class="stats sw-num" data-draws={draws}>
    {chosen.timeZone} · {formatSpanLabel(view.spanUs)} · {width} px · draws {draws} · last {lastMs.toFixed(2)} ms
  </p>

  {#if extras.gestures}
    <p
      class="stats sw-num"
      data-gestures
      data-scrub-us={scrub?.timeUs ?? ''}
      data-snapped={scrub?.snapped ?? false}
      data-committed-us={committedUs ?? ''}
      data-live={live}
      data-busy={busy}
      data-commits={commits}
      data-lives={lives}
      data-span-us={view.spanUs}
      data-start-us={view.startUs}
      data-playhead-us={view.playheadUs}
    >
      Under the playhead {scrub ? timeText(scrub.timeUs) : '–'}{scrub?.snapped ? ' (snapped)' : ''} · last commit
      {timeText(committedUs)} · {live ? 'live' : 'not live'} · commits {commits} · go-live {lives}
    </p>
    <label class="toggle">
      <input type="checkbox" checked={mounted} onchange={(e) => hooks.setMounted(e.currentTarget.checked)} />
      <span>Track mounted</span>
    </label>
  {/if}

  {#if cardExtras.gallery}
    <section class="gallery" data-gallery data-card-size={cardExtras.compact ? 'compact' : 'normal'}>
      {#each GALLERY as g (g.id)}
        <figure data-gallery-entry={g.id}>
          <PreviewCard data={g.data} size={cardExtras.compact ? 'compact' : 'normal'} picture={cardExtras.noPicture ? undefined : labPicture} />
          <figcaption>{g.title}</figcaption>
        </figure>
      {/each}
    </section>
  {/if}

  {#if extras.tall}
    <div class="tall" aria-hidden="true"></div>
  {/if}
  {#if extras.wide}
    <div class="wide" aria-hidden="true"></div>
  {/if}
</main>

<style>
  .lab {
    padding: var(--sw-6);
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
  }

  h1 {
    margin: 0;
    font-size: var(--sw-size-title);
    font-weight: var(--sw-weight-semibold);
  }

  .note,
  .stats {
    margin: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
  }

  .controls {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-4) var(--sw-5);
  }

  label {
    display: flex;
    flex-direction: column;
    gap: var(--sw-1);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  select {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-3);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    font-size: var(--sw-size-small);
  }

  .stage {
    padding: var(--sw-4) 0;
    background: var(--sw-chrome);
  }

  /* Room above the track for the whole preview card and its lift, where the window is tall enough to spare it (the
     short phone landscape window keeps its track on screen instead). */
  @media (min-height: 600px) {
    .stage {
      padding-top: calc(var(--sw-card-h) + var(--sw-card-lift));
    }
  }

  .toggle {
    flex-direction: row;
    align-items: center;
  }

  .tall {
    height: 200vh;
  }

  .gallery {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-6);
  }

  figure {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    width: var(--sw-card-w);
  }

  figcaption {
    color: var(--sw-text-3);
    font-size: var(--sw-size-chip);
  }

  .lab-picture .sky {
    fill: var(--sw-raised);
  }

  .lab-picture .sun {
    fill: var(--sw-slow);
  }

  .lab-picture .ground {
    fill: var(--sw-control);
  }

  .lab-picture .stamp {
    fill: var(--sw-text-2);
    font-size: 10px;
    font-family: var(--sw-mono);
  }

  .wide {
    width: 200vw;
    height: 1px;
    flex: none;
  }
</style>
