<script lang="ts">
  import { plainEscape } from './keys';
  // The camera switcher ("Switching camera"): the camera's name in the overlay is a button (name ▾),
  // or plain text where there is no other camera to switch to (`canSwitch`; C then does nothing). It opens a list of the cameras in the camera list's order (camera-list.ts: the grid's cameras, then the Hidden
  // ones under "Hidden from the grid"), each with its state and the class of an event going on, as
  // its grid tile shows them, and a tick on the one on screen. Picking one asks the screen to switch (`onswitch`), which opens it at the same mode. The
  // list is a popover under the name in a window 700 px wide or more, and a sheet from the bottom below that, both headed "Choose camera" as the Mac app's. From
  // `FILTER_FROM` cameras up a field filters it as the person types. Keys: ↑ ↓ Home End move the highlight, Enter
  // opens the highlighted camera, Esc closes the list, and focus goes back to the name. The highlight is the same under
  // the pointer and the keyboard, and nothing draws a ring. A click or tap outside closes
  // it too, and goes no further. The list is placed on the page's body, over everything on the camera screen.
  import { untrack } from 'svelte';
  import { canSwitch, filterRows, highlightAfter, keptHighlight, liveDeniedFor, showsFilter, switcherRows, type SwitcherRow } from './camera-switcher';
  import type { CameraLists } from './camera-list';
  import { deviceSettings } from './device-settings';
  import { BREAKPOINTS } from './layout';
  import { bodyLayer, holdTab } from './modal-focus';
  import { useSession } from './session-context';
  import { ACTIVITY_COLOUR, classNames, liveActivity, type TileActivity } from './tile-activity';

  let { cameraId, name, shown, lists, onswitch, onopenchange, compact = false }: {
    cameraId: string;
    name: string;
    /** The overlay is shown: hidden, the button leaves the Tab order. */
    shown: boolean;
    /** The camera list now (`cameraLists`): the grid's cameras in its order, then the Hidden ones. */
    lists: () => CameraLists;
    onswitch: (id: string) => void;
    onopenchange?: (open: boolean) => void;
    /** Compact phone-portrait overlay: drawn 32 px tall with a 44 px touch target. */
    compact?: boolean;
  } = $props();

  const session = useSession();
  const recorder = session.recorder;
  const catalog = session.catalog;
  const health = session.health;
  const sessionEvents = session.events;

  const layer = bodyLayer();
  let button = $state<HTMLButtonElement>();
  let panel = $state<HTMLElement | null>(null);
  let field = $state<HTMLInputElement | null>(null);
  let list = $state<HTMLElement | null>(null);

  let open = $state(false);
  const NO_LISTS: CameraLists = { grid: [], hidden: [], disabled: [] };
  let listed = $state.raw<CameraLists>(NO_LISTS);
  let text = $state('');
  let highlight = $state(-1);
  let now = $state(Date.now());
  let place = $state({ top: 0, left: 0, maxHeight: 0 });
  let windowWidth = $state(window.innerWidth);
  const sheet = $derived(windowWidth < BREAKPOINTS.compactBelowWidth);

  const signedIn = $derived($session.phase === 'signed-in');
  $effect(() => { if (!signedIn && open) untrack(() => close(false)); });
  $effect(() => { onopenchange?.(open); });

  // The class of an event going on, as the grid's tiles show it: only with the tiles' setting on, while analysis is
  // advertised, and only while the list is open.
  const NONE: ReadonlyMap<string, TileActivity> = new Map();
  let activity = $state.raw(NONE);
  $effect(() => {
    const events = $sessionEvents;
    if (!open || !events || !$deviceSettings.tileActivity) {
      activity = NONE;
      return;
    }
    const names = classNames($recorder?.info.classes);
    const shownIds = new Set([...listed.grid, ...listed.hidden]);
    const live = events.live;
    const read = () => { activity = liveActivity(live, shownIds, names); };
    read();
    return live.subscribe(read);
  });
  // Durations ("Stalled 8s", "Offline for 12m") move while the list is open.
  $effect(() => {
    if (!open) return;
    const timer = setInterval(() => { now = Date.now(); }, 1_000);
    return () => clearInterval(timer);
  });

  const rows = $derived(switcherRows({
    lists: listed,
    cameras: $catalog ?? [],
    current: cameraId,
    health: signedIn ? $health : null,
    now,
    timeZone: $recorder?.info.timezone ?? 'UTC',
    offsetMs: session.clockOffsetMs(),
    activity,
    liveDenied: liveDeniedFor($recorder?.session ?? null),
  }));
  const filtering = $derived(showsFilter(rows.length));
  const visible = $derived(filtering ? filterRows(rows, text) : rows);
  const listId = `camera-switcher-${Math.random().toString(36).slice(2)}`;
  const optionId = (row: SwitcherRow) => `${listId}-${row.id}`;
  const active = $derived(visible[highlight] ?? null);

  // The catalog changing while the list is open (a camera hidden, disabled, removed or renamed): the groups and number
  // labels follow, and the highlight stays on the same camera while it is listed.
  $effect(() => {
    void $catalog;
    untrack(() => {
      if (!open) return;
      const before = visible;
      const at = highlight;
      listed = lists();
      highlight = keptHighlight(before, at, visible);
    });
  });

  /** There is another camera to go to; follows the catalog. */
  const switchable = $derived.by(() => {
    void $catalog;
    return canSwitch(lists(), cameraId);
  });

  // The name is about to be plain text, with the focus on the button it was (the last other camera went away, or the list
  // closed after it did): the focus goes to the screen, not nowhere.
  $effect.pre(() => {
    if (switchable || open) return;
    untrack(() => {
      if (button && document.activeElement === button) button.closest<HTMLElement>('main[data-screen]')?.focus({ preventScroll: true });
    });
  });

  /** Opens the list, focus in it, the camera on screen highlighted (so ↓ Enter is the next camera). Nothing with no other camera. */
  export function openList() {
    if (open || !button) return;
    listed = lists();
    text = '';
    now = Date.now();
    windowWidth = window.innerWidth;
    measure();
    open = true;
    const all = untrack(() => rows);
    highlight = Math.max(0, all.findIndex((row) => row.current));
    reveal++;
  }

  function close(refocus = true) {
    if (!open) return;
    open = false;
    // The screen behind is made usable again before focus goes back to the name in it.
    layer.release();
    if (refocus) button?.focus({ preventScroll: true });
  }

  function pick(row: SwitcherRow | null) {
    if (!row) return;
    if (row.current) {
      close();
      return;
    }
    close(false);
    onswitch(row.id);
  }

  /** Under the name, at its left, as tall as the window leaves. */
  function measure() {
    if (!button) return;
    const box = button.getBoundingClientRect();
    const width = Math.min(340, window.innerWidth - 24);
    const left = Math.max(12, Math.min(box.left, window.innerWidth - width - 12));
    const top = box.bottom + 6;
    place = { top, left, maxHeight: Math.max(160, window.innerHeight - top - 12) };
  }

  /** Keeps the open list under the name, wherever that is now. */
  export function follow() {
    if (open) measure();
  }
  $effect(() => {
    if (!open) return;
    const onResize = () => {
      windowWidth = window.innerWidth;
      measure();
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  });

  // Focus goes into the list as it opens (the filter field, or the list itself), and back there whenever the control
  // that held it goes while the list is open: the filter when cameras go below `FILTER_FROM`, Done when the sheet turns
  // into a popover. Never out of the dialog.
  $effect(() => {
    if (!open || !panel) return;
    void sheet;
    void field;
    void list;
    untrack(() => {
      if (!panel?.contains(document.activeElement)) (field ?? list)?.focus({ preventScroll: true });
    });
  });

  // The highlighted row is brought into view when the list opens and when a key or the filter moves the highlight,
  // never by a tick of the states (which makes new rows) or the pointer: a list scrolled by hand stays where it is.
  let reveal = $state(0);
  $effect(() => {
    void reveal;
    if (!list) return;
    untrack(() => {
      const row = active;
      if (row) list?.querySelector(`#${CSS.escape(optionId(row))}`)?.scrollIntoView({ block: 'nearest' });
    });
  });

  function onInput() {
    highlight = 0;
    reveal++;
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      // A held Esc closes this layer once, and the layer under it not at all.
      if (plainEscape(event)) close();
      return;
    }
    // No key acts with ⌘, Ctrl or ⌥ held or while composing, and ⇧ only with Tab (typed capitals are the field's).
    if (event.isComposing) return;
    const modified = event.metaKey || event.ctrlKey || event.altKey;
    // Enter picks the highlighted row from the filter or the list; on Done (any button) it is the button's own.
    if (event.key === 'Enter' && !modified && !event.shiftKey && (event.target === field || event.target === list)) {
      event.preventDefault();
      event.stopPropagation();
      pick(active);
      return;
    }
    if (event.key === 'Enter') return;
    // In the field, Home and End move the caret.
    const inField = event.target === field;
    if ((event.key === 'Home' || event.key === 'End') && inField) return;
    // Tab goes on with ⌥ held: it is how Safari's Tab reaches buttons (holdTab).
    if (modified && event.key !== 'Tab') return;
    const next = event.shiftKey || modified ? null : highlightAfter(event.key, highlight, visible.length);
    if (next !== null) {
      event.preventDefault();
      event.stopPropagation();
      highlight = next;
      reveal++;
      return;
    }
    if (panel && holdTab(panel, event)) event.stopPropagation();
  }

  // A press outside the list closes it, and goes no further (it would otherwise tap the picture).
  function onScrimDown(event: PointerEvent) {
    event.preventDefault();
    close(event.pointerType !== 'touch');
  }

