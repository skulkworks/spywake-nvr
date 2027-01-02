// Every key of the web client in one table: per screen, each key, what it does and when it does not apply. The cheat
// sheet draws it, docs/keys.md has the same table (a unit test checks the two are equal), and the key tests run from it. The handlers stay where they were (the grid,
// the camera screen, the transport, the Events screen, the menus); this table says what they do.
import { writable } from 'svelte/store';

/** A part of the sheet: a screen, or a part of one that has keys of its own. */
export type KeyScreen = 'anywhere' | 'grid' | 'arrange' | 'overview' | 'camera' | 'timeline' | 'events' | 'player' | 'settings' | 'layers';

export type KeyEntry = {
  /** The entry's name for the tests that check it (`grid.open`). */
  readonly id: string;
  /** The keys, as the sheet draws them: each a key or a chord (`⇧←`); `⌘` reads `Ctrl` off a Mac. */
  readonly keys: readonly string[];
  readonly action: string;
  /** When it does not apply, beyond its section's rule. */
  readonly not?: string;
  /** Shown only where the server has events. */
  readonly events?: true;
};

type KeySection = {
  readonly screen: KeyScreen;
  readonly title: string;
  /** What holds for every key of the section: when none of them acts. */
  readonly rule: string;
  readonly entries: readonly KeyEntry[];
  /** The whole section is about events. */
  readonly events?: true;
};

