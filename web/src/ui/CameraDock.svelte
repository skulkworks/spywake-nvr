<!--
  The camera screen's timeline dock ("The camera timeline"): the status (the picture's time with
  seconds and its day), the track with its preview card, the live edge (a LIVE chip while live, else Go live), and
  the zoom (−, a logarithmic slider from 5 min to 24 h, +, the span), the transport (back 30 s, the previous event, play or pause, the next event, forward
  30 s, the speed; holding or right-clicking a 30 s button opens its bigger jumps), the day control under the time (‹
  the previous day, the day's name opening a calendar of the last 30 days, › the next day, each at the same time of
  day) and the actions (Snapshot, Save clip with Save event and the lengths). Laid out wide, narrow or as the phone landscape
  overlay, by the arrangement the screen gives (from the dock's own width). A plain line under it says why the track
  shows what it shows, when there is something to say.

  The screen owns the view, whether it is live, now and the coverage; the dock tells it what the person did:
  `oncommit` and `onlive` when a gesture on the track ends (the release rule is the screen's, `camera-dock.ts`),
  `ongolive` for the Go live button, `onzoom` with a new span, `onnote` for the line's button, `onplay` for play or
  pause, `onjump` with a jump (30 s, the hold menu, ‹ ›), `onstep` for the previous or next event, `onpickday` with a day from the calendar, `onspeed` with a
  speed, `onsnapshot` with its button, `onsave` with a clip length, `onsaveevent` for Save event, and `onscrubchange` with the time under
  the dragged playhead (null when the drag ends). What a jump does is the screen's (`camera-transport.ts`). The track's own zoom
  (wheel, pinch) writes the view through `view`, and the slider follows it. The preview card's picture slot is the
  screen's `picture` snippet (the sub-stream picture), with `keyPictureTimeUs` the time of the picture in it; over
  a gap, `still` is the stored still the screen has for the card's time, which `onstill` reports.
-->
<script lang="ts">
  import { tick, untrack, type Snippet } from 'svelte';
  import { dockMenuLayoutKey, dockStatus, goLiveLabel, sliderSpanUs, sliderValue, SLIDER_STEPS, SPAN_PRESETS_US, type DockNote } from './camera-dock';
  import {
    BACK_30S, calendar as calendarFor, dayControl, FORWARD_30S, holdMenu, HoldPress, holdStepLabel, keyPicturesOnly, SPEEDS, speedLabel, type Jump,
  } from './camera-transport';
  import { saveHeading, type snapshotItems } from './camera-save';
  import type { MoreItem } from './camera-more';
  import { ICONS } from './grid-icons';
  import type { Clock } from './grid-pictures';
  import type { Tone } from './tile-state';
  import type { CardPicture, CardSize } from './timeline/card-place';
  import type { CardStill } from './timeline/card';
  import type { CoverageHistory } from './timeline/coverage';
  import type { ClusterPill, PlainMotionSetting, TimelineEvent } from './timeline/events';
  import DayCalendar from './timeline/DayCalendar.svelte';
  import { fitPanel, focusShown, focusPanel, panelKey, tryFocus, watchPanel } from './timeline/popover';
  import { DOCK_ROW_STEPS, fitRow } from './timeline/row-fit';
  import PreviewTrack from './timeline/PreviewTrack.svelte';
  import type { PointerKind } from './timeline/sizes';
  import ShortLabel from './timeline/ShortLabel.svelte';
  import SpanPresets from './timeline/SpanPresets.svelte';
  import TimelineTrack from './timeline/TimelineTrack.svelte';
  import ZoomSlider from './timeline/ZoomSlider.svelte';
  import type { TimelineLayout, TimelineView } from './timeline/view';
  import { formatDayLabel, formatTime } from './timeline/timezone';
  import { formatSpanLabel, zoomInSpanUs, zoomOutSpanUs } from './timeline/zoom';
  import { SEC_US } from './timeline/units';
  import { passFocus } from './pass-focus';

  /** A Save clip length. `off`: why the length cannot be saved now (too long, its footage gone), or null when it can. */
  type SaveLength = { readonly label: string; readonly us: number; readonly off: string | null };

  interface Props {
    arrangement: TimelineLayout;
    /** The track as drawn: on its way to `settled` while it eases there. What is said and asked goes by `settled`. */
    view: TimelineView;
    settled: TimelineView;
    /** The timeline has a scale of its own for a cluster or an event: the span's button goes back to the person's. */
    visiting: boolean;
    /** The person's own span, for that button. */
    ownSpanUs: number;
    onleavevisit: () => void;
    live: boolean;
    nowUs: number;
    coverage: CoverageHistory;
    /** False for a camera with nothing recorded and not recording: the track is drawn without gestures. */
    gestures: boolean;
    /**
     * The track's keys act here (← → and ↑ ↓ move it): it takes the focus as a slider. False in Events' player, where
     * the transport's keys are the browser's and ↑ ↓ are the list's: there it is no slider.
     */
    trackKeys: boolean;
    pointer: PointerKind;
    timeZone: string;
    /** The live edge's chip while live: the camera's state ("Live", "Offline", …). */
    edgeChip: { text: string; tone: Tone; pulse: boolean } | null;
    note: DockNote | null;
    width?: number;
    busy?: boolean;
    /** Recorded footage plays now: the transport offers pause. */
    playing: boolean;
    /** Draws the preview card's picture (PreviewTrack's `picture`), and the time of the picture it draws. */
    picture: Snippet<[CardPicture]>;
    keyPictureTimeUs: number | null;
    /** The stored still for the card over a gap, and where the card wants one (PreviewTrack's `still`, `onstill`). */
    still: CardStill | null;
    onstill: (timeUs: number | null) => void;
    /** The time of the picture on screen when it is not the playhead's (a still kept while a seek's picture comes). */
    clockUs: number | null;
    /** Events drawn on the track. */
    events: readonly TimelineEvent[];
    /** Selected event ID drawn with the orange bracket in the track head. */
    selectedEventId: string | null;
    /** Plain motion setting. */
    plainMotion: PlainMotionSetting;
    /** Events opened for this camera since leaving live, shown on the Go live button ("Go live · 2"). */
    goLiveCount: number;
    /** The oldest footage (null while not known): the day control and the calendar grey the days before it. */
    earliestUs: number | null;
    /** Play's speed, in quarters of normal speed (4 is 1×). */
    speed: number;
    /** The row has no room for the speed: the screen has it in ⋯ (`openSpeed`). */
    speedInMore: boolean;
    /** The Save clip menu's lengths. */
    saveLengths: readonly SaveLength[];
    /** A still is on screen: the menu says it saves the recorded video around this time, not the still. */
    saveOverStill: boolean;
    /** The Save menu's snapshots (`snapshotItems`), and what one of them does. */
    snapshots: ReturnType<typeof snapshotItems>;
    onsavesnapshot: (from?: HTMLElement, boxes?: boolean, whole?: boolean) => void;
    /**
     * Save event's item in the Save clip menu, first in it ("Event 11:44:05–11:44:47"), while an event is selected or
     * playing; null when there is none. `saveEventOff`: why it cannot be saved now (its footage no longer kept,
     * longer than the server saves in one clip), shown as its tooltip, or null when it can.
     */
    saveEventLabel: string | null;
    saveEventOff: string | null;
    /** The item's tooltip when it can be used, when not the whole event's (a later part's). */
    saveEventHint: string | null;
    /** A snapshot or a save is under way: its button waits. */
    snapshotBusy: boolean;
    saveBusy: boolean;
    /** Snapshot can be taken: a picture is on screen. */
    canSnapshot: boolean;
    /** The clock the hold on a 30 s button is timed with. */
    clock: Clock;
    /** `tap`: a click beside the events, not a drag. */
    oncommit: (timeUs: number, detail?: { readonly tap?: boolean }) => void;
    onlive: (detail?: { readonly tap?: boolean }) => void;
    /** A gesture on the track was taken away: the view is as when it began. */
    oncancel: () => void;
    ongolive: () => void;
    onzoom: (spanUs: number) => void;
    onnote: (action: 'retry' | 'reload-days') => void;
    onplay: () => void;
    onscrubchange: (scrub: { timeUs: number; snapped: boolean } | null) => void;
    onpick: (event: TimelineEvent) => void;
    oncluster: (hit: { cluster: ClusterPill; view: TimelineView }) => void;
    onjump: (jump: Jump) => void;
    /** The previous or next event, as [ and ]. Without it the two buttons are left out. */
    onstep?: (direction: -1 | 1) => void;
    onpickday: (key: string) => void;
    onspeed: (speed: number) => void;
    /** Snapshot, with its button: the control the toast's focus goes back to (a click focuses no button in WebKit). */
    onsnapshot?: (from: HTMLElement) => void;
    onsave: (lengthUs: number) => void;
    onsaveevent: () => void;
    /**
     * Esc with a menu open asks the screen first (the order puts a zoom selection being dragged before the
     * menu): true when it used the key, and the menu then stays open.
     */
    onescape: () => boolean;
    /** A phone held upright: no zoom row, its span on the status line. */
    phonePortrait: boolean;
    /** False when an events list or drawer handle sits below the dock, so the dock omits bottom safe-area padding. */
    dockAtBottom: boolean;
    /** The ⋯ menu's entries (`camera-more.ts`). */
    moreItems: readonly MoreItem[];
  }

  let {
    arrangement,
    view = $bindable(),
    settled,
    visiting,
    ownSpanUs,
    onleavevisit,
    live,
    nowUs,
    coverage,
    gestures,
    trackKeys,
    pointer,
    timeZone,
    edgeChip,
    note,
    width = $bindable(0),
    busy = $bindable(false),
    playing,
    picture,
    keyPictureTimeUs,
    still,
    onstill,
    clockUs,
    events,
    selectedEventId,
    plainMotion,
    goLiveCount,
    earliestUs,
    speed,
    speedInMore,
    saveLengths,
    saveOverStill,
    snapshots,
    onsavesnapshot,
    saveEventLabel,
    saveEventOff,
    saveEventHint,
    snapshotBusy,
    saveBusy,
    canSnapshot,
    clock,
    oncommit,
    onlive,
    oncancel,
    ongolive,
    onzoom,
    onnote,
    onplay,
    onscrubchange,
    onpick,
    oncluster,
    onjump,
    onstep,
    onpickday,
    onspeed,
    onsnapshot,
    onsave,
    onsaveevent,
    onescape,
    phonePortrait,
    dockAtBottom,
    moreItems,
  }: Props = $props();

  // Without gestures there is no time but live to see, so zoom is off too, and its controls are described by the
  // note that says why.
  const noteId = $props.id();
  const zoomOffReason = $derived(!gestures && note ? noteId : undefined);

  let preview: ReturnType<typeof PreviewTrack> | undefined = $state();

  /** Takes away any gesture under way on the track, a 30 s button held, and an open menu. */
  export function cancel(): void {
    preview?.cancel();
    holds.back.cancel();
    holds.forward.cancel();
    holding = null;
    menu = null;
    opener = null;
  }

  // Menus: one open at a time, above the control that opened it, behaving as every panel over the timelines does
  // (timeline/popover.ts). Esc and a pick give the focus back to the control.
  type Menu = 'back' | 'forward' | 'speed' | 'calendar' | 'save' | 'more' | 'span';
  let menu = $state<Menu | null>(null);
  let opener: HTMLElement | null = null;
  let dockRoot: HTMLDivElement | undefined = $state();
  let menuElement: HTMLElement | undefined = $state();
  let saveButton: HTMLButtonElement | undefined = $state();

  /** Focuses the dock's first shown, enabled control; returns true when focus moved there. */
  export function focusFirstControl(): boolean {
    return focusShown(dockRoot);
  }

  /** Focuses the dock's ⋯ button when shown, else its first shown control; returns true when focus moved there. */
  export function focusMoreOrFirst(): boolean {
    const moreButton = dockRoot?.querySelector<HTMLElement>('[data-more]');
    if (tryFocus(moreButton)) return true;
    return focusFirstControl();
  }

  function restoreFocus(target: HTMLElement | null) {
    if (!tryFocus(target)) focusShown(dockRoot, menuElement);
  }

  const menuLayoutKey = $derived(dockMenuLayoutKey(phonePortrait, arrangement));
  let lastMenuLayoutKey = untrack(() => menuLayoutKey);
  $effect(() => {
    const key = menuLayoutKey;
    if (key === lastMenuLayoutKey) return;
    lastMenuLayoutKey = key;
    untrack(() => {
      if (menu === null) {
        if (opener && !opener.isConnected) opener = null;
        return;
      }
      const prev = opener;
      menu = null;
      opener = null;
      void tick().then(() => restoreFocus(prev));
    });
  });

  /**
   * A key pressed with a menu open and the focus outside it (the screen's keys come here first): the menu takes it.
   * False when no menu is open.
   */
  export function menuKey(event: KeyboardEvent): boolean {
    if (menu === null) return false;
    if (menuElement) onMenuKey(event);
    return true;
  }

  /** E: the Save clip menu, its first item (Save event, else the first length) focused; asked for while the button is off (the dock just came up), it
   * opens as soon as the button is on. */
  let saveWanted = $state(false);
  export function openSave(): void {
    saveWanted = true;
  }
  /** The speeds, from ⋯'s entry. */
  export function openSpeed(from: HTMLElement): void {
    void openMenu('speed', from);
  }
  $effect(() => {
    if (!saveWanted || !gestures || saveBusy || !saveButton) return;
    saveWanted = false;
    void openMenu('save', saveButton);
  });

  async function openMenu(kind: Menu, from: HTMLElement) {
    menu = kind;
    opener = from;
    await tick();
    if (!menuElement) return;
    fitPanel(menuElement);
    // Save's own entries come before the snapshots over them: E and Return save the event, as before.
    const first = kind === 'save' ? menuElement.querySelector<HTMLElement>('[data-save-event]:not(:disabled), [data-save-length]:not(:disabled)') : null;
    if (!first || !tryFocus(first)) focusPanel(menuElement);
  }

  function toggleMenu(kind: Menu, event: MouseEvent) {
    // ⋯ closes the speeds that hang from it.
    if (menu === kind || (speedInMore && kind === 'more' && menu === 'speed')) chose();
    else void openMenu(kind, event.currentTarget as HTMLElement);
  }

  function chose() {
    const target = opener;
    menu = null;
    opener = null;
    restoreFocus(target);
  }

  function onMenuKey(event: KeyboardEvent) {
    // Esc closes it once the screen has had it for a zoom selection being dragged (`onescape`).
    if (menuElement) panelKey(event, menuElement, () => { if (!onescape()) chose(); });
  }

  $effect(() => {
    if (menu === null) return;
    return watchPanel(() => (menu === null ? undefined : menuElement), () => opener, () => { menu = null; opener = null; }, chose);
  });

  // The 30 s buttons: a tap jumps 30 s; held for HOLD_MS (a ring fills) or right-clicked, the bigger jumps open.
  let holding = $state<'back' | 'forward' | null>(null);
  // The clock is the screen's for the dock's whole life.
  const holdClock = untrack(() => clock);
  const press30 = (which: 'back' | 'forward') => new HoldPress(holdClock, () => { holding = null; jump30(which); }, () => { holding = null; if (pressed) void openMenu(which, pressed.button); });
  const jump30 = (which: 'back' | 'forward') => onjump(which === 'back' ? BACK_30S : FORWARD_30S);
  const holds = { back: press30('back'), forward: press30('forward') };
  $effect(() => () => { holds.back.cancel(); holds.forward.cancel(); });

  // The press is followed by its own pointer: a finger's press is captured by the button it began on, so leaving the
  // button sends no pointerleave; a move off the button, or a release off it, cancels the press. The press belongs to
  // the pointer that began it until it ends: another finger's press, on either button, is passed over, and its
  // release, leave or cancel ends nothing.
  let pressed: { pointerId: number; button: HTMLElement } | null = null;
  let closing = false;
  const another = (event: PointerEvent) => pressed !== null && pressed.pointerId !== event.pointerId;
  function holdDown(which: 'back' | 'forward', event: PointerEvent) {
    if (event.button !== 0 || (event.currentTarget as HTMLButtonElement).disabled || another(event)) return;
    // With its own menu open, a press on the button only closes it.
    closing = menu === which;
    if (closing) return;
    menu = null;
    holding = which;
    pressed = { pointerId: event.pointerId, button: event.currentTarget as HTMLElement };
    holds[which].down();
  }
  function onButton(event: PointerEvent) {
    const r = pressed?.button.getBoundingClientRect();
    return !!r && event.clientX >= r.left && event.clientX <= r.right && event.clientY >= r.top && event.clientY <= r.bottom;
  }
  function holdMove(which: 'back' | 'forward', event: PointerEvent) {
    if (pressed?.pointerId === event.pointerId && !onButton(event)) holdCancel(which);
  }
  function holdUp(which: 'back' | 'forward', event: PointerEvent) {
    if (pressed?.pointerId !== event.pointerId) return;
    if (!onButton(event)) {
      holdCancel(which);
      return;
    }
    pressed = null;
    holds[which].up();
    holding = null;
  }
  // A pressing pointer that ends where the button does not hear it (the button disabled or gone under it) still ends
  // the press, so no later finger is passed over; the window hears it after the button's own handlers.
  $effect(() => {
    const ended = (event: PointerEvent) => {
      if (pressed?.pointerId !== event.pointerId) return;
      pressed = null;
      holds.back.cancel();
      holds.forward.cancel();
      holding = null;
    };
    window.addEventListener('pointerup', ended);
    window.addEventListener('pointercancel', ended);
    return () => {
      window.removeEventListener('pointerup', ended);
      window.removeEventListener('pointercancel', ended);
    };
  });
  /** A pointerleave or pointercancel: the press ends only when it is the pressing pointer's. */
  function holdEnd(which: 'back' | 'forward', event: PointerEvent) {
    if (!another(event)) holdCancel(which);
  }
  function holdCancel(which: 'back' | 'forward') {
    pressed = null;
    holds[which].cancel();
    if (holding === which) holding = null;
  }
  /** A click from the keyboard (Enter, Space) is a tap; a pointer's tap is told by the press above. */
  function holdClick(which: 'back' | 'forward', event: MouseEvent) {
    if (menu === which) {
      if (closing || event.detail === 0) chose();
      closing = false;
      return;
    }
    if (event.detail === 0) jump30(which);
  }
  /**
   * A right-click (or a long press the browser reports as one) opens the menu at once and ends that button's own hold;
   * while another pointer's press is under way it does nothing, so that press, and its hold, stay as they were.
   */
  function holdMenuOpen(which: 'back' | 'forward', event: MouseEvent) {
    event.preventDefault();
    if (pressed && !(event instanceof PointerEvent && event.pointerId === pressed.pointerId)) return;
    holdCancel(which);
    void openMenu(which, event.currentTarget as HTMLElement);
  }
  const holdMenus = { back: holdMenu(-1), forward: holdMenu(1) };

  // Now moves up to ten times a second for the track; what is said of it only with each second.
  const secondUs = $derived(Math.floor(nowUs / SEC_US) * SEC_US);
  const days = $derived(dayControl({ live, playheadUs: settled.playheadUs, nowUs: secondUs, earliestUs, timeZone }));
  const month = $derived(menu === 'calendar' ? calendarFor({ live, playheadUs: settled.playheadUs, nowUs: secondUs, earliestUs, timeZone }) : null);
  const oldestText = $derived(earliestUs === null ? '' : `${formatDayLabel(earliestUs, secondUs, timeZone)} ${formatTime(earliestUs, timeZone)}`);

  // A narrow dock's first row gives up what it has no room for.
  let firstRow = $state<HTMLElement>();
  let firstRowText = $state<HTMLElement>();
  let firstRowFit = $state('');
  $effect(() => {
    if (firstRow && firstRowText) return fitRow(firstRow, firstRowText, DOCK_ROW_STEPS, (steps) => { firstRowFit = steps; });
  });

  let scrub = $state.raw<{ timeUs: number; snapped: boolean } | null>(null);
  const status = $derived(dockStatus({ live, scrubUs: scrub?.timeUs ?? null, playheadUs: clockUs ?? settled.playheadUs, nowUs: secondUs, timeZone }));
  const cardSize: CardSize = $derived(arrangement === 'overlay' ? 'compact' : 'normal');
  const spanLabel = $derived(formatSpanLabel(settled.spanUs));
  const ownSpanLabel = $derived(formatSpanLabel(ownSpanUs));
  // A visit began with the spans open (an event opened by a key): the button is the way back now.
  $effect(() => {
    if (visiting) untrack(() => { if (menu === 'span') chose(); });
  });
  // On a short dock the way back and the slider stand in for each other: the focus goes from the one that went to the other.
  $effect(() => {
    void visiting;
    const zoom = dockRoot?.querySelector<HTMLElement>('[data-dock-zoom]');
    const focused = document.activeElement;
    if (!zoom?.contains(focused) || focused!.getClientRects().length > 0) return;
    if (!['[data-span-button]', '[data-zoom-slider]'].some((each) => tryFocus(zoom.querySelector<HTMLElement>(each)))) focusShown(zoom);
  });
  // What the track says as a slider: live, or the day and time at the playhead.
  const trackValueText = $derived(live ? 'Live' : `${status.day} ${status.time}`);
</script>

<!-- The speeds, over the button in the row or, where the row has no room for it, over ⋯. -->
{#snippet speeds()}
  <div class="popover speeds" role="menu" aria-label="Speed" tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu="speed">
    {#each SPEEDS as option (option)}
      <button type="button" class="btn" role="menuitemradio" aria-checked={option === speed} data-speed-option={option}
        title={keyPicturesOnly(option) ? 'Key pictures only' : undefined}
        onclick={() => { chose(); onspeed(option); }}>{speedLabel(option)}{#if keyPicturesOnly(option)}<span class="hint">key pictures</span>{/if}</button>
    {/each}
  </div>
{/snippet}

<!-- ⋯ ("Anatomy"): full screen and the keyboard shortcuts; on a phone the only way to the sheet.
     The Mac app's entries (camera-more.ts). With the actions, but at the end of the zoom row on a narrow dock, where the actions' row has no room for it. -->
{#snippet more()}
  <span class="anchor">
    <button type="button" class="btn ghost icon more" data-more aria-label="More" title="More"
      aria-haspopup="menu" aria-expanded={menu === 'more'} onclick={(e) => toggleMenu('more', e)}>
      <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><circle cx="4.5" cy="10" r="1.3" /><circle cx="10" cy="10" r="1.3" /><circle cx="15.5" cy="10" r="1.3" /></svg>
    </button>
    {#if menu === 'speed' && speedInMore}{@render speeds()}{/if}
    {#if menu === 'more'}
      <div class="popover mores" role="menu" aria-label="More" tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu="more">
        {#each moreItems as item (item.id)}
          {#if item.href}
            <a class="btn" href={item.href} role="menuitem" {...{ [`data-more-${item.id}`]: '' }}>{item.label}</a>
          {:else}
            <button type="button" class="btn" class:amber={item.amber} role={item.checked === undefined ? 'menuitem' : 'menuitemcheckbox'} aria-checked={item.checked}
              aria-label={item.says} title={item.title} disabled={item.off} {...{ [`data-more-${item.id}`]: '' }}
              onclick={() => { const from = opener; chose(); if (from) item.run?.(from); }}>{item.label}{#if item.hint}<span class="hint">{item.hint}</span>{/if}</button>
          {/if}
        {/each}
      </div>
    {/if}
  </span>
{/snippet}

<!-- Back or forward 30 s, with the bigger jumps over it once it has been held. -->
{#snippet jumpButton(which: 'back' | 'forward')}
  {@const back = which === 'back'}
  <span class="anchor">
    <button type="button" class="btn ghost jump" class:holding={holding === which} data-jump={which} use:passFocus={back ? [] : ['[data-jump="back"]']}
      aria-label="{back ? 'Back' : 'Forward'} 30 seconds" title={back ? 'Back 30 s · hold for bigger jumps (R)' : 'Forward 30 s · hold for bigger jumps'}
      aria-haspopup="menu" aria-expanded={menu === which} disabled={!back && live}
      onpointerdown={(e) => holdDown(which, e)} onpointermove={(e) => holdMove(which, e)} onpointerup={(e) => holdUp(which, e)} onpointercancel={(e) => holdEnd(which, e)}
      onpointerleave={(e) => holdEnd(which, e)} onclick={(e) => holdClick(which, e)} oncontextmenu={(e) => holdMenuOpen(which, e)}>
      {#if back}{@render jumpIcon(ICONS.back)}{/if}<span class="step">30s</span>{#if !back}{@render jumpIcon(ICONS.forward)}{/if}<span class="ring" aria-hidden="true"></span>
    </button>
    {#if menu === which}
      <div class="popover jumps" role="menu" aria-label="Jump {which}" tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu={which}>
        {#each holdMenus[which] as entry (entry.label)}
          <button type="button" class="btn" role="menuitem" data-hold-jump={entry.label} onclick={() => { chose(); onjump(entry.jump); }}>{entry.label}</button>
        {/each}
        {#if onstep}
          <hr class="menu-line" />
          <button type="button" class="btn" role="menuitem" data-hold-step onclick={() => { chose(); onstep(back ? -1 : 1); }}>{holdStepLabel(back ? -1 : 1)}</button>
        {/if}
      </div>
    {/if}
  </span>
{/snippet}
{#snippet jumpIcon(path: string)}<svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={path} /></svg>{/snippet}

<!-- The span in words, a button with the six spans in its menu: beside the slider, or by the day on a phone held
     upright. During a visit to an event or a cluster it has the person's own span instead, and goes back to it. -->
{#snippet spanButton()}
  <span class="anchor">
    <button type="button" class="btn span-btn" class:ghost={!phonePortrait} data-span-button data-span-label data-leave-visit={visiting ? '' : undefined}
      aria-label={visiting ? `Back to your timeline zoom, ${ownSpanLabel}` : `Timeline zoom, ${spanLabel}`} title={visiting ? 'Back to your timeline zoom' : 'Timeline zoom'}
      aria-haspopup={visiting ? undefined : 'menu'} aria-expanded={visiting ? undefined : menu === 'span'}
      disabled={!gestures} aria-describedby={zoomOffReason} onclick={(e) => { if (visiting) onleavevisit(); else toggleMenu('span', e); }}
      >{#if visiting}<svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><path d="M7.5 4 4 7.5 7.5 11M4 7.5h7.5a4 4 0 0 1 0 8H8" /></svg>{/if}<ShortLabel text={visiting ? ownSpanLabel : spanLabel} /></button>
    {#if menu === 'span'}
      <div class="popover spans" role="menu" aria-label="Timeline zoom" tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu="span">
        <SpanPresets options={SPAN_PRESETS_US} spanUs={settled.spanUs} onpick={(us) => { chose(); onzoom(us); }} />
      </div>
    {/if}
  </span>
{/snippet}

<!-- The time, the day control, and on a phone held upright the span. -->
{#snippet statusPart()}
  <div class="status" data-dock-status>
    <span class="time" class:live={status.tone === 'live'} data-dock-time data-ticks>{status.time}</span>
    <!-- The day control: ‹ the previous day, the day's name opening the calendar, › the next day, at the same time. -->
    <div class="days">
      <button type="button" class="btn icon day-step" data-day-previous use:passFocus={['[data-day-next]', '[data-dock-day]']} aria-label="Previous day, same time" title="Previous day, same time (Shift+Page Up)"
        disabled={!gestures || !days.previous} onclick={() => onjump({ kind: 'days', days: -1 })}>
        <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      </button>
      <button type="button" class="btn day" data-dock-day aria-haspopup="dialog" aria-expanded={menu === 'calendar'} title="Go to a day"
        disabled={!gestures} onclick={(e) => toggleMenu('calendar', e)}><ShortLabel text={status.day} /></button>
      <button type="button" class="btn icon day-step" data-day-next use:passFocus={['[data-day-previous]', '[data-dock-day]']} aria-label="Next day, same time" title="Next day, same time (Shift+Page Down)"
        disabled={!gestures || !days.next} onclick={() => onjump({ kind: 'days', days: 1 })}>
        <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><path d="M7.5 4.5 13 10l-5.5 5.5" /></svg>
      </button>
      {#if menu === 'calendar' && month}
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <div class="popover calendar" role="dialog" aria-label="Go to a day" tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu="calendar">
          <DayCalendar calendar={month} oldest={oldestText} onpick={(key) => { chose(); onpickday(key); }} />
        </div>
      {/if}
    </div>
    {#if phonePortrait}
      {@render spanButton()}
    {/if}
  </div>
{/snippet}

{#snippet edgePart()}
  <!-- The live edge: a LIVE chip while live, else Go live with the count of events opened since leaving live. -->
  <div class="edge" data-dock-edge>
    {#if live}
      {#if edgeChip}
        <span class="chip tone-{edgeChip.tone}" class:pulse={edgeChip.pulse} data-edge-chip><span class="dot" aria-hidden="true"></span>{edgeChip.text}</span>
      {/if}
    {:else}
      <button type="button" class="btn go-live" data-go-live use:passFocus={['[data-play]', '[data-track-slider]']} title="Go live (G)" aria-label={goLiveLabel(goLiveCount)} onclick={ongolive}>
        <span class="dot" aria-hidden="true"></span>Go live{#if goLiveCount > 0}<span class="badge" data-go-live-badge><span class="sep">{' · '}</span>{goLiveCount}</span>{/if}
      </button>
    {/if}
  </div>
{/snippet}

{#snippet previewTrack()}
  <PreviewTrack
    bind:this={preview}
    bind:view
    bind:width
    bind:busy
    {coverage}
    {nowUs}
    {pointer}
    {live}
    {events}
    {selectedEventId}
    {plainMotion}
    label="Timeline"
    size={cardSize}
    {picture}
    {keyPictureTimeUs}
    {still}
    {onstill}
    onscrub={(s) => { scrub = s; onscrubchange(s); }}
    {oncommit}
    {onlive}
    {oncancel}
    {onpick}
    {oncluster}
  />
{/snippet}

<div
  class="dock-body tl-{arrangement}"
  class:tl-phone={phonePortrait}
  class:steps={onstep}
  class:at-bottom={dockAtBottom}
  bind:this={dockRoot}
  data-camera-dock
  data-arrangement={arrangement}
  data-status-tone={status.tone}
  data-scrubbing={scrub ? 'true' : 'false'}
>
  {#if arrangement === 'narrow'}
    <div class="first" data-fit={firstRowFit} bind:this={firstRow}>
      <span class="text-size" aria-hidden="true" bind:this={firstRowText}></span>
      {@render statusPart()}
      {@render edgePart()}
    </div>
  {:else}
    {@render statusPart()}
  {/if}

  <!-- The track takes the focus as a slider: ← → move it 10 s, ↑ ↓ too (the screen's transport keys).
       Only Tab gives it the focus: a press on it keeps the focus where it was, so ↑ ↓ after a drag still walk the list. -->
  {#if gestures && trackKeys}
    <div
      class="track"
      role="slider"
      tabindex="0"
      aria-label="Timeline"
      aria-valuemin={earliestUs !== null ? Math.floor(earliestUs / 1_000_000) : undefined}
      aria-valuemax={Math.floor(nowUs / 1_000_000)}
      aria-valuenow={Math.floor((live ? nowUs : settled.playheadUs) / 1_000_000)}
      aria-valuetext={trackValueText}
      aria-keyshortcuts="ArrowLeft ArrowRight ArrowUp ArrowDown"
      data-track-slider
      onmousedown={(event) => event.preventDefault()}
    >
      {@render previewTrack()}
    </div>
  {:else if gestures}
    <div class="track">
      {@render previewTrack()}
    </div>
  {:else}
    <div class="track">
      <TimelineTrack bind:width {view} {coverage} {nowUs} {pointer} {live} {events} {selectedEventId} {plainMotion} label="Timeline" />
    </div>
  {/if}

  {#if arrangement !== 'narrow'}
    {@render edgePart()}
  {/if}

  {#if !phonePortrait}
    <div class="zoom" class:visiting data-dock-zoom>
      <button type="button" class="btn icon ghost" data-zoom-out title="Zoom out" aria-label="Zoom out" disabled={!gestures} aria-describedby={zoomOffReason} onclick={() => onzoom(zoomOutSpanUs(view.spanUs))}>
        <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><circle cx="8.5" cy="8.5" r="5" /><path d="M12.2 12.2 16.5 16.5M6.3 8.5h4.4" /></svg>
      </button>
      <ZoomSlider value={sliderValue(settled.spanUs)} max={SLIDER_STEPS} valueText={spanLabel} disabled={!gestures}
        aria-describedby={zoomOffReason} onslide={(value) => onzoom(sliderSpanUs(value))} data-zoom-slider />
      <button type="button" class="btn icon ghost" data-zoom-in title="Zoom in" aria-label="Zoom in" disabled={!gestures} aria-describedby={zoomOffReason} onclick={() => onzoom(zoomInSpanUs(view.spanUs))}>
        <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><circle cx="8.5" cy="8.5" r="5" /><path d="M12.2 12.2 16.5 16.5M6.3 8.5h4.4M8.5 6.3v4.4" /></svg>
      </button>
      {@render spanButton()}
      {#if arrangement === 'narrow'}{@render more()}{/if}
    </div>
  {/if}

  <!-- Transport: back 30 s, the previous event, play or pause, the next event, forward 30 s (hold a 30 s button, or right-click it, for bigger jumps), the speed. -->
  <div class="transport" data-dock-transport>
    {#if gestures}
      {@render jumpButton('back')}
      {#if onstep}
        <button type="button" class="btn ghost event" data-step-event="previous" aria-label="Previous event" title="Previous event ([)" onclick={() => onstep(-1)}>
          <svg class="ic solid" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.previousEvent} /></svg>
        </button>
      {/if}
      <button
        type="button"
        class="btn play"
        data-play={playing ? 'pause' : 'play'}
        aria-label={playing ? 'Pause' : 'Play'}
        title="Play or pause (Space)"
        onclick={onplay}
      >
        {#if playing}
          <svg class="ic solid" viewBox="0 0 20 20" aria-hidden="true"><rect x="5.5" y="4.5" width="3" height="11" rx="1" /><rect x="11.5" y="4.5" width="3" height="11" rx="1" /></svg>
        {:else}
          <svg class="ic solid" viewBox="0 0 20 20" aria-hidden="true"><path d="M6.5 4.5v11l9-5.5z" /></svg>
        {/if}
      </button>
      {#if onstep}
        <button type="button" class="btn ghost event" data-step-event="next" use:passFocus={['[data-step-event="previous"]']} aria-label="Next event" title="Next event (])" disabled={live} onclick={() => onstep(1)}>
          <svg class="ic solid" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.nextEvent} /></svg>
        </button>
      {/if}
      {@render jumpButton('forward')}
      {#if !speedInMore}
        <span class="anchor">
          <button type="button" class="btn ghost speed" data-speed={speed} aria-label="Speed {speedLabel(speed)}" title="Speed (J, K, L)"
            aria-haspopup="menu" aria-expanded={menu === 'speed'} disabled={live} onclick={(e) => toggleMenu('speed', e)}>{speedLabel(speed)}</button>
          {#if menu === 'speed'}{@render speeds()}{/if}
        </span>
      {/if}
    {/if}
  </div>
  <!-- Actions: Snapshot of the picture on screen, Save clip around the playhead, with Save event first in its menu. -->
  <div class="actions" data-dock-actions>
    {#if onsnapshot}
      <button type="button" class="btn ghost action" data-snapshot aria-label="Snapshot" title="Snapshot of the picture on screen (S)"
        disabled={!canSnapshot || snapshotBusy} aria-busy={snapshotBusy} onclick={(e) => onsnapshot(e.currentTarget)}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.snapshot} /></svg><span class="label">Snapshot</span>
      </button>
    {/if}
    <span class="anchor">
      <button type="button" class="btn ghost action save" bind:this={saveButton} data-save aria-label="Save" title="Save a clip or the event (E)"
        aria-haspopup="menu" aria-expanded={menu === 'save'} disabled={!gestures || saveBusy} aria-busy={saveBusy} onclick={(e) => toggleMenu('save', e)}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.save} /></svg><span class="label">Save</span>
      </button>
      {#if menu === 'save'}
        <div class="popover saves" role="menu" aria-label={saveOverStill ? 'Save the recorded video around this time' : `Save a clip around ${status.time}`}
          tabindex="-1" bind:this={menuElement} onkeydown={onMenuKey} data-dock-menu="save">
          {#each snapshots as item (item.label)}
            <button type="button" class="btn" role="menuitem" data-save-snapshot={item.whole ? 'whole' : item.enhanced ? 'enhanced' : item.boxes === null ? 'own' : 'other'} disabled={!canSnapshot || snapshotBusy}
              onclick={() => { const from = opener; chose(); onsavesnapshot(from ?? undefined, item.boxes ?? undefined, item.whole); }}>{item.label}</button>
          {/each}
          {#if snapshots.length}<hr class="menu-line" />{/if}
          {#if saveEventLabel !== null}
            <button type="button" class="btn" role="menuitem" data-save-event disabled={saveEventOff !== null}
              title={saveEventOff ?? saveEventHint ?? 'The event with 3 seconds either side'}
              onclick={() => { chose(); onsaveevent(); }}>{saveEventLabel}</button>
          {/if}
          <span class="menu-head" data-save-head>{saveOverStill ? 'Save the recorded video around this time' : saveHeading(status.time)}</span>
          {#each saveLengths as length (length.us)}
            <button type="button" class="btn" role="menuitem" data-save-length={length.us} disabled={length.off !== null}
              title={length.off ?? undefined}
              onclick={() => { chose(); onsave(length.us); }}>{length.label}</button>
          {/each}
        </div>
      {/if}
    </span>
    {#if arrangement !== 'narrow' || phonePortrait}{@render more()}{/if}
  </div>

  {#if note}
    <p class="note" id={noteId} data-dock-note={note.kind}>
      <span>{note.text}</span>
      {#if note.action}
        <button type="button" class="btn ghost small" data-note-action={note.action} onclick={() => onnote(note.action!)}>Try again</button>
      {/if}
    </p>
  {/if}
</div>

<style>
  .dock-body {
    /* Its own width decides how much the 30 s buttons show (below). */
    container: dock / inline-size;
    position: relative;
    display: grid;
    gap: 6px 12px;
    /* At the screen's lower edge: clear of a phone's rounded corners and home indicator. */
    padding: 6px max(14px, env(safe-area-inset-right)) max(8px, env(safe-area-inset-bottom)) max(14px, env(safe-area-inset-left));
    background: var(--sw-chrome);
    border-top: 1px solid var(--sw-hairline);
    color: var(--sw-text);
    user-select: none;
    -webkit-user-select: none;
  }

  /* The first column is only as wide as the time, so the track starts just after it and takes the rest. The row
     under it spans every column: the zoom at its left, play centred under the track, actions at the right. An item
     that spans the flexible column does not widen the time's column (CSS Grid sizing). */
  .tl-wide {
    grid-template-columns: auto minmax(280px, 1fr) auto;
    grid-template-areas: "status track edge";
    align-items: center;
  }

  .tl-wide .zoom,
  .tl-overlay .zoom {
    grid-area: 2 / 1 / 3 / 3;
    justify-self: start;
  }

  .tl-wide .transport {
    grid-area: 2 / 2 / 3 / 3;
    justify-self: center;
  }

  /* In the middle of the dock, so the zoom and the actions have as much room as each other. */
  .tl-overlay .transport {
    grid-area: 2 / 1 / 3 / 4;
    justify-self: center;
  }

  .tl-wide .actions,
  .tl-overlay .actions {
    grid-area: 2 / 2 / 3 / 4;
    justify-self: end;
  }

  .tl-narrow {
    grid-template-columns: minmax(0, 1fr) auto;
    grid-template-areas: "first first" "track track" "zoom zoom";
    padding: 8px max(12px, env(safe-area-inset-right)) max(10px, env(safe-area-inset-bottom)) max(12px, env(safe-area-inset-left));
  }

  /* Phone held upright: drop the zoom slider's row (its span button sits on the status line), trim vertical
     padding beyond the 44 px rows, and keep ⋯ with the actions on row 3. */
  .tl-narrow.tl-phone {
    grid-template-areas: "first first" "track track";
    gap: 2px 6px;
    padding: 2px max(8px, env(safe-area-inset-right)) 2px max(8px, env(safe-area-inset-left));
  }

  .tl-narrow.tl-phone.at-bottom {
    padding-bottom: max(2px, env(safe-area-inset-bottom));
  }

  /* The phone landscape overlay: glass over the picture's lower edge (the screen places it). */
  .tl-overlay {
    grid-template-columns: auto minmax(0, 1fr) auto;
    grid-template-areas: "status track edge";
    align-items: center;
    padding: 6px 10px 8px;
    gap: 4px 10px;
    border-radius: var(--sw-r-panel);
    background: var(--sw-glass-strong);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    border: 1px solid var(--sw-hairline);
    box-shadow: var(--sw-shadow-panel);
  }

  .status {
    grid-area: status;
    display: flex;
    flex-direction: column;
    gap: 4px;
    /* Wide enough for the recorded time and the day control with a date ("10:19:42", "‹ Wed 9 Dec ›") so the track
       does not move as the time changes between live and recorded, and no wider: the track starts just after it. */
    min-width: 132px;
  }

  /* A narrow dock's first row: the time, the day (and on a phone held upright the span), and the live edge at its end.
     `data-fit` has what it has given up (timeline/row-fit.ts). */
  .first {
    grid-area: first;
    position: relative;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    min-width: 0;
  }

  .first > * {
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

  .first .status {
    flex-direction: row;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .tl-phone .first .status {
    gap: 4px;
  }

  .first .edge {
    align-items: center;
    min-width: 0;
  }

  .tl-phone .go-live {
    padding: 0 var(--sw-4);
  }

  /* ‹ and › are there with room for nearly any words, so they don't come and go with the day they are pressed for. */
  .first:not([data-fit~='day-steps']) .days .day {
    min-width: 84px;
  }

  .first:not([data-fit~='day-steps']) .span-btn {
    min-width: 88px;
  }

  .first:not([data-fit~='day-steps']) .edge {
    justify-content: flex-end;
    min-width: 112px;
  }

  .first[data-fit~='tight'] .btn {
    padding: 0 5px;
  }

  .first[data-fit~='day-steps'] .day-step,
  .first[data-fit~='dot'] .go-live .dot,
  .first[data-fit~='badge'] .go-live .badge,
  .first[data-fit~='minutes'] :global([data-drop='minutes']),
  .first[data-fit~='weekday'] :global([data-drop='weekday']) {
    display: none;
  }

  .first[data-fit~='time'] .time {
    font-size: var(--sw-size-body);
  }

  .span-btn {
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .zoom .span-btn {
    justify-content: flex-start;
    min-width: 72px;
    padding: 0 var(--sw-3);
    font-weight: var(--sw-weight-regular);
  }

  /* Room for the way back from a visit, so that the slider beside it stays put. */
  .tl-wide .span-btn {
    min-width: 104px;
  }

  .span-btn .ic {
    flex: none;
    margin-right: 3px;
  }

  .tl-phone .span-btn {
    padding: 0 8px;
    background: var(--sw-raised);
    color: var(--sw-text-2);
  }

  .tl-phone .span-btn:is(:hover, :focus-visible) {
    background: var(--sw-control);
    color: var(--sw-text);
  }

  .spans {
    left: 50%;
    transform: translateX(-50%);
    flex-direction: column;
    flex-wrap: nowrap;
    gap: 0;
  }

  .tl-overlay .status {
    justify-self: start;
    min-width: 0;
  }

  /* The most-read text in the dock: centred over the day control, in the recorded blue away from live. */
  .time {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 22px;
    font-size: var(--sw-size-body);
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    color: var(--sw-recorded);
    white-space: nowrap;
  }

  .tl-phone .time {
    font-size: var(--sw-size-title);
  }

  /* While live the time is muted: the edge says LIVE. */
  .time.live {
    color: var(--sw-text-2);
  }

  /* The day control: ‹ day › in small raised buttons, the calendar above it. */
  .days {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 2px;
  }

  .days .btn {
    min-height: var(--sw-hit-pointer);
    height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 8px;
    font-size: var(--sw-size-caption);
    background: var(--sw-raised);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .days .btn.icon {
    width: var(--sw-hit-pointer);
    padding: 0;
  }

  .days .btn.day {
    min-width: 48px;
  }

  .days .btn:is(:hover, :focus-visible) {
    background: var(--sw-control);
    color: var(--sw-text);
  }

  .anchor {
    position: relative;
    display: inline-flex;
  }

  /* A menu or the calendar, above the control that opened it; solid, since it lies over the track's marks and labels. */
  .popover {
    position: absolute;
    bottom: calc(100% + 8px);
    z-index: 30;
    display: flex;
    flex-wrap: wrap;
    max-width: calc(100vw - 16px);
    overflow-y: auto;
    gap: 4px;
    padding: 5px;
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    border: 1px solid var(--sw-hairline-strong);
    box-shadow: var(--sw-shadow-panel);
    animation: rise var(--sw-t-reveal) var(--sw-ease-out);
  }

  .jumps,
  .speeds {
    left: 50%;
    transform: translateX(-50%);
  }

  .saves,
  .mores {
    right: 0;
  }

  /* Over ⋯, at the dock's right edge. */
  .more ~ .speeds {
    left: auto;
    right: 0;
    transform: none;
  }

  /* As wide as its words, not as the button it hangs from. */
  .saves {
    width: max-content;
    max-width: min(340px, calc(100vw - 16px));
  }

  .mores {
    flex-direction: column;
    flex-wrap: nowrap;
  }

  .mores .btn {
    justify-content: space-between;
    gap: var(--sw-4);
  }

  .mores a.btn {
    text-decoration: none;
  }

  .more .ic circle {
    fill: currentColor;
    stroke: none;
  }

  .popover .btn {
    background: var(--sw-control);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }

  .popover .btn[aria-checked="true"] {
    background: var(--sw-accent-tint);
    color: var(--sw-accent-text);
  }

  .popover .btn[aria-checked="true"]:is(:hover, :focus-visible) {
    background: var(--sw-accent-tint-hover);
  }

  .popover .btn.amber {
    color: var(--sw-slow);
  }

  .popover .hint {
    margin-left: 4px;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  /* Between two kinds of entries: it takes a line of its own. */
  .menu-line {
    flex: 0 0 100%;
    height: 1px;
    margin: 0;
    border: 0;
    background: var(--sw-hairline);
  }

  .menu-head {
    align-self: center;
    padding: 0 6px;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .calendar {
    left: 0;
  }

  /* The 30 s buttons: the step beside the arrow, and a ring that fills while held. */
  .jump {
    position: relative;
    gap: 2px;
    min-width: 72px;
    padding: 0 6px;
    -webkit-touch-callout: none;
  }

  .step {
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
  }

  /* Phone portrait under 400 px: keep 30 s labels slightly tighter so transport + Snapshot + Save + ⋯ fit one row. */
  @container dock (max-width: 399px) {
    .tl-phone .transport,
    .tl-phone .actions {
      gap: 2px;
    }

    .tl-phone .transport .jump {
      padding: 0 4px;
    }
  }

  /* A dock under 360 px (a 320 px phone): the 30 s buttons are 44 px icons, their "30s" left to their names, so the
     transport and the actions keep one row with a target of their own each. */
  @media (max-width: 359px) {
    .tl-narrow.tl-phone {
      column-gap: 0;
      padding-inline: max(4px, env(safe-area-inset-left)) max(4px, env(safe-area-inset-right));
    }
  }

  @container dock (max-width: 359px) {
    .tl-phone .transport,
    .tl-phone .actions {
      gap: 0;
    }

    .tl-phone .transport .speed {
      padding: 0 4px;
    }

    .transport .jump {
      min-width: 44px;
      padding: 0;
    }

    .transport .jump .step {
      display: none;
    }
  }

  .ring {
    position: absolute;
    inset: -2px;
    border-radius: calc(var(--sw-r-control) + 2px);
    border: 2px solid var(--sw-accent);
    opacity: 0;
    pointer-events: none;
  }

  .jump.holding .ring {
    animation: hold 420ms linear forwards;
  }

  @keyframes hold {
    from { opacity: 0; clip-path: inset(0 100% 0 0); }
    to { opacity: 1; clip-path: inset(0 0 0 0); }
  }

  @keyframes rise {
    from { opacity: 0; translate: 0 4px; }
  }

  /* The main button is the widest. */
  .play {
    width: 52px;
    padding: 0;
  }

  .event {
    min-width: 38px;
    padding: 0;
  }

  /* Drawn 11.5 px high, as the Mac's. */
  :is(.play, .event) .ic {
    width: 21px;
    height: 21px;
  }

  .speed {
    min-width: 38px;
    padding: 0 var(--sw-2);
    font-variant-numeric: tabular-nums;
  }

  .ic.sm {
    width: 16px;
    height: 16px;
  }

  .actions {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .action {
    padding: 0 var(--sw-4);
  }

  /* The words go where the row is short, Save's first; the overlay has room for neither. The names stay as labels for
     assistive technology. */
  .tl-overlay .action .label {
    display: none;
  }

  /* The narrowest wide dock, where the transport is centred under the track. */
  @container dock (max-width: 819px) {
    .tl-wide .save .label {
      display: none;
    }
  }

  @container dock (max-width: 539px) {
    .save .label {
      display: none;
    }
  }

  @container dock (max-width: 499px) {
    .action .label {
      display: none;
    }
  }

  .tl-narrow .transport {
    justify-content: space-around;
  }

  .track {
    grid-area: track;
    position: relative;
    min-width: 0;
    border-radius: var(--sw-r-control);
  }

  /* The pointer has a line and a card of its own here, so only the keyboard's place lightens the row. */
  .track:focus-visible {
    background: var(--sw-lift);
  }

  .edge {
    grid-area: edge;
    display: flex;
    justify-content: flex-end;
    min-width: 92px;
  }

  .zoom {
    grid-area: zoom;
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

  .transport {
    grid-area: transport;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 4px;
  }

  .actions {
    grid-area: actions;
  }

  .tl-wide .zoom {
    --zoom-slider-w: 96px;
  }

  /* The narrowest wide dock: the slider gives way before it reaches the transport, centred under the track. */
  @container dock (max-width: 859px) {
    .tl-wide .zoom {
      --zoom-slider-w: 72px;
    }
  }

  @container dock (max-width: 819px) {
    .tl-wide .zoom {
      --zoom-slider-w: 56px;
    }

    .tl-wide .span-btn {
      min-width: 88px;
    }

    .tl-wide .span-btn :global([data-drop='minutes']) {
      display: none;
    }
  }

  /* No row for a place with nothing in it yet: transport and actions while empty, and the note while there is none
     (it is drawn only when there is one, on a row of its own across the dock). */
  .transport:empty,
  .actions:empty {
    display: none;
  }

  /* Narrow: the transport spread across the first column, the actions in the second, on one row under the zoom. */
  .tl-narrow .transport {
    grid-area: auto;
    grid-column: 1;
    grid-row: 4;
  }

  .tl-narrow .actions {
    grid-area: auto;
    grid-column: 2;
    grid-row: 4;
  }

  .tl-narrow.tl-phone .transport {
    grid-row: 3;
  }

  .tl-narrow.tl-phone .actions {
    grid-row: 3;
  }

  .note {
    grid-column: 1 / -1;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    margin: 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3);
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .btn:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .btn:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  .btn.icon {
    padding: 0;
  }

  .btn.ghost {
    background: transparent;
    color: var(--sw-text-2);
  }

  .btn.ghost:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .btn.small {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    font-size: var(--sw-size-caption);
  }

  .go-live {
    background: transparent;
    color: var(--sw-live-text);
    box-shadow: inset 0 0 0 1px var(--sw-live-ring);
    white-space: nowrap;
  }


  /* The count of events since leaving live, as a badge; its text reads "Go live · 2" (the dot is for reading aloud). */
  .badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 18px;
    height: 18px;
    padding: 0 5px;
    margin-left: 2px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-live);
    color: var(--sw-video);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-bold);
    font-variant-numeric: tabular-nums;
  }

  .badge .sep {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  .go-live:is(:hover, :focus-visible) {
    background: var(--sw-live-wash);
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

  /* Play and pause are filled shapes. */
  .ic.solid {
    fill: currentColor;
    stroke: none;
  }

  .tl-narrow .zoom {
    --zoom-slider-flex: 1;
    --zoom-slider-w: auto;
  }

  .tl-overlay .zoom {
    --zoom-slider-w: 72px;
  }

  @container dock (max-width: 789px) {
    .tl-overlay .span-btn {
      display: none;
    }
  }

  /* The way back is worth more than the slider while there is one. */
  .tl-overlay .visiting .span-btn {
    display: inline-flex;
  }

  .tl-overlay .visiting :global([data-zoom-slider]) {
    display: none;
  }

  /* On the smallest phones held sideways its place is that of − and + as well; a pinch still zooms. */
  @container dock (max-width: 699px) {
    .tl-overlay .visiting :is([data-zoom-out], [data-zoom-in]) {
      display: none;
    }
  }

  @container dock (max-width: 639px) {
    .tl-overlay .zoom {
      --zoom-slider-w: 44px;
    }
  }

  @container dock (max-width: 569px) {
    .tl-overlay .jump {
      min-width: 54px;
      padding: 0 4px;
    }
  }

  .chip {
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
    white-space: nowrap;
    background: var(--sw-glass);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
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

  .pulse .dot {
    animation: pulse 1.6s ease-in-out infinite;
  }

  @keyframes pulse {
    50% { opacity: 0.35; }
  }

  /* With the previous and next event in the row, the 30 s buttons lose their words where it is short: on a phone, held
     either way, in the narrowest narrow dock and in the narrowest wide one. (These widths are inside the dock's padding.) */
  .steps.tl-overlay .step {
    display: none;
  }

  .steps.tl-overlay .jump {
    min-width: 38px;
    padding: 0;
  }

  @container dock (max-width: 483px) {
    .steps.tl-narrow .step {
      display: none;
    }

    .steps.tl-narrow .transport .jump {
      min-width: 38px;
      padding: 0;
    }
  }

  @container dock (max-width: 931px) {
    .steps.tl-wide .step {
      display: none;
    }

    .steps.tl-wide .jump {
      min-width: 38px;
      padding: 0;
    }
  }

  @container dock (max-width: 569px) {
    .steps .save .label {
      display: none;
    }

    .steps.tl-overlay .transport {
      gap: 0;
    }

    .steps.tl-overlay .zoom {
      gap: 2px;
    }
  }

  @container dock (max-width: 539px) {
    .steps .action .label {
      display: none;
    }
  }

  .steps.tl-phone .action .label {
    display: none;
  }

  @container dock (max-width: 379px) {
    .steps.tl-phone :is(.transport, .actions) {
      gap: 0;
    }
  }

  /* A phone up to 375 px wide: eight targets of 44 px side by side. */
  @media (max-width: 375px) {
    .steps.tl-narrow.tl-phone {
      column-gap: 0;
      padding-inline: max(4px, env(safe-area-inset-left)) max(4px, env(safe-area-inset-right));
    }
  }

  /* Touch: every control at least 44 px. */
  @media (pointer: coarse) {
    .steps.dock-body .transport .jump {
      min-width: var(--sw-hit-touch);
    }

    @container dock (max-width: 931px) {
      .steps.tl-wide .transport {
        gap: 0;
      }
    }

    @container dock (max-width: 779px) {
      .steps.tl-wide .zoom {
        --zoom-slider-w: 44px;
      }

      .steps.tl-wide .action .label {
        display: none;
      }
    }

    .btn {
      min-height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }

    .btn.small {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (pointer: coarse) {
    .days .btn {
      min-height: var(--sw-hit-touch);
      height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }

    .days .btn.icon {
      width: var(--sw-hit-touch);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .pulse .dot,
    .popover {
      animation: none;
    }

    /* The hold still takes its time; the ring shows at once rather than filling. */
    .jump.holding .ring {
      animation: none;
      opacity: 1;
    }
  }
</style>