</script>

<h1 class="name" class:compact id="camera-name">
  {#if switchable || open}<button
    type="button"
    class="switcher-button"
    class:compact
    bind:this={button}
    aria-haspopup="dialog"
    aria-expanded={open}
    title="Choose camera (C)"
    tabindex={shown ? undefined : -1}
    onclick={() => (open ? close() : openList())}
    data-switcher-button
  ><span class="label">{name}</span><svg class="chevron" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" /></svg></button>{:else}<span class="plain">{name}</span>{/if}
</h1>

{#if open}
  <div class="layer" class:sheet {@attach layer.attach} data-switcher-layer={sheet ? 'sheet' : 'popover'}>
    <div class="scrim" role="presentation" onpointerdown={onScrimDown} data-switcher-scrim></div>
    <div
      class="panel"
      bind:this={panel}
      role="dialog"
      aria-modal="true"
      aria-label="Choose camera"
      tabindex="-1"
      onkeydown={onKeydown}
      style:top={sheet ? undefined : `${place.top}px`}
      style:left={sheet ? undefined : `${place.left}px`}
      style:max-height={sheet ? undefined : `${place.maxHeight}px`}
      data-switcher
    >
      <div class="head">
        {#if sheet}<span class="grabber" aria-hidden="true"></span>{/if}
        <h2>Choose camera</h2>
        {#if sheet}<button type="button" class="done" onclick={() => close()}>Done</button>{/if}
      </div>
      {#if filtering}
        <input
          class="filter"
          bind:this={field}
          bind:value={text}
          oninput={onInput}
          type="text"
          role="combobox"
          aria-label="Filter cameras"
          aria-controls={listId}
          aria-expanded="true"
          aria-autocomplete="list"
          aria-activedescendant={active ? optionId(active) : undefined}
          placeholder="Filter cameras"
          autocomplete="off"
          spellcheck="false"
          data-switcher-filter
        />
      {/if}
      <ul
        class="rows"
        id={listId}
        bind:this={list}
        role="listbox"
        aria-label="Cameras"
        tabindex={filtering ? -1 : 0}
        aria-activedescendant={!filtering && active ? optionId(active) : undefined}
      >
        {#each visible as row, index (row.id)}
          {#if row.group === 'hidden' && visible[index - 1]?.group !== 'hidden'}
            <!-- The group's heading, kept while any Hidden camera matches the filter; each of its rows says it too. -->
            <li class="group-heading" role="presentation" aria-hidden="true" data-switcher-group="hidden">Hidden from the grid</li>
          {/if}
          <!-- Picked by a click or by Enter on the list (the keys are the panel's), never focused itself. -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <li
            class="row"
            id={optionId(row)}
            role="option"
            aria-selected={index === highlight}
            aria-current={row.current ? 'true' : undefined}
            aria-label={row.spoken}
            class:highlight={index === highlight}
            class:current={row.current}
            onclick={() => pick(row)}
            onpointermove={() => { highlight = index; }}
            data-switcher-row={row.id}
            data-current={row.current ? 'true' : undefined}
          >
            <span class="dot tone-{row.tone}" class:pulse={row.pulse} aria-hidden="true"></span>
            <span class="row-name"><span class="row-words">{row.name}</span>{#if row.current}<svg class="tick" viewBox="0 0 12 12" aria-hidden="true" data-switcher-tick><path d="M2.2 6.4 4.8 9 9.8 3.4" /></svg>{/if}</span>
            {#if row.activity}
              <span class="class-chip" style:color={ACTIVITY_COLOUR[row.activity.cls]} data-switcher-activity={row.activity.label} aria-hidden="true"><span class="chip-dot"></span>{row.activity.label}</span>
            {/if}
            <span class="state tone-{row.tone}" aria-hidden="true">{row.words}</span>
            <span class="key" aria-hidden="true">{row.key ?? ''}</span>
          </li>
        {/each}
        {#if visible.length === 0}
          <li class="none" role="presentation">No camera matches “{text.trim()}”</li>
        {/if}
      </ul>
    </div>
  </div>
{/if}

<style>
  /* The name in the overlay, on a pill as the Mac app's: cut with an ellipsis when long, the chips beside it keep their size. */
  .name {
    flex: 0 1 auto;
    min-width: 0;
    margin: 0;
    font-size: var(--sw-size-body);
    font-weight: var(--sw-weight-semibold);
  }

  .switcher-button {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    max-width: 100%;
    min-height: var(--row-h, var(--sw-hit-pointer));
    margin: 0;
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    font: inherit;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .switcher-button:is(:hover, :focus-visible),
  .switcher-button[aria-expanded="true"] {
    background: var(--sw-control-hover);
  }

  /* With no other camera to choose: the name on the same pill, with no chevron and no hover. */
  .plain {
    display: block;
    padding: 0 var(--sw-5);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    line-height: var(--row-h, var(--sw-hit-pointer));
  }

  .label,
  .plain {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* The row's last step, short of room under the bar: a line of its own, and a name too long for that takes another. */
  :global(.overlay[data-fit~='lines']) :is(.label, .plain) {
    overflow-wrap: anywhere;
    line-height: 1.25;
    text-align: left;
    white-space: normal;
  }

  :global(.overlay[data-fit~='lines']) .switcher-button {
    padding-block: var(--sw-2);
    border-radius: 22px;
  }

  :global(.overlay[data-fit~='lines']) .plain {
    padding-block: max(var(--sw-2), calc((var(--row-h) - 1.25em) / 2));
    border-radius: 22px;
  }

  .chevron {
    flex: none;
    width: 12px;
    height: 12px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
    opacity: 0.75;
  }

  /* The layer over the whole window: a clear scrim that takes a press outside the list, and the list. */
  .layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    color: var(--sw-text);
    font-size: var(--sw-size-small);
  }

  .scrim {
    position: absolute;
    inset: 0;
  }

  .sheet .scrim {
    background: rgba(0, 0, 0, 0.5);
  }

  .panel {
    position: absolute;
    width: min(340px, calc(100vw - 24px));
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-radius: var(--sw-r-panel);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
  }

  /* A phone: a sheet from the bottom, the whole width, up to 70 % of the height. */
  .sheet .panel {
    left: 0;
    right: 0;
    bottom: 0;
    width: auto;
    max-height: 70dvh;
    border-radius: var(--sw-r-sheet) var(--sw-r-sheet) 0 0;
    padding-bottom: env(safe-area-inset-bottom);
  }

  .head {
    position: relative;
    flex: none;
    display: flex;
    align-items: center;
    padding: var(--sw-5) var(--sw-5) var(--sw-2);
  }

  .sheet .head {
    padding: var(--sw-5) var(--sw-6) var(--sw-3);
  }

  .grabber {
    position: absolute;
    top: var(--sw-3);
    left: 50%;
    width: 36px;
    height: 4px;
    margin-left: -18px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-text-3);
  }

  .head h2 {
    flex: 1;
    margin: 0;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
  }

  .sheet .head h2 {
    font-size: var(--sw-size-title);
  }

  .done {
    min-height: var(--sw-hit-touch);
    padding: 0 var(--sw-4);
    border: 0;
    background: transparent;
    border-radius: var(--sw-r-control);
    color: var(--sw-accent);
    font: inherit;
    font-weight: var(--sw-weight-semibold);
    cursor: pointer;
  }

  .done:is(:hover, :focus-visible) {
    background: var(--sw-lift-glass);
  }

  .filter {
    margin: var(--sw-4) var(--sw-4) var(--sw-2);
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: rgba(255, 255, 255, 0.08);
    color: var(--sw-text);
    font: inherit;
  }

  .filter:is(:hover, :focus-visible) {
    background: var(--sw-lift-glass);
    box-shadow: none;
  }

  .rows {
    flex: 1 1 auto;
    min-height: 0;
    margin: 0;
    padding: var(--sw-2);
    list-style: none;
    overflow-y: auto;
    overscroll-behavior: contain;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    min-height: var(--sw-hit-pointer);
    padding: var(--sw-2) var(--sw-4);
    border-radius: var(--sw-r-control);
    cursor: pointer;
  }

  /* Where the keyboard or the pointer is. */
  .row.highlight {
    background: var(--sw-lift-glass);
  }

  .group-heading {
    margin-top: var(--sw-2);
    padding: var(--sw-2) var(--sw-4) var(--sw-1);
    border-top: 1px solid var(--sw-hairline);
    color: var(--sw-text-3);
    font-size: var(--sw-size-micro);
  }

  .row-name {
    flex: 1 1 auto;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--sw-3);
  }

  .tick {
    flex: none;
    width: 12px;
    height: 12px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .row-words {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: var(--sw-weight-medium);
  }

  .dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
  }

  .pulse {
    animation: pulse 1.6s ease-in-out infinite;
  }

  @keyframes pulse {
    50% { opacity: 0.35; }
  }

  /* The class of an event going on: the grid tile's chip, its dot and word in the class colour. */
  .class-chip {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    height: 18px;
    padding: 0 6px;
    border-radius: var(--sw-r-pill);
    font-size: var(--sw-size-chip);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    white-space: nowrap;
    background: rgba(0, 0, 0, 0.35);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .chip-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }

  .state {
    flex: none;
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .key {
    flex: none;
    width: 1ch;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
    text-align: right;
  }

  .none {
    padding: var(--sw-5) var(--sw-4);
    color: var(--sw-text-2);
  }

  .tone-live { color: var(--sw-live); }
  .tone-slow { color: var(--sw-slow); }
  .tone-bad { color: var(--sw-bad); }
  .tone-off { color: var(--sw-text-3); }
  .tone-recorded { color: var(--sw-recorded); }

  /* Touch: every row and the field at least 44 px. */
  @media (pointer: coarse) {
    .switcher-button,
    .row,
    .filter {
      min-height: var(--sw-hit-touch);
    }

    /* Phone portrait: keep a 44 px touch target while drawing only a 32 px pill inside it. */
    .switcher-button.compact {
      position: relative;
      min-width: var(--sw-hit-touch);
      justify-content: center;
      padding: 0 var(--sw-4);
      background: transparent;
    }

    .switcher-button.compact::before {
      content: '';
      position: absolute;
      inset: 6px 0;
      border-radius: var(--sw-r-pill);
      background: var(--sw-glass-strong);
      transition: background var(--sw-t-micro) var(--sw-ease-out);
      pointer-events: none;
    }

    .switcher-button.compact:is(:hover, :focus-visible)::before,
    .switcher-button.compact[aria-expanded="true"]::before {
      background: var(--sw-control-hover);
    }

    .name.compact .plain {
      margin: 6px 0;
      line-height: var(--sw-hit-pointer);
    }

    .switcher-button.compact .label,
    .switcher-button.compact .chevron {
      position: relative;
      z-index: 1;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .switcher-button {
      transition: none;
    }

    .pulse {
      animation: none;
    }
  }
</style>