export const KEY_SECTIONS: readonly KeySection[] = [
  {
    screen: 'anywhere',
    title: 'Anywhere',
    rule: 'Not while typing in a field, nor with ⌘ or Ctrl held (but ⌘ where shown).',
    entries: [
      { id: 'anywhere.sheet', keys: ['?'], action: 'This sheet: open or close it' },
      { id: 'anywhere.close', keys: ['Esc'], action: 'Close this sheet, and put the focus back where it was' },
      { id: 'anywhere.settings', keys: ['⌘,'], action: 'Settings, also while typing in a field', not: 'Signed out, or while a menu, sheet or other layer is open (it waits)' },
    ],
  },
  {
    screen: 'grid',
    title: 'Grid',
    rule: 'Not while typing in a field, with a modifier held (but ⌘ where shown), for a key held down, while arranging, or with a menu or sheet open.',
    entries: [
      { id: 'grid.open', keys: ['1–0'], action: 'Open camera 1 to 10, in the grid’s order' },
      { id: 'grid.tile', keys: ['Enter', 'Space'], action: 'Open the camera whose tile has the focus', not: 'Space at a recorded time (it plays or pauses)' },
      { id: 'grid.part', keys: ['Drag over it', '⌘ scroll'], action: 'Open a camera on part of its picture' },
      { id: 'grid.overview', keys: ['T'], action: 'All-cameras timeline on or off' },
      { id: 'grid.overview-close', keys: ['Esc'], action: 'Close the all-cameras timeline', not: 'While it is closed' },
      { id: 'grid.play', keys: ['Space'], action: 'Play or pause the grid', not: 'While live' },
      { id: 'grid.step', keys: ['[', ']'], action: 'Previous or next event on any of the cameras (without events: the previous or next recording)', not: 'While live (but [ with the timeline open)' },
      { id: 'grid.arrange', keys: ['A'], action: 'Arrange this grid', not: 'With no cameras in it' },
      { id: 'grid.events', keys: ['V'], action: 'Events', events: true },
      { id: 'grid.full-screen', keys: ['F'], action: 'Full screen on or off', not: 'Where the browser has no full screen (iPhone)' },
      { id: 'grid.readout', keys: ['I'], action: 'Performance figures on each tile, on or off' },
      { id: 'grid.boxes', keys: ['B'], action: 'Detection boxes on or off (kept on this device)', not: 'With no cameras in it', events: true },
      { id: 'grid.fit', keys: ['W'], action: 'Fill the tiles with their pictures, or show them whole (kept on this device)', not: 'With no cameras in it' },
    ],
  },
  {
    screen: 'arrange',
    title: 'Arranging the grid',
    rule: 'While arranging (A). Not while typing in a field, with ⌘ or Ctrl held, or for a key held down; while a tile is dragged, only Esc; while the size picker is open, only its own keys (arrows, Enter, Space) and Esc.',
    entries: [
      { id: 'arrange.focus', keys: ['←', '→', '↑', '↓'], action: 'Move the focus between tiles (from none, to the first)' },
      { id: 'arrange.move', keys: ['⌥←', '⌥→', '⌥↑', '⌥↓', '[', ']'], action: 'Move the focused camera earlier or later (Fit all turns into columns)', not: 'With no tile focused' },
      { id: 'arrange.size', keys: ['S'], action: 'The focused camera’s size picker', not: 'With no tile focused' },
      { id: 'arrange.done', keys: ['Enter'], action: 'Done: keep the layout on this device', not: 'With the focus on a button, link or field (it takes its own Enter)' },
      { id: 'arrange.close', keys: ['Esc'], action: 'A step back: put a dragged tile back, else close the size picker, else stop arranging without keeping the changes' },
    ],
  },
  {
    screen: 'overview',
    title: 'All-cameras timeline',
    rule: 'On the grid while the timeline is open. Tab moves between the time track, camera names and controls.',
    entries: [
      { id: 'overview.span', keys: ['←', '→', 'Home', 'End'], action: 'The span from 1 h to 24 h, with the focus on its slider' },
      { id: 'overview.seek', keys: ['←', '→', 'Home', 'End'], action: 'Seek the grid or return to live, with the focus on the time track' },
      { id: 'overview.step', keys: ['[', ']'], action: 'Previous or next event on any of its cameras; [ also from live, and ] past the newest goes live (without events: the previous or next recording, away from live)' },
      { id: 'overview.open', keys: ['Enter'], action: 'Open that camera at the grid time, with its timeline', not: 'Unless a camera’s name has the focus' },
    ],
  },
  {
    screen: 'camera',
    title: 'Camera',
    rule: 'Not while typing in a field, with a modifier held (but ⌘ where shown), for a key held down, or with a menu, the camera list or a sheet open.',
    entries: [
      { id: 'camera.panel', keys: ['T'], action: 'Timeline on or off' },
      { id: 'camera.events-panel', keys: ['V'], action: 'The camera’s events on or off', not: 'On a phone, or a tablet held upright (the list comes with the timeline)', events: true },
      {
        id: 'camera.escape', keys: ['Esc'],
        action: 'One step back: cancel a zoom selection being dragged, else end Enhance, else end the area search, else shut the talk bar, else leave a cluster on the timeline, else reset the picture’s zoom, else take the timeline down, else the events, else go back (to Events when the camera was opened from there, else to the grid)',
      },
      { id: 'camera.switch', keys: ['1–0'], action: 'Switch to camera 1 to 10 in the grid’s order, keeping the timeline and the events up or down, and the time', not: '0 with the timeline up (it is the timeline’s 1 h)' },
      { id: 'camera.cameras', keys: ['C'], action: 'Choose camera', not: 'With no other camera to switch to' },
      { id: 'camera.events', keys: ['↑', '↓'], action: 'Newer or older event in the camera’s list', not: 'Without the list on screen; with the focus on a slider or the timeline' },
      { id: 'camera.zoom', keys: ['⌘↑', '⌘↓'], action: 'Zoom the picture in or out around its centre, repeating while held' },
      { id: 'camera.part', keys: ['Drag over it'], action: 'Zoom to that part of the picture' },
      { id: 'camera.pointer-zoom', keys: ['⌘ scroll'], action: 'Zoom the picture around the pointer' },
      { id: 'camera.pan', keys: ['Scroll', '⌘ drag'], action: 'Move the zoomed picture' },
      { id: 'camera.snapshot', keys: ['S'], action: 'Snapshot of the picture on screen' },
      { id: 'camera.compare', keys: ['O'], action: 'Switch between the enhanced picture and the original', not: 'Without an enhanced picture' },
      { id: 'camera.save', keys: ['E'], action: 'The Save clip menu, on its first entry (Save event when an event is selected), in the timeline’s row or, with the timeline down, in the bar over the picture', not: 'For a camera that has never recorded' },
      { id: 'camera.full-screen', keys: ['F'], action: 'Full screen on or off (the timeline and the events go down for it)', not: 'Where the browser has no full screen (iPhone)' },
      { id: 'camera.fit', keys: ['W'], action: 'Fill the space with the picture, or show it whole (kept on this device)', not: 'On a phone or tablet held upright (always whole)' },
      { id: 'camera.performance', keys: ['I'], action: 'Performance figures on or off (kept on this device, the grid’s too)', not: 'Away from live (they are the live picture’s)' },
      { id: 'camera.sound', keys: ['M'], action: 'The camera’s sound on or off (every camera opens silent)', not: 'Where its sound is off or not yours to hear' },
      { id: 'camera.talk', keys: ['H'], action: 'Held: talk through the camera', not: 'With the talk bar shut (its button is beside the sound’s)' },
      { id: 'camera.boxes', keys: ['B'], action: 'Detection boxes on or off (kept on this device)', not: 'Where the camera has no detection', events: true },
    ],
  },
  {
    screen: 'timeline',
    title: 'Timeline and playback',
    rule: 'In the camera view, timeline up or down, for a camera that has recordings; as the camera’s keys, but ⇧ only where shown.',
    entries: [
      { id: 'timeline.play', keys: ['Space'], action: 'Play or pause', not: 'With the focus on a button or a link (Space presses it)' },
      { id: 'timeline.ten', keys: ['←', '→'], action: '10 s back or forward', not: 'With the focus on the zoom slider or the play bar’s line (its own keys move it)' },
      { id: 'timeline.minute', keys: ['⇧←', '⇧→'], action: '1 min back or forward', not: 'With the focus on the zoom slider (its own keys move it)' },
      { id: 'timeline.hour', keys: ['PgUp', 'PgDn'], action: '1 h back or forward', not: 'With the focus on the zoom slider (its own keys move it)' },
      { id: 'timeline.day', keys: ['⇧PgUp', '⇧PgDn'], action: 'Previous or next day, at the same time', not: 'With the focus on the zoom slider (its own keys move it)' },
      { id: 'timeline.back', keys: ['R'], action: 'Back 30 s, also from live' },
      { id: 'timeline.event', keys: ['[', ']'], action: 'Previous or next event on the timeline (without events: the previous or next break in recording)' },
      { id: 'timeline.step', keys: [',', '.'], action: 'One picture back or forward', not: 'Unless paused away from live' },
      { id: 'timeline.speed', keys: ['J', 'K', 'L'], action: 'Slower, normal speed, faster', not: 'While live' },
      { id: 'timeline.zoom', keys: ['−', '='], action: 'Zoom the timeline out or in', not: 'With the timeline down' },
      { id: 'timeline.zoom-reset', keys: ['0'], action: 'Timeline back to 1 h', not: 'With the timeline down (0 is then camera 10)' },
      { id: 'timeline.live', keys: ['G'], action: 'Go live' },
      { id: 'timeline.track', keys: ['↑', '↓'], action: '10 s forward or back, with the focus on the timeline (a slider: the keys above move it too)', not: 'In the Events player (its timeline takes no focus)' },
      { id: 'timeline.no-snap', keys: ['⌥ while dragging'], action: 'No snapping to events and footage' },
    ],
  },
  {
    screen: 'events',
    title: 'Events',
    rule: 'Not while typing in a field, with ⌘, Ctrl or ⌥ held (but ⌘ where shown), or with Filters or the day menu open (their keys are their own).',
    events: true,
    entries: [
      { id: 'events.search', keys: ['/', '⌘F'], action: 'Search events', not: 'On a server that can’t search' },
      { id: 'events.search-keys', keys: ['Enter', 'Esc', '↑', '↓'], action: 'In the search: search now; clear it; move through what it found' },
      { id: 'events.step', keys: ['↑', '↓'], action: 'Newer or older event, by row, also with the focus in the player (of a search: a better or a lesser match)' },
      { id: 'events.open', keys: ['Enter'], action: 'Open the focused or selected event in the camera view' },
      { id: 'events.classes', keys: ['P', 'V', 'A'], action: 'People, vehicles, animals: filter on or off', not: 'For a key held down' },
      { id: 'events.motion', keys: ['M'], action: 'Plain motion: filter on or off (it takes turns with the classes)', not: 'Unless plain motion is listed (Settings, Viewing), or for a key held down' },
      { id: 'events.day', keys: ['←', '→'], action: 'Previous or next day', not: 'Unless the list has the focus' },
      { id: 'events.cameras', keys: ['C'], action: 'Open Filters', not: 'For a key held down' },
      { id: 'events.clear', keys: ['X'], action: 'Clear every filter, and the search', not: 'For a key held down' },
      { id: 'events.escape', keys: ['Esc'], action: 'Close Filters or the day menu, else leave a cluster on the player’s timeline, else close the player, else end the search' },
    ],
  },
  {
    screen: 'player',
    title: 'Events player',
    rule: 'The camera view inside Events: every other key is the Events screen’s. Not with a menu open.',
    events: true,
    entries: [
      { id: 'player.play', keys: ['Space'], action: 'Play or pause', not: 'With the focus on a button or a link' },
      { id: 'player.step', keys: [',', '.'], action: 'One picture back or forward', not: 'Unless paused' },
      { id: 'player.fit', keys: ['W'], action: 'Fill the space with the picture, or show it whole', not: 'On a phone or tablet held upright (always whole)' },
      { id: 'player.boxes', keys: ['B'], action: 'Detection boxes on or off', not: 'Where the camera has no detection' },
    ],
  },
  {
    screen: 'settings',
    title: 'Settings',
    rule: 'Not while typing in a field, or with a sheet open.',
    entries: [
      { id: 'settings.search', keys: ['/', '⌘F'], action: 'Search settings' },
      { id: 'settings.search-keys', keys: ['Enter', 'Esc'], action: 'In the search: open the first match; clear it' },
      { id: 'settings.sidebar', keys: ['↑', '↓'], action: 'The section above or below, opened', not: 'Unless the focus is in the sidebar’s list' },
      { id: 'settings.back', keys: ['Esc'], action: 'Back: on a phone, from a section to the list' },
    ],
  },
  {
    screen: 'layers',
    title: 'Menus, lists and sheets',
    rule: 'While one is open its keys are its own: none reaches the screen behind it. Not with a modifier held (but ⇧Tab), nor while composing; a held Esc closes one layer, a held arrow keeps moving.',
    entries: [
      { id: 'layers.escape', keys: ['Esc'], action: 'Close the topmost one, and put the focus back on what opened it', not: 'While a zoom selection is being dragged (Esc cancels it first)' },
      { id: 'layers.tab', keys: ['Tab', '⇧Tab'], action: 'Move between its controls, staying inside it' },
      { id: 'layers.items', keys: ['↑', '↓'], action: 'Move through a menu or the camera list' },
      { id: 'layers.ends', keys: ['Home', 'End'], action: 'First or last camera in the camera list', not: 'In its filter (they move the caret)' },
      { id: 'layers.choose', keys: ['Enter'], action: 'Choose the item, or open the highlighted camera' },
      { id: 'layers.filter', keys: ['Letters'], action: 'Filter the camera list by name', not: 'With fewer than 8 cameras (no filter)' },
    ],
  },
];

