<!--
  The camera's events list ("The camera's events list"): header
  "<camera name> · events", class filter chips (People, Vehicles, Animals), newest-first rows in sticky local-day
  sections with counts, rows as EventRow.svelte draws them (shared with the events browser; their thumbnails are
  the camera's), active events pulsing "Now" with a once-per-second duration count-up that never rebuilds the list,
  skeletons while loading, empty states, paging through IncidentHistory, and a "N new events ↑" pill while scrolled
  down so the list never moves under the reader.
-->
<script lang="ts">
  import { tick, untrack, type Snippet } from 'svelte';
  import { AREA_WORDS } from './area-search';
  import EventRow from './EventRow.svelte';
  import EventRowMenu, { type OpenRowMenu } from './EventRowMenu.svelte';
  import {
    CLASS_CHIPS,
    newEventsText,
    rowHas,
    type EventListEmptyState,
    type EventRow as EventRowModel,
    type EventSection,
    type ListClass,
  } from './events';
  import { foundLaterLine } from './events/found-later';
  import type { ThumbnailCache } from './events/thumbs';
  import type { Clock } from './grid-pictures';
  import { scrollbarRoom } from './scrollbar-room';
  import type { LocalDayKey } from './timeline/timezone';
  import { passFocus } from './pass-focus';

  const SCROLL_TOP_THRESHOLD_PX = 20;
  const LOAD_MORE_MARGIN_PX = 120;
  const INITIAL_SKELETONS = 5;
  const MORE_SKELETONS = 2;

  interface Props {
    cameraName: string;
    sections: readonly EventSection[];
    selectedClasses: readonly ListClass[];
    selectedEventId: string | null;
    /** An area search is on: what it is `of` (the outline), how its chip ends it, where Save as Zone goes (null for those who can't), and what stands under a day's events. */
    area?: { readonly of: string; readonly end: () => void; readonly zoneHref: string | null; readonly dayEnd: Snippet<[LocalDayKey]> } | null;
    loading: boolean;
    loadingMore: boolean;
    canLoadMore: boolean;
    reachedEnd: boolean;
    loadError: string | null;
    newEventCount: number;
    emptyState: EventListEmptyState;
    hasActive: boolean;
    /** The server has events the camera reported itself: else there are none to choose. */
    cameraEvents: boolean;
    /** Said in an empty list while detection isn't running on the camera, so it doesn't read as if all were quiet. */
    detection: { readonly title: string; readonly detail: string } | null;
    compact: boolean;
    /** Phone held upright: drops the heading line, keeps chips on one scrolling line, and puts "› All events" at its end. */
    phonePortrait: boolean;
    /** Link to the events browser filtered to this camera ("› All events"), beside the heading, or at the end of the chips line on phone portrait; null for none. */
    allEventsHref: string | null;
    /** True when the list is shown (always true inline, true in the drawer only while open). False gates paging, selection scrolling and scroll-state updates while keeping row measurement active. */
    active: boolean;
    visible: boolean;
    serverNowUs: () => number;
    clock: Clock;
    /** The server's, for the day an event was found later. */
    timeZone: string;
    /** The session's thumbnails; none draws the class symbol only. */
    thumbs: ThumbnailCache | null;
    onpick: (row: EventRowModel) => void;
    /** Whether a row can be saved now, for its menu, and saving it. */
    saves: (row: EventRowModel) => boolean;
    onsave: (row: EventRowModel) => void;
    /** Sends an event with a link; missing where this person can't. */
    onsend?: (row: EventRowModel) => void;
    /** Something from a row's menu went wrong, in words. */
    onfailed: (text: string) => void;
    ontoggleclass: (cls: ListClass) => void;
    onclearclasses: () => void;
    onloadmore: () => void;
    onretry: () => void;
    onscrolledchange: (scrolledDown: boolean) => void;
    onrevealnew: () => void;
    /** Reports the rendered height from the top of the list (chips included) to the bottom of the 2nd row and the width it was measured at, or null when fewer than 2 rows exist. */
    onmeasuretwo: (heightPx: number | null, widthPx: number) => void;
  }

  let {
    cameraName,
    sections,
    selectedClasses,
    selectedEventId,
    area = null,
    loading,
    loadingMore,
    canLoadMore,
    reachedEnd,
    loadError,
    newEventCount,
    emptyState,
    hasActive,
    cameraEvents,
    detection,
    compact,
    phonePortrait,
    allEventsHref,
    active,
    visible,
    serverNowUs,
    clock,
    timeZone,
    thumbs,
    onpick,
    saves,
    onsave,
    onsend,
    onfailed,
    ontoggleclass,
    onclearclasses,
    onloadmore,
    onretry,
    onscrolledchange,
    onrevealnew,
    onmeasuretwo,
  }: Props = $props();

  let rootEl: HTMLElement | undefined = $state();
  let scrollEl: HTMLDivElement | undefined = $state();
  let roomGauge: HTMLDivElement | undefined = $state();
  let activeNowUs = $state(untrack(() => serverNowUs()));
  /** True when this browser reserves layout width for scrollbars (0 where scrollbars overlay the page). */
  let scrollbarGutter = $state(false);
  // Follow scrollbar changes the same way GridScreen does: read the room on box resize,
  // window resize, and a frame after the zero-height gauge inside the scroll box changes width.
  $effect(() => {
    const root = rootEl;
    const gauge = roomGauge;
    if (!phonePortrait || !root || !gauge || typeof document === 'undefined') {
      scrollbarGutter = false;
      return;
    }
    let later = 0;
    const measure = () => {
      scrollbarGutter = scrollbarRoom() > 0;
    };
    measure();
    const outer = new ResizeObserver(measure);
    const inner = new ResizeObserver(() => {
      cancelAnimationFrame(later);
      later = requestAnimationFrame(measure);
    });
    outer.observe(root, { box: 'border-box' });
    inner.observe(gauge);
    addEventListener('resize', measure);
    return () => {
      outer.disconnect();
      inner.disconnect();
      cancelAnimationFrame(later);
      removeEventListener('resize', measure);
    };
  });

  // Tick once a second ONLY while at least one active event is shown and the tab is visible, without rebuilding the list.
  $effect(() => {
    if (!hasActive || !visible) return;
    let cancel = () => {};
    const tick = () => {
      const now = serverNowUs();
      activeNowUs = now;
      const ms = now / 1_000;
      const toNextSecond = 1_000 - (((ms % 1_000) + 1_000) % 1_000) + 1;
      cancel = clock.after(toNextSecond, tick);
    };
    tick();
    return () => cancel();
  });

  // The row that holds the selected incident: a grouped row is selected by any of its clips (a mark on the track).
  const selectedRowId = $derived.by(() => {
    const id = selectedEventId;
    if (!id) return null;
    for (const section of sections) for (const row of section.rows) if (rowHas(row, id)) return row.id;
    return null;
  });

  let rowMenu = $state.raw<OpenRowMenu | null>(null);
  const menuRow = $derived(rowMenu && active ? sections.flatMap((section) => section.rows).find((row) => rowHas(row, rowMenu!.id)) ?? null : null);
  // Its row gone, or the list with it: the menu goes too and doesn't come back.
  $effect(() => { if (rowMenu && !menuRow) rowMenu = null; });

  // Scroll the selected row into view whenever selection changes or when its day finishes loading.
  let scrolledSelectionKey = '';
  $effect(() => {
    const id = selectedRowId;
    void sections;
    if (!active || !id || !scrollEl) {
      scrolledSelectionKey = '';
      return;
    }
    const row = scrollEl.querySelector<HTMLElement>(`[data-event-row="${CSS.escape(id)}"]`);
    if (!row || scrolledSelectionKey === id) return;
    scrolledSelectionKey = id;
    row.scrollIntoView({ block: 'nearest' });
  });

  // An area search is a list of its own: it starts at its top, and gives the camera's list back where that stood.
  // Another outline is another list.
  let placeBefore: number | null = null;
  let listOf: string | null = null;
  $effect(() => {
    const now = area?.of ?? null;
    untrack(() => {
      if (!scrollEl || now === listOf) return;
      const back = placeBefore;
      if (listOf === null) placeBefore = scrollEl.scrollTop;
      else if (now === null) placeBefore = null;
      listOf = now;
      if (now !== null) scrollEl.scrollTop = 0;
      else if (back !== null) void tick().then(() => { if (scrollEl) scrollEl.scrollTop = back; });
    });
  });

  // Keep the model's scrolled-down state synced with the mounted scroll container across panel close/open or rotation.
  $effect(() => {
    const el = scrollEl;
    if (!el || !active) return;
    untrack(() => onscrolledchange(el.scrollTop > SCROLL_TOP_THRESHOLD_PX));
    return () => { onscrolledchange(false); };
  });

  // Automatically page older days (up to 30) while rows do not fill the scroll box, or while empty days are still loading.
  $effect(() => {
    void sections;
    void loading;
    void loadingMore;
    const el = scrollEl;
    if (!active || !canLoadMore || !el) return;
    let frame = 0;
    const check = () => {
      frame = 0;
      if (!active || !canLoadMore || !scrollEl) return;
      if (!sections.some((section) => section.rows.length) || (scrollEl.clientHeight > 0 && scrollEl.scrollTop + scrollEl.clientHeight >= scrollEl.scrollHeight - LOAD_MORE_MARGIN_PX)) {
        onloadmore();
      }
    };
    const schedule = () => { if (frame === 0) frame = requestAnimationFrame(check); };
    schedule();
    const observer = new ResizeObserver(schedule);
    observer.observe(el);
    return () => {
      observer.disconnect();
      if (frame !== 0) cancelAnimationFrame(frame);
    };
  });

  // Measure the height needed for the chips row + day heading(s) + first two rows. Independent of scroll
  // position and identical whether rendered inline or inside the drawer.
  $effect(() => {
    void sections;
    void loading;
    void compact;
    // Only an upright phone has a drawer to choose by it.
    if (!phonePortrait) return;
    const report = onmeasuretwo;
    const root = rootEl;
    const scroll = scrollEl;
    if (!root || !scroll) return;
    let frame = 0;
    const measure = () => {
      frame = 0;
      const rootRect = root.getBoundingClientRect();
      const rows = scroll.querySelectorAll<HTMLElement>('[data-event-row]');
      if (rows.length < 2) {
        if (!loading) report(null, rootRect.width);
        return;
      }
      const secondRect = rows[1].getBoundingClientRect();
      if (rootRect.width <= 0 || secondRect.height <= 0) return;
      // 1 px top border of the events container + distance from top of evlist to bottom of the 2nd row (scroll-independent).
      const needed = 1 + (secondRect.bottom - rootRect.top) + scroll.scrollTop;
      if (needed > 0) report(needed, rootRect.width);
    };
    const schedule = () => { if (frame === 0) frame = requestAnimationFrame(measure); };
    schedule();
    const observer = new ResizeObserver(schedule);
    observer.observe(root);
    const rows = scroll.querySelectorAll<HTMLElement>('[data-event-row]');
    if (rows[0]) observer.observe(rows[0]);
    if (rows[1]) observer.observe(rows[1]);
    return () => {
      observer.disconnect();
      if (frame !== 0) cancelAnimationFrame(frame);
    };
  });

  function onScroll() {
    if (!scrollEl || !active) return;
    const scrolled = scrollEl.scrollTop > SCROLL_TOP_THRESHOLD_PX;
    onscrolledchange(scrolled);
    if (canLoadMore && scrollEl.scrollTop + scrollEl.clientHeight >= scrollEl.scrollHeight - LOAD_MORE_MARGIN_PX) {
      onloadmore();
    }
  }

  function onRevealClick() {
    if (scrollEl) scrollEl.scrollTop = 0;
    onrevealnew();
  }

  function onChipClick(cls: ListClass) {
    if (scrollEl) scrollEl.scrollTop = 0;
    ontoggleclass(cls);
  }

  function onClearClick() {
    if (scrollEl) scrollEl.scrollTop = 0;
    onclearclasses();
  }
</script>

{#snippet skeletonRow()}
  <div class="skeleton-row" aria-hidden="true" data-events-skeleton>
    <div class="skel-thumb sheen"></div>
    <div class="skel-txt">
      <div class="skel-line wide sheen"></div>
      <div class="skel-line narrow sheen"></div>
    </div>
  </div>
{/snippet}

{#snippet notDetecting()}
  {#if detection}<p class="big" data-events-not-detecting>{detection.title}</p><p>{detection.detail}</p>{/if}
{/snippet}

{#snippet allEvents()}
  {#if allEventsHref}
    <a class="all-events sw-link" href={allEventsHref} data-all-events><svg viewBox="0 0 12 12" aria-hidden="true"><path d="M4.5 2.5 8 6l-3.5 3.5" /></svg>All events</a>
  {/if}
{/snippet}

<section
  class="evlist"
  class:phone={phonePortrait}
  bind:this={rootEl}
  aria-label={cameraName ? `${cameraName} events` : 'Camera events'}
  data-events-list
  data-compact={compact ? 'true' : 'false'}
>
  {#if !phonePortrait}
    <div class="head">
      <h2 data-events-heading>{cameraName ? `${cameraName} · events` : 'Events'}</h2>
      {@render allEvents()}
    </div>
  {/if}

  <div class="chips" role="group" aria-label="Filter by class" data-class-chips>
    {#if area}
      <button type="button" class="chipbtn on" aria-label={AREA_WORDS.stop} title="{AREA_WORDS.stop} (Esc)" use:passFocus={['[data-events-list] [data-class-chip]']} onclick={area.end} data-area-chip>
        <span>{AREA_WORDS.chip}</span>
        <svg class="x" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 3l6 6M9 3l-6 6" /></svg>
      </button>
      {#if area.zoneHref}<a class="chipbtn" href={area.zoneHref} data-area-save-zone><span>{AREA_WORDS.saveAsZone}</span></a>{/if}
    {/if}
    {#each CLASS_CHIPS as chip (chip.cls)}
      {@const pressed = selectedClasses.includes(chip.cls)}
      <button
        type="button"
        class="chipbtn"
        aria-pressed={pressed}
        disabled={chip.cls === 'camera' && !cameraEvents}
        data-class-chip={chip.cls}
        onclick={() => onChipClick(chip.cls)}
      >
        <span class="swatch cls-{chip.cls}" aria-hidden="true"></span>
        <span>{chip.label}</span>
      </button>
    {/each}
    {#if phonePortrait}{@render allEvents()}{/if}
  </div>

  <div class="scroll" class:gutter={scrollbarGutter} bind:this={scrollEl} onscroll={onScroll} data-events-scroll data-thumb-root>
    <div class="room-gauge" aria-hidden="true" bind:this={roomGauge}></div>
    {#if newEventCount > 0}
      <div class="pill-wrap">
        <button type="button" class="newpill" data-new-events-pill use:passFocus={['[data-events-list] [data-event-row]']} onclick={onRevealClick}>
          {newEventsText(newEventCount)}
        </button>
      </div>
    {/if}

    {#if emptyState.kind === 'error'}
      <div class="empty" data-events-empty="error">
        <p>{emptyState.message}</p>
        <div class="empty-actions">
          <button type="button" class="empty-btn primary" data-events-retry use:passFocus={['[data-events-list] [data-event-row]', '[data-events-list] [data-class-chip]']} onclick={onretry}>Try again</button>
        </div>
      </div>
    {:else if emptyState.kind === 'no-matches'}
      <div class="empty" data-events-empty="no-matches">
        {@render notDetecting()}
        <p>{emptyState.message}</p>
        <div class="empty-actions">
          <button type="button" class="empty-btn primary" data-clear-filters use:passFocus={['[data-events-list] [data-class-chip]']} onclick={onClearClick}>Clear filters</button>
        </div>
      </div>
    {:else if emptyState.kind === 'no-events'}
      <div class="empty" data-events-empty="no-events">
        {@render notDetecting()}
        <p>{emptyState.message}</p>
      </div>
    {/if}

    <!-- In a search also the playhead's day without events, under why there are none or over what still loads. -->
    {#each sections as section (section.key)}
      <div class="sec" role="heading" aria-level={3} data-day-section={section.key}>
        <span class="sec-label">{section.label}</span>
        <span class="sec-count">{section.countText}</span>
      </div>
      {#each section.rows as row (row.id)}
        <EventRow
          {row}
          selected={row.id === selectedRowId}
          own
          nowUs={activeNowUs}
          {thumbs}
          note={phonePortrait && row.id === selectedRowId ? foundLaterLine(row.members, timeZone) : null}
          {onpick}
          onmenu={(menu) => { rowMenu = menu; }}
        />
      {/each}
      {@render area?.dayEnd(section.key)}
    {/each}

    {#if loading}
      {#each Array(INITIAL_SKELETONS) as _, i (i)}
        {@render skeletonRow()}
      {/each}
    {:else if emptyState.kind === 'none' && sections.length > 0}
      {#if loadingMore}
        <div data-events-loading-more>
          {#each Array(MORE_SKELETONS) as _, i (i)}
            {@render skeletonRow()}
          {/each}
        </div>
      {:else if loadError}
        <div class="more-row" data-events-error>
          <span>{loadError}</span>
          <button type="button" class="more-btn" data-events-retry use:passFocus={['[data-events-list] [data-event-row]', '[data-events-list] [data-class-chip]']} onclick={onretry}>Try again</button>
        </div>
      {:else if canLoadMore}
        <div class="more-row">
          <button type="button" class="more-btn" data-load-more onclick={onloadmore}>Load older days</button>
        </div>
      {:else if reachedEnd}
        <div class="more-row" data-events-end>That’s everything from the last 30 days</div>
      {/if}
    {/if}
  </div>
</section>

{#if rowMenu && menuRow}
  {@const row = menuRow}
  {#key rowMenu}
    <EventRowMenu menu={rowMenu} {row} {cameraName} {timeZone} saves={saves(row)} onopen={onpick} {onsave} {onsend} {onfailed} onclose={() => { rowMenu = null; }} />
  {/key}
{/if}

<style>
  .evlist {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
    width: 100%;
    height: 100%;
    background: var(--sw-chrome);
    color: var(--sw-text);
  }

  .head {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    padding: 10px var(--sw-5) var(--sw-3);
  }

  .head h2 {
    margin: 0;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .chips {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
    padding: 0 var(--sw-5) var(--sw-4);
  }

  /* Phone portrait: one horizontally scrollable line that never wraps, with "› All events" at the end. */
  .evlist.phone .chips {
    flex-wrap: nowrap;
    align-items: center;
    overflow-x: auto;
    overscroll-behavior-x: contain;
    scrollbar-width: none;
    padding: 4px var(--sw-4);
  }

  .evlist.phone .chips::-webkit-scrollbar {
    display: none;
  }

  .evlist.phone .chipbtn {
    flex: none;
    white-space: nowrap;
  }

  .all-events {
    margin-left: auto;
    flex: none;
    display: inline-flex;
    align-items: center;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-2);
    border-radius: var(--sw-r-control);
    color: var(--sw-accent);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    text-decoration: none;
    white-space: nowrap;
    touch-action: manipulation;
  }

  .all-events svg {
    width: 12px;
    height: 12px;
    margin-right: var(--sw-1);
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Beside the heading, in the app's size and weight. Taller than the words, without making the heading's line taller. */
  .head .all-events {
    margin-block: -8px;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-regular);
  }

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
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .chipbtn:disabled {
    opacity: 0.65;
    cursor: default;
  }

  .chipbtn:is(:hover, :focus-visible):not(:disabled) {
    background: var(--sw-control);
    color: var(--sw-text);
  }

  .chipbtn:is([aria-pressed='true'], .on) {
    background: var(--sw-accent-tint);
    color: var(--sw-text);
    box-shadow: inset 0 0 0 1.5px var(--sw-accent);
  }

  /* What is chosen goes one step lighter too, so the focus shows on it. */
  .chipbtn:is([aria-pressed='true'], .on):is(:hover, :focus-visible):not(:disabled),
  .empty-btn.primary:is(:hover, :focus-visible) {
    background: var(--sw-accent-tint-hover);
  }

  /* No focus rings: a focused control looks like a hovered one. */

  a.chipbtn {
    text-decoration: none;
  }

  .x {
    position: relative;
    z-index: 1;
    flex: none;
    width: 12px;
    height: 12px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
  }

  .swatch {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
    background: currentColor;
  }

  .scroll {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding-bottom: max(var(--sw-5), env(safe-area-inset-bottom));
  }

  /* Reserve classic scrollbar width identically in inline and drawer placements when scrollbars take room. */
  .evlist.phone .scroll.gutter {
    scrollbar-gutter: stable;
  }

  /* Across the scroll box inside its scrollbar, no height: what a scrollbar taking room narrows. */
  .room-gauge {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 0;
    pointer-events: none;
  }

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
    display: inline-flex;
    align-items: center;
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
    touch-action: manipulation;
    box-shadow: var(--sw-shadow-panel);
  }

  .sec {
    position: sticky;
    top: 0;
    z-index: 2;
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: var(--sw-4);
    padding: var(--sw-3) var(--sw-5) var(--sw-2);
    background: var(--sw-chrome);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text-2);
  }

  .sec-count {
    font-weight: var(--sw-weight-regular);
    font-variant-numeric: tabular-nums;
  }

  .cls-person { color: var(--sw-person); }
  .cls-vehicle { color: var(--sw-vehicle); }
  .cls-animal { color: var(--sw-animal); }
  .cls-camera { color: var(--sw-camera); }
  .cls-left_object { color: var(--sw-left-object); }
  .cls-motion { color: var(--sw-motion); }
  .cls-unknown { color: var(--sw-unknown); }

  /* Skeleton rows while loading */
  .skeleton-row {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 10px;
    align-items: center;
    padding: var(--sw-3) var(--sw-5);
  }

  .skel-thumb {
    width: var(--sw-ev-thumb-w-own);
    height: var(--sw-ev-thumb-h-own);
    border-radius: 6px;
  }

  .skel-txt {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .skel-line {
    height: 11px;
    border-radius: 4px;
  }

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

  .empty {
    padding: var(--sw-7) var(--sw-6);
    text-align: center;
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
    line-height: 1.45;
  }

  .empty p {
    margin: 0;
  }

  .empty .big {
    color: var(--sw-slow);
    font-weight: var(--sw-weight-semibold);
  }

  .empty [data-events-not-detecting] ~ p:last-of-type {
    margin-top: var(--sw-4);
  }

  .empty-actions {
    display: flex;
    justify-content: center;
    flex-wrap: wrap;
    gap: var(--sw-4);
    margin-top: var(--sw-5);
  }

  .empty-btn,
  .more-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .newpill:is(:hover, :focus-visible) {
    background: var(--sw-accent-hover);
  }

  .empty-btn.primary {
    background: var(--sw-accent-tint);
    color: var(--sw-accent-text);
    box-shadow: inset 0 0 0 1px var(--sw-accent);
  }

  .more-row {
    display: flex;
    align-items: center;
    justify-content: center;
    flex-wrap: wrap;
    gap: var(--sw-4);
    padding: var(--sw-5);
    text-align: center;
    color: var(--sw-text-3);
    font-size: var(--sw-size-caption);
  }

  @media (pointer: coarse) {
    .chipbtn,
    .all-events,
    .newpill,
    .empty-btn,
    .more-btn {
      min-height: var(--sw-hit-touch);
    }

    /* Phone portrait: chips drawn 32 px tall inside 44 px touch targets on a 44 px bar. */
    .evlist.phone .chips {
      padding: 0 var(--sw-4);
    }

    .evlist.phone .chipbtn {
      position: relative;
      height: var(--sw-hit-touch);
      background: transparent;
      box-shadow: none;
    }

    .evlist.phone .chipbtn::before {
      content: '';
      position: absolute;
      inset: 6px 0;
      border-radius: var(--sw-r-pill);
      background: var(--sw-raised);
      box-shadow: inset 0 0 0 1px var(--sw-hairline);
      pointer-events: none;
      transition: background var(--sw-t-micro) var(--sw-ease-out), box-shadow var(--sw-t-micro) var(--sw-ease-out);
    }

    .evlist.phone .chipbtn:is(:hover, :focus-visible)::before {
      background: var(--sw-control);
    }

    .evlist.phone .chipbtn:is([aria-pressed='true'], .on)::before {
      background: var(--sw-accent-tint);
      box-shadow: inset 0 0 0 1.5px var(--sw-accent);
    }

    .evlist.phone .chipbtn:is([aria-pressed='true'], .on):is(:hover, :focus-visible)::before {
      background: var(--sw-accent-tint-hover);
    }

    .evlist.phone .chipbtn .swatch,
    .evlist.phone .chipbtn span {
      position: relative;
      z-index: 1;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .sheen {
      animation: none;
    }
  }
</style>