/** Where the person is, for the sheet: the parts of the sheet for this screen, highlighted and first. */
export type KeyPlace = { readonly screen: 'grid' | 'camera' | 'events' | 'settings' | 'other'; readonly overview?: boolean; readonly arranging?: boolean };

/** The sections for where the person is, in the sheet's order: this screen's first. */
export function currentScreens(place: KeyPlace): KeyScreen[] {
  switch (place.screen) {
    case 'grid': return place.arranging ? ['arrange', 'grid'] : place.overview ? ['grid', 'overview'] : ['grid'];
    case 'camera': return ['camera', 'timeline'];
    case 'events': return ['events', 'player'];
    case 'settings': return ['settings'];
    default: return ['anywhere'];
  }
}

/** The sheet's sections: this screen's first, then the rest in the table's order; without events, none of theirs. */
export function sheetSections(place: KeyPlace, events: boolean, sections: readonly KeySection[] = KEY_SECTIONS): { readonly section: KeySection; readonly current: boolean }[] {
  const shown = sections
    .filter((section) => events || !section.events)
    .map((section) => ({ ...section, entries: section.entries.filter((entry) => events || !entry.events) }));
  const current = currentScreens(place);
  const first = current.map((screen) => shown.find((section) => section.screen === screen)).filter((section) => section !== undefined);
  return [
    ...first.map((section) => ({ section, current: true })),
    ...shown.filter((section) => !current.includes(section.screen)).map((section) => ({ section, current: false })),
  ];
}

/** A key as the sheet draws it: ⌘ reads Ctrl off a Mac (⌘ is a Mac's; Ctrl does the same elsewhere). */
export function displayKey(key: string, apple: boolean): string {
  return apple ? key : key.replace('⌘↑', 'Ctrl↑').replace('⌘↓', 'Ctrl↓').replace('⌘ +', 'Ctrl +').replace('⌘ scroll', 'Ctrl scroll').replace('⌘ drag', 'Ctrl drag').replace(/⌘(.)/g, 'Ctrl+$1');
}

// The rules every screen's keys keep ------------------------------------------------------------------------

/** Text fields: a key typed there is the field's. A range slider, a checkbox or a button is not typing. */
const TYPING = 'input:not([type="range"]):not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"]):not([type="reset"]), textarea, select, [contenteditable]:not([contenteditable="false"])';

/** Whether the focus (`target`) is in a text field, where every key is the field's. */
export function typingIn(target: { closest?: (selector: string) => unknown } | null): boolean {
  return target?.closest?.(TYPING) != null;
}

/**
 * Whether a layer is open over the screen (a modal sheet or dialog, a menu, or a popover that says it is one with
 * `data-layer`, such as Arrange's size picker): the screen's single keys wait, and the layer's own handler has every
 * key it wants.
 */
export function layerOpen(root: ParentNode = document): boolean {
  return root.querySelector('[aria-modal="true"], [role="menu"], [data-layer]') !== null;
}

/**
 * Whether an Esc closes a layer (one rule, at every layer's handler): Esc alone, not a held key's repeat, not while
 * composing. A layer still takes the Esc it does not act on, so a held Esc closes one layer, not the one under it too.
 */
export function plainEscape(event: PlainKeyEvent): boolean {
  return plainKey(event, 'Escape');
}

export type PlainKeyEvent = { readonly key: string; readonly ctrlKey: boolean; readonly metaKey: boolean; readonly altKey: boolean; readonly shiftKey: boolean; readonly repeat?: boolean; readonly isComposing?: boolean };

/**
 * Whether a press is `key` alone, as every handler asks: no modifier, not a held key's repeat, not while
 * composing (an IME's Enter commits its text; it is not the field's Enter).
 */
export function plainKey(event: PlainKeyEvent, key: string): boolean {
  return event.key === key && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && !event.repeat && !event.isComposing;
}

/** Whether a press is the sheet's `?`: not typed into a field, not with ⌘ or Ctrl, not a held key's repeat. */
export function sheetKey(event: { readonly key: string; readonly ctrlKey: boolean; readonly metaKey: boolean; readonly repeat?: boolean; readonly isComposing?: boolean }, target: { closest?: (selector: string) => unknown } | null): boolean {
  return event.key === '?' && !event.ctrlKey && !event.metaKey && !event.repeat && !event.isComposing && !typingIn(target);
}

// Full screen (F) ----------------------------------------------------------------------------------------------------

/** Whether this browser can put the page in full screen (an iPhone cannot, but for video). */
export function fullScreenAvailable(doc: Document = document): boolean {
  return doc.fullscreenEnabled === true && typeof doc.documentElement.requestFullscreen === 'function';
}

/** The page in full screen, or out of it. Nothing where the browser has none. */
export function toggleFullScreen(doc: Document = document): void {
  if (!fullScreenAvailable(doc)) return;
  if (doc.fullscreenElement) void doc.exitFullscreen().catch(() => {});
  else void doc.documentElement.requestFullscreen().catch(() => {});
}

// The sheet ------------------------------------------------------------------------------------------------------------

/** Whether the cheat sheet is open: `?`, the button in Settings → This device and the camera's ⋯ menu all write it. */
export const keysSheetOpen = writable(false);

let sheetOpener: HTMLElement | null = null;

/**
 * Opens the sheet from a control, which takes the focus back when it closes. Safari does not focus a button that is
 * clicked, so the focus the sheet finds as it opens is not always the control.
 */
export function openKeysSheet(from: HTMLElement | null): void {
  sheetOpener = from;
  keysSheetOpen.set(true);
}

/** The control that opened the sheet, once (null when a key opened it). */
export function takeKeysSheetOpener(): HTMLElement | null {
  const from = sheetOpener;
  sheetOpener = null;
  return from;
}
