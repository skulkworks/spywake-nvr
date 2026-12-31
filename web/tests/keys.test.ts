// The key table (`keys.ts`): equal to the one in docs/keys.md, drawn in the right order by the sheet, and every key in it checked
// against the handler that owns it. Where that handler is pure (the grid's, the camera screen's, the transport's), the
// check is here, run from the table: each key does what its row says, and nothing while typing in a field or with a
// sheet, dialog or menu open. The rest are the browser specs' (`E2E` below names which); a row with neither fails.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';
import { keyAction, type KeyAction, type KeyInput } from '../src/ui/camera-screen';
import { transportKey, transportKeyAllowed, type TransportKey } from '../src/ui/camera-transport';
import {
  arrangeKeyAction, cameraForKey, gridKeyAction, type ArrangeKeyAction, type ArrangeKeyState, type GridKeyAction, type GridKeyState,
} from '../src/ui/grid-screen';
import {
  currentScreens, displayKey, KEY_SECTIONS, layerOpen, plainEscape, plainKey, sheetKey, sheetSections, typingIn, type KeyEntry, type KeyScreen,
} from '../src/ui/keys';
import { JUMP_10S_US, JUMP_1H_US, JUMP_1M_US, JUMP_30S_US } from '../src/ui/timeline/jumps';

const page = readFileSync(fileURLToPath(new URL('../../docs/keys.md', import.meta.url)), 'utf8');
const entries = KEY_SECTIONS.flatMap((section) => section.entries.map((entry) => ({ ...entry, screen: section.screen })));

/** A focus target whose `closest` matches the selectors that contain one of `kinds`. */
const target = (...kinds: string[]) => ({ closest: (selector: string) => (kinds.some((kind) => selector.includes(kind)) ? {} : null) });
const field = target('textarea');
const dialog = target('[role="dialog"]');
const menu = target('[role="menu"]');

type Press = { readonly key: string; readonly shift?: boolean };
const event = (press: Press, extra: Partial<{ ctrlKey: boolean; metaKey: boolean; altKey: boolean; repeat: boolean }> = {}) => ({
  key: press.key, shiftKey: press.shift ?? false, ctrlKey: false, metaKey: false, altKey: false, repeat: false, ...extra,
});

/** The table as docs/keys.md has it: the unit test compares the two. */
function keyTableMarkdown(): string {
  const cell = (text: string) => text.replace(/\|/g, '\\|');
  return KEY_SECTIONS.map((section) => [
    `## ${section.title}`,
    '',
    section.rule,
    '',
    '| Keys | Action | Not when |',
    '| --- | --- | --- |',
    ...section.entries.map((entry) => `| ${cell(entry.keys.join(' '))} | ${cell(entry.action)} | ${cell(entry.not ?? '—')} |`),
  ].join('\n')).join('\n\n');
}

describe('the key table', () => {
  it('is the table in docs/keys.md, word for word', () => {
    const start = page.indexOf('<!-- key table: start -->');
    const end = page.indexOf('<!-- key table: end -->');
    expect(start).toBeGreaterThan(0);
    expect(end).toBeGreaterThan(start);
    expect(page.slice(start, end).replace('<!-- key table: start -->', '').trim()).toBe(keyTableMarkdown());
  });

  it('names each row once, and has a section for every place of the sheet', () => {
    const ids = entries.map((entry) => entry.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const entry of entries) expect(entry.id.startsWith(`${entry.screen}.`), entry.id).toBe(true);
    expect(KEY_SECTIONS.map((section) => section.screen)).toEqual(['anywhere', 'grid', 'arrange', 'overview', 'camera', 'timeline', 'events', 'player', 'settings', 'layers']);
  });

  it.each([
    [{ screen: 'grid' } as const, ['grid']],
    [{ screen: 'grid', overview: true } as const, ['grid', 'overview']],
    [{ screen: 'grid', arranging: true } as const, ['arrange', 'grid']],
    [{ screen: 'grid', overview: true, arranging: true } as const, ['arrange', 'grid']],
    [{ screen: 'camera' } as const, ['camera', 'timeline']],
    [{ screen: 'events' } as const, ['events', 'player']],
    [{ screen: 'settings' } as const, ['settings']],
    [{ screen: 'other' } as const, ['anywhere']],
  ])('puts this screen’s sections first and highlighted: %o', (place, current) => {
    expect(currentScreens(place)).toEqual(current);
    const sheet = sheetSections(place, true);
    expect(sheet.filter((each) => each.current).map((each) => each.section.screen)).toEqual(current);
    expect(sheet.slice(0, current.length).every((each) => each.current)).toBe(true);
    // Every section once, the rest in the table's order.
    expect(sheet.map((each) => each.section.screen).sort()).toEqual(KEY_SECTIONS.map((section) => section.screen).sort());
    const rest = sheet.slice(current.length).map((each) => each.section.screen);
    expect(rest).toEqual(KEY_SECTIONS.map((section) => section.screen).filter((screen) => !current.includes(screen)));
  });

  it('leaves out the events’ keys on a server without events', () => {
    const sheet = sheetSections({ screen: 'grid' }, false);
    expect(sheet.map((each) => each.section.screen)).not.toContain('events');
    expect(sheet.map((each) => each.section.screen)).not.toContain('player');
    const ids = sheet.flatMap((each) => each.section.entries.map((entry) => entry.id));
    expect(ids).not.toContain('grid.events');
    expect(ids).not.toContain('camera.boxes');
    expect(ids).toContain('grid.open');
  });

  it('has the parts of the Mac and iOS app’s sheet, as Settings opens it', () => {
    const { parts, withEvents } = (JSON.parse(readFileSync(new URL('../../shared-fixtures/device-settings.json', import.meta.url), 'utf8')) as {
      keySheet: { parts: string[]; withEvents: string[] } }).keySheet;
    const titles = (events: boolean) => sheetSections({ screen: 'settings' }, events).map((each) => each.section.title);
    expect(titles(true)).toEqual(parts);
    expect(titles(false)).toEqual(parts.filter((part) => !withEvents.includes(part)));
  });

  it('has the keys and the words of the Mac and iOS app’s sheet, but for the rows only one of them has', () => {
    type Shared = { screens: Record<string, string[]>; sections: { screen: string; title: string; entries: { id: string; keys: string[]; words: string; only?: string }[] }[] };
    const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/keys.json', import.meta.url), 'utf8')) as Shared;
    expect(KEY_SECTIONS.map(({ screen, title, entries: rows }) => ({ screen, title, entries: rows.map(({ id, keys, action }) => ({ id, keys, words: action })) })))
      .toEqual(shared.sections.map(({ screen, title, entries: rows }) => ({
        screen, title, entries: rows.filter((row) => row.only !== 'apps').map(({ id, keys, words }) => ({ id, keys, words })) })));
    const places = { grid: { screen: 'grid' }, overview: { screen: 'grid', overview: true }, arranging: { screen: 'grid', arranging: true },
      camera: { screen: 'camera' }, events: { screen: 'events' }, settings: { screen: 'settings' } } as const;
    expect(Object.fromEntries(Object.entries(places).map(([name, place]) => [name, currentScreens(place)]))).toEqual(shared.screens);
  });

  it('writes ⌘ as Ctrl off a Mac', () => {
    expect(displayKey('⌘↑', true)).toBe('⌘↑');
    expect(displayKey('⌘↑', false)).toBe('Ctrl↑');
    expect(displayKey('⌘ + wheel', false)).toBe('Ctrl + wheel');
    expect(displayKey('⌘ scroll', false)).toBe('Ctrl scroll');
    expect(displayKey('⌘ drag', false)).toBe('Ctrl drag');
    expect(displayKey('⇧←', false)).toBe('⇧←');
    expect(displayKey('⌘,', false)).toBe('Ctrl+,');
    expect(displayKey('⌘F', false)).toBe('Ctrl+F');
    expect(displayKey('⌘F', true)).toBe('⌘F');
  });
});

describe('the rules every key keeps', () => {
  it('counts text fields as typing, and sliders, checkboxes and buttons not', () => {
    expect(typingIn(field)).toBe(true);
    expect(typingIn(null)).toBe(false);
    expect(typingIn(target('[role="dialog"]'))).toBe(false);
    // The selector itself leaves range sliders, checkboxes, radios and buttons out.
    let asked = '';
    typingIn({ closest: (selector: string) => { asked = selector; return null; } });
    for (const kind of ['range', 'checkbox', 'radio', 'button', 'submit']) expect(asked).toContain(`:not([type="${kind}"])`);
    expect(asked).toContain('textarea');
    expect(asked).toContain('[contenteditable]');
  });

  it('knows a layer is open from a modal sheet or dialog, a menu, or a popover marked as one (Arrange’s size picker)', () => {
    const root = (found: boolean) => ({ querySelector: (selector: string) => {
      expect(selector).toContain('[aria-modal="true"]');
      expect(selector).toContain('[role="menu"]');
      expect(selector).toContain('[data-layer]');
      return found ? {} : null;
    } }) as unknown as ParentNode;
    expect(layerOpen(root(true))).toBe(true);
    expect(layerOpen(root(false))).toBe(false);
  });

  it('closes a layer with Esc alone: not held down, not with a modifier, not while composing', () => {
    const press = (extra: Partial<{ key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey: boolean; repeat: boolean; isComposing: boolean }> = {}) =>
      ({ key: 'Escape', ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, ...extra });
    expect(plainEscape(press())).toBe(true);
    expect(plainEscape(press({ key: 'Esc' }))).toBe(false);
    for (const extra of [{ repeat: true }, { isComposing: true }, { ctrlKey: true }, { metaKey: true }, { altKey: true }, { shiftKey: true }]) {
      expect(plainEscape(press(extra)), JSON.stringify(extra)).toBe(false);
    }
    // The same for any key a field acts on: Enter alone, not composing (an IME's Enter commits its text).
    expect(plainKey(press({ key: 'Enter' }), 'Enter')).toBe(true);
    expect(plainKey(press({ key: 'Enter', isComposing: true }), 'Enter')).toBe(false);
    expect(plainKey(press({ key: 'Enter', metaKey: true }), 'Enter')).toBe(false);
    expect(plainKey(press({ key: 'Enter', repeat: true }), 'Enter')).toBe(false);
  });

  it('opens the sheet with ? and nothing else, never typed into a field, with ⌘ or Ctrl, or held down', () => {
    const press = (extra: Partial<{ key: string; ctrlKey: boolean; metaKey: boolean; repeat: boolean; isComposing: boolean }> = {}) =>
      ({ key: '?', ctrlKey: false, metaKey: false, ...extra });
    expect(sheetKey(press(), null)).toBe(true);
    expect(sheetKey(press(), dialog)).toBe(true);
    expect(sheetKey(press({ key: '/' }), null)).toBe(false);
    expect(sheetKey(press(), field)).toBe(false);
    expect(sheetKey(press({ ctrlKey: true }), null)).toBe(false);
    expect(sheetKey(press({ metaKey: true }), null)).toBe(false);
    expect(sheetKey(press({ repeat: true }), null)).toBe(false);
    expect(sheetKey(press({ isComposing: true }), null)).toBe(false);
  });
});

// Grid ---------------------------------------------------------------------------------------------------------------

const GRID_STATE: GridKeyState = { signedIn: true, overviewPossible: true, overviewShown: false, hasTiles: true, events: true, layer: false, arranging: false };
type GridCase = { readonly press: Press; readonly state?: Partial<GridKeyState>; readonly does: GridKeyAction };
const GRID: Record<string, readonly GridCase[]> = {
  'grid.open': [{ press: { key: '1' }, does: 'open' }, { press: { key: '0' }, does: 'open' }, { press: { key: '5' }, does: 'open' }],
  'grid.arrange': [{ press: { key: 'a' }, does: 'arrange' }, { press: { key: 'A' }, does: 'arrange' }, { press: { key: 'a' }, state: { hasTiles: false }, does: 'none' }],
  'grid.overview': [{ press: { key: 't' }, does: 'overview' }, { press: { key: 'T' }, does: 'overview' }, { press: { key: 't' }, state: { overviewPossible: false }, does: 'none' }],
  'grid.overview-close': [{ press: { key: 'Escape' }, state: { overviewShown: true }, does: 'overview-close' }, { press: { key: 'Escape' }, does: 'none' }],
  'grid.events': [{ press: { key: 'v' }, does: 'events' }, { press: { key: 'v' }, state: { events: false }, does: 'none' }],
  'grid.play': [{ press: { key: ' ' }, state: { recorded: true }, does: 'play' }, { press: { key: ' ' }, does: 'none' }],
  'grid.step': [
    { press: { key: '[' }, state: { recorded: true }, does: 'previous' },
    { press: { key: ']' }, state: { recorded: true }, does: 'next' },
    { press: { key: ']' }, does: 'none' },
  ],
  'grid.full-screen': [{ press: { key: 'f' }, does: 'full-screen' }],
  'grid.readout': [{ press: { key: 'i' }, does: 'readout' }, { press: { key: 'i' }, state: { hasTiles: false }, does: 'none' }],
  'grid.boxes': [{ press: { key: 'b' }, does: 'boxes' }, { press: { key: 'b' }, state: { hasTiles: false }, does: 'none' }, { press: { key: 'b' }, state: { events: false }, does: 'none' }],
  'grid.fit': [{ press: { key: 'w' }, does: 'pictures' }, { press: { key: 'w' }, state: { hasTiles: false }, does: 'none' }],
};

describe('the grid’s keys, from the table', () => {
  const rows = entries.filter((entry) => entry.screen === 'grid' && GRID[entry.id]);
  it.each(rows.map((entry) => [entry.id, entry] as const))('%s does what its row says, and nothing while typing, with a modifier, held down, with a layer open or signed out', (id) => {
    for (const { press, state, does } of GRID[id]) {
      const at = { ...GRID_STATE, ...state };
      expect(gridKeyAction(event(press), null, at), `${press.key}`).toBe(does);
      if (does === 'none') continue;
      expect(gridKeyAction(event(press), field, at)).toBe('none');
      expect(gridKeyAction(event(press), null, { ...at, layer: true })).toBe('none');
      expect(gridKeyAction(event(press), null, { ...at, signedIn: false })).toBe('none');
      expect(gridKeyAction(event(press), null, { ...at, arranging: true })).toBe('none');
      for (const modifier of ['ctrlKey', 'metaKey', 'altKey'] as const) expect(gridKeyAction(event(press, { [modifier]: true }), null, at)).toBe('none');
      expect(gridKeyAction(event({ ...press, shift: true }), null, at)).toBe('none');
      expect(gridKeyAction(event(press, { repeat: true }), null, at)).toBe('none');
    }
  });

  it('steps with [ ] at a past time, and with [ alone from live while the timeline steps from event to event', () => {
    const does = (key: string, state: Partial<GridKeyState>) => gridKeyAction(event({ key }), null, { ...GRID_STATE, ...state });
    expect([does('[', { recorded: true }), does(']', { recorded: true })]).toEqual(['previous', 'next']);
    expect([does('[', { eventSteps: true }), does(']', { eventSteps: true })]).toEqual(['previous', 'none']);
    expect([does('[', {}), does(']', {})]).toEqual(['none', 'none']);
    expect(gridKeyAction(event({ key: '[' }), field, { ...GRID_STATE, eventSteps: true })).toBe('none');
    expect(does('[', { eventSteps: true, layer: true })).toBe('none');
  });

  it('opens cameras 1 to 10 in the order drawn: 1 the first, 0 the tenth', () => {
    const tiles = Array.from({ length: 12 }, (_, i) => ({ id: `cam-${i + 1}` }));
    expect(cameraForKey('1', tiles)).toBe('cam-1');
    expect(cameraForKey('9', tiles)).toBe('cam-9');
    expect(cameraForKey('0', tiles)).toBe('cam-10');
    expect(cameraForKey('0', tiles.slice(0, 9))).toBeNull();
  });
});

// Arranging the grid ---------------------------------------------------------------------------------------------

const ARRANGE_STATE: ArrangeKeyState = { busy: false, tile: 'cam-1', onGrid: true };
type ArrangeCase = { readonly press: Press & { readonly alt?: boolean }; readonly state?: Partial<ArrangeKeyState>; readonly does: ArrangeKeyAction };
const ARRANGE: Record<string, readonly ArrangeCase[]> = {
  'arrange.focus': [
    ...['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].map((key) => ({ press: { key }, does: 'focus' as const })),
    { press: { key: 'ArrowRight' }, state: { tile: null }, does: 'focus' },
    { press: { key: 'ArrowRight', shift: true }, does: 'none' },
    { press: { key: 'ArrowRight' }, state: { busy: true }, does: 'none' },
  ],
  'arrange.move': [
    { press: { key: 'ArrowLeft', alt: true }, does: 'earlier' },
    { press: { key: 'ArrowUp', alt: true }, does: 'earlier' },
    { press: { key: 'ArrowRight', alt: true }, does: 'later' },
    { press: { key: 'ArrowDown', alt: true }, does: 'later' },
    { press: { key: '[' }, does: 'earlier' },
    { press: { key: ']' }, does: 'later' },
    { press: { key: '[' }, state: { tile: null }, does: 'none' },
    { press: { key: '[', alt: true }, does: 'none' },
    { press: { key: ']' }, state: { busy: true }, does: 'none' },
  ],
  'arrange.size': [
    { press: { key: 's' }, does: 'size' },
    { press: { key: 'S' }, does: 'size' },
    { press: { key: 's' }, state: { tile: null }, does: 'none' },
    { press: { key: 's', alt: true }, does: 'none' },
  ],
  'arrange.done': [
    { press: { key: 'Enter' }, does: 'done' },
    { press: { key: 'Enter' }, state: { onGrid: false }, does: 'none' },
    { press: { key: 'Enter' }, state: { busy: true }, does: 'none' },
  ],
  'arrange.close': [
    { press: { key: 'Escape' }, does: 'back' },
    // A drag or the size picker under way: Esc still steps back (the screen puts the tile back or closes the picker).
    { press: { key: 'Escape' }, state: { busy: true }, does: 'back' },
    { press: { key: 'Escape' }, state: { tile: null, onGrid: false }, does: 'back' },
    { press: { key: 'Escape', shift: true }, does: 'none' },
  ],
};

describe('the keys while arranging, from the table', () => {
  const rows = entries.filter((entry) => entry.screen === 'arrange');
  it.each(rows.map((entry) => [entry.id] as const))('%s does what its row says, and nothing while typing, with ⌘ or Ctrl, or held down', (id) => {
    expect(ARRANGE[id], id).toBeDefined();
    for (const { press, state, does } of ARRANGE[id]) {
      const at = { ...ARRANGE_STATE, ...state };
      const plain = event(press, { altKey: press.alt ?? false });
      expect(arrangeKeyAction(plain, null, at), `${press.key} ${JSON.stringify({ alt: press.alt, shift: press.shift, ...state })}`).toBe(does);
      if (does === 'none') continue;
      expect(arrangeKeyAction(plain, field, at)).toBe('none');
      for (const modifier of ['ctrlKey', 'metaKey'] as const) expect(arrangeKeyAction({ ...plain, [modifier]: true }, null, at)).toBe('none');
      expect(arrangeKeyAction({ ...plain, repeat: true }, null, at)).toBe('none');
      expect(arrangeKeyAction({ ...plain, isComposing: true }, null, at)).toBe('none');
    }
  });

  it('leaves the grid’s keys to Arrange: none of them acts while arranging', () => {
    for (const key of ['1', 't', 'T', 'Escape', 'i', 'v', 'f', 'a']) {
      expect(gridKeyAction(event({ key }), null, { ...GRID_STATE, overviewShown: true, arranging: true }), key).toBe('none');
    }
  });
});

// Camera view and its timeline ---------------------------------------------------------------------------------------

const CAMERA_INPUT: KeyInput = { key: '', repeat: false, signedIn: true, inDialog: false, allowed: true, panelUp: false };
type CameraCase =
  | { readonly press: Press; readonly input?: Partial<KeyInput>; readonly does: KeyAction }
  | { readonly press: Press; readonly panelUp?: boolean; readonly transport: TransportKey | null; readonly onTrack?: true };

const offset = (deltaUs: number): TransportKey => ({ kind: 'jump', jump: { kind: 'offset', deltaUs } });
const CAMERA: Record<string, readonly CameraCase[]> = {
  'camera.panel': [{ press: { key: 't' }, does: 'panel' }, { press: { key: 'T' }, does: 'panel' }],
  'camera.escape': [
    { press: { key: 'Escape' }, does: 'back' },
    // One step at a time: the timeline, then the events, then back.
    { press: { key: 'Escape' }, input: { panelUp: true }, does: 'close-panel' },
    { press: { key: 'Escape' }, input: { panelUp: true, eventsUp: true }, does: 'close-panel' },
    { press: { key: 'Escape' }, input: { eventsUp: true }, does: 'close-events' },
    { press: { key: 'Escape' }, input: { panelUp: true, zoomed: true, talkOpen: true }, does: 'close-talk' },
    { press: { key: 'Escape' }, input: { eventsUp: true, zoomed: true }, does: 'reset-zoom' },
    { press: { key: 'Escape' }, input: { panelUp: true, zoomed: true }, does: 'reset-zoom' },
    { press: { key: 'Escape' }, input: { panelUp: true, zoomed: true, selecting: true }, does: 'cancel-selection' },
    { press: { key: 'Escape' }, input: { zoomed: true, areaOn: true, enhanced: true }, does: 'end-enhance' },
    { press: { key: 'Escape' }, input: { zoomed: true, areaOn: true }, does: 'end-area-search' },
  ],
  'camera.switch': [
    { press: { key: '1' }, does: 'number' },
    { press: { key: '0' }, does: 'number' },
    // With the timeline up 0 is the timeline's, whatever has the focus: never the tenth camera.
    { press: { key: '0' }, input: { panelUp: true }, does: 'activity' },
    { press: { key: '0' }, input: { panelUp: true, onSlider: true }, does: 'activity' },
    { press: { key: '1' }, input: { panelUp: true, onSlider: true }, does: 'number' },
    // The transport has the keys first: with the timeline up, 0 is its 1 h; with it down, the camera's.
    { press: { key: '0' }, panelUp: true, transport: { kind: 'zoom', direction: 0 } },
    { press: { key: '0' }, panelUp: false, transport: null },
    { press: { key: '1' }, panelUp: true, transport: null },
  ],
  'camera.cameras': [{ press: { key: 'c' }, does: 'cameras' }],
  'camera.events-panel': [{ press: { key: 'v' }, does: 'events' }, { press: { key: 'V' }, does: 'events' }],
  'camera.performance': [{ press: { key: 'i' }, does: 'performance' }, { press: { key: 'I' }, does: 'performance' }],
  'camera.sound': [{ press: { key: 'm' }, does: 'sound' }, { press: { key: 'M' }, does: 'sound' }],
  'camera.talk': [{ press: { key: 'h' }, input: { talkOpen: true }, does: 'talk' }, { press: { key: 'H' }, input: { talkOpen: true }, does: 'talk' }, { press: { key: 'h' }, does: 'activity' }],
  'camera.events': [
    { press: { key: 'ArrowDown' }, input: { hasList: true }, does: 'event-older' },
    { press: { key: 'ArrowUp' }, input: { hasList: true }, does: 'event-newer' },
    { press: { key: 'ArrowUp' }, input: { hasList: false }, does: 'activity' },
    { press: { key: 'ArrowUp' }, input: { hasList: true, onSlider: true }, does: 'activity' },
  ],
  'camera.zoom': [
    { press: { key: 'ArrowUp' }, input: { zoomHand: true }, does: 'zoom-in' },
    { press: { key: 'ArrowDown' }, input: { zoomHand: true }, does: 'zoom-out' },
    // It repeats while held.
    { press: { key: 'ArrowUp' }, input: { zoomHand: true, repeat: true }, does: 'zoom-in' },
  ],
  'camera.snapshot': [{ press: { key: 's' }, transport: { kind: 'snapshot' } }],
  'camera.compare': [{ press: { key: 'o' }, does: 'compare' }, { press: { key: 'O' }, does: 'compare' }],
  'camera.save': [{ press: { key: 'e' }, transport: { kind: 'save' } }],
  'camera.full-screen': [{ press: { key: 'f' }, does: 'full-screen' }, { press: { key: 'F' }, does: 'full-screen' }],
  'camera.boxes': [{ press: { key: 'b' }, does: 'boxes' }],
  'camera.fit': [{ press: { key: 'w' }, does: 'fit' }, { press: { key: 'W' }, does: 'fit' }],
  'timeline.play': [{ press: { key: ' ' }, does: 'play' }, { press: { key: ' ' }, input: { onControl: true }, does: 'activity' }],
  'timeline.ten': [{ press: { key: 'ArrowLeft' }, transport: offset(-JUMP_10S_US) }, { press: { key: 'ArrowRight' }, transport: offset(JUMP_10S_US) }],
  'timeline.minute': [{ press: { key: 'ArrowLeft', shift: true }, transport: offset(-JUMP_1M_US) }, { press: { key: 'ArrowRight', shift: true }, transport: offset(JUMP_1M_US) }],
  'timeline.hour': [{ press: { key: 'PageUp' }, transport: offset(-JUMP_1H_US) }, { press: { key: 'PageDown' }, transport: offset(JUMP_1H_US) }],
  'timeline.day': [
    { press: { key: 'PageUp', shift: true }, transport: { kind: 'jump', jump: { kind: 'days', days: -1 } } },
    { press: { key: 'PageDown', shift: true }, transport: { kind: 'jump', jump: { kind: 'days', days: 1 } } },
  ],
  'timeline.back': [{ press: { key: 'r' }, transport: offset(-JUMP_30S_US) }],
  'timeline.event': [{ press: { key: '[' }, transport: { kind: 'event', direction: -1 } }, { press: { key: ']' }, transport: { kind: 'event', direction: 1 } }],
  'timeline.step': [{ press: { key: ',' }, does: 'step-backward' }, { press: { key: '.' }, does: 'step-forward' }],
  'timeline.speed': [
    { press: { key: 'j' }, transport: { kind: 'speed', direction: -1 } },
    { press: { key: 'k' }, transport: { kind: 'speed', direction: 0 } },
    { press: { key: 'l' }, transport: { kind: 'speed', direction: 1 } },
  ],
  'timeline.zoom': [
    { press: { key: '-' }, panelUp: true, transport: { kind: 'zoom', direction: -1 } },
    { press: { key: '=' }, panelUp: true, transport: { kind: 'zoom', direction: 1 } },
    { press: { key: '+', shift: true }, panelUp: true, transport: { kind: 'zoom', direction: 1 } },
    { press: { key: '=', shift: true }, panelUp: true, transport: { kind: 'zoom', direction: 1 } },
    { press: { key: '-' }, panelUp: false, transport: null },
    { press: { key: '=' }, panelUp: false, transport: null },
  ],
  'timeline.zoom-reset': [{ press: { key: '0' }, panelUp: true, transport: { kind: 'zoom', direction: 0 } }],
  'timeline.live': [{ press: { key: 'g' }, transport: { kind: 'live' } }],
};

/**
 * Rows whose handler is not pure: the tests that check them, by file (under `tests/`) and title. The check below reads
 * each file and fails on a title it does not hold, so a renamed or removed test cannot leave a row unchecked.
 */
type TestRef = { readonly file: string; readonly title: string };
const E2E: Record<string, readonly TestRef[]> = {
  'grid.part': [
    { file: 'tile-select.test.ts', title: 'selects that part of the picture, and its click opens nothing' },
    { file: 'tile-wheel.test.ts', title: 'opens its camera zoomed in on the point under the pointer, once a scroll' },
  ],
  'grid.tile': [
    { file: 'e2e/grid.spec.ts', title: 'a click, Enter or Space on a tile, and the keys 1 and 0, open the right camera; a key with a modifier does nothing' },
  ],
  'anywhere.sheet': [
    { file: 'e2e/keys.spec.ts', title: '? opens and closes the sheet on every screen, that screen’s sections first and highlighted; Esc closes it and the focus goes back' },
    { file: 'e2e/keys.spec.ts', title: 'with the sheet open no key reaches the screen behind it, and typing in a field no key acts' },
  ],
  'anywhere.close': [
    { file: 'e2e/keys.spec.ts', title: '? opens and closes the sheet on every screen, that screen’s sections first and highlighted; Esc closes it and the focus goes back' },
    { file: 'e2e/keys.spec.ts', title: 'the sheet opened over the camera list owns the focus: Tab stays in it, Close works, and the list has the focus back' },
    { file: 'e2e/keys.spec.ts', title: 'the session ending with the sheet open closes it, and the signed-out dialog alone has the keys' },
  ],
  'anywhere.settings': [
    { file: 'e2e/keys.spec.ts', title: 'Settings’ keys: ⌘, from anywhere, also while typing, and not signed out; ⌘F its search; Esc on a phone’s section page' },
    { file: 'e2e/keys.spec.ts', title: '⌘, waits while the camera list, a dock menu or the sheet is open, and works on the screen alone' },
    { file: 'e2e/keys.spec.ts', title: 'the Arrange size picker is a layer: ⌘, waits while it is open, and a modified, held or composing arrow moves no cell' },
  ],
  'settings.search': [
    { file: 'e2e/keys.spec.ts', title: 'Settings’ keys: ⌘, from anywhere, also while typing, and not signed out; ⌘F its search; Esc on a phone’s section page' },
    { file: 'e2e/settings.spec.ts', title: 'search finds rows of the sections this person may see and opens the page at the row' },
  ],
  'settings.search-keys': [
    { file: 'e2e/settings.spec.ts', title: 'search finds rows of the sections this person may see and opens the page at the row' },
  ],
  'settings.sidebar': [
    { file: 'e2e/settings.spec.ts', title: 'the sidebar: This server’s sections in order with the camera count, then This device; each section at its address; the keys' },
    { file: 'e2e/keys.spec.ts', title: 'a held Esc over the sheet above a dock menu closes the sheet alone; a modified arrow moves nothing in the menu or the Settings sidebar' },
  ],
  'settings.back': [
    { file: 'e2e/keys.spec.ts', title: 'Settings’ keys: ⌘, from anywhere, also while typing, and not signed out; ⌘F its search; Esc on a phone’s section page' },
  ],
  'overview.span': [
    { file: 'e2e/keys.spec.ts', title: 'the all-cameras timeline’s keys: the span slider’s arrows, Home and End, and Enter on a camera’s name' },
  ],
  'overview.seek': [
    { file: 'e2e/overview.spec.ts', title: 'the time track keys seek the grid and return to live' },
  ],
  'overview.step': [
    { file: 'e2e/grid-steps.spec.ts', title: 'the buttons and [ ] go from event to event across the cameras, from live to the oldest and back to live' },
    { file: 'e2e/grid-steps.spec.ts', title: 'without events the buttons and [ ] go between recordings' },
  ],
  'overview.open': [
    { file: 'e2e/keys.spec.ts', title: 'the all-cameras timeline’s keys: the span slider’s arrows, Home and End, and Enter on a camera’s name' },
  ],
  'camera.part': [
    { file: 'e2e/camera-zoom.spec.ts', title: 'a drag zooms so the selection fills the picture at the camera’s proportions, and the box over the object moves and scales with it' },
  ],
  'camera.pan': [
    { file: 'e2e/camera-zoom.spec.ts', title: '⌘ or Ctrl with the wheel zooms around the pointer; the wheel moves a zoomed picture and leaves the whole picture alone' },
  ],
  'camera.pointer-zoom': [
    { file: 'e2e/camera-zoom.spec.ts', title: '⌘ or Ctrl with the wheel zooms around the pointer; the wheel moves a zoomed picture and leaves the whole picture alone' },
  ],
  'timeline.track': [
    { file: 'e2e/keys.spec.ts', title: 'the camera’s keys this package adds: − = 0 the timeline’s zoom, 0 and − with it down, [ ], F, and the track as a slider' },
    { file: 'e2e/events-browser.spec.ts', title: 'in the player the timeline is no keyboard slider, and ↑ ↓ with the focus in the player still step the rows' },
  ],
  'events.search': [
    { file: 'events-search.test.ts', title: '/ and ⌘F go to the search field, and / typed in a field is a letter' },
  ],
  'events.search-keys': [
    { file: 'events-search.test.ts', title: 'in the field Return searches, Esc clears and then leaves, and ↑ ↓ go through the results' },
  ],
  'events.step': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
    { file: 'e2e/events-browser.spec.ts', title: 'in the player the timeline is no keyboard slider, and ↑ ↓ with the focus in the player still step the rows' },
  ],
  'events.open': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
  ],
  'events.classes': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
    { file: 'e2e/events-browser.spec.ts', title: 'X and the other Events keys do nothing while the Cameras menu is open' },
  ],
  'events.motion': [
    { file: 'e2e/plain-motion.spec.ts', title: 'changing /viewing.plain_motion changes the Events rows, the Motion chip, the tab count and the track ticks at once' },
  ],
  'events.day': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
  ],
  'events.cameras': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
  ],
  'events.clear': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
    { file: 'e2e/events-browser.spec.ts', title: 'X and the other Events keys do nothing while the Cameras menu is open' },
  ],
  'events.escape': [
    { file: 'e2e/events-browser.spec.ts', title: 'keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera' },
  ],
  'player.play': [
    { file: 'e2e/events-browser.spec.ts', title: 'in the player only Space and , . reach the picture: the transport’s keys are the browser’s' },
  ],
  'player.step': [
    { file: 'e2e/events-browser.spec.ts', title: 'in the player only Space and , . reach the picture: the transport’s keys are the browser’s' },
  ],
  'player.fit': [
    { file: 'e2e/camera-fill.spec.ts', title: 'the choice is one for this device: W and the menu, live, recorded and in the Events player, and a reload keeps it' },
  ],
  'player.boxes': [
    { file: 'e2e/events-browser.spec.ts', title: 'B and the player’s other keys do nothing while the Cameras filter is open' },
  ],
  'layers.escape': [
    { file: 'e2e/keys.spec.ts', title: 'with the sheet open no key reaches the screen behind it, and typing in a field no key acts' },
    { file: 'e2e/keys.spec.ts', title: 'a held Esc over the sheet above a dock menu closes the sheet alone; a modified arrow moves nothing in the menu or the Settings sidebar' },
    { file: 'e2e/camera-switcher.spec.ts', title: 'typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes' },
    { file: 'e2e/camera-transport.spec.ts', title: 'an open menu takes the keys: none reaches the camera’s shortcuts, from inside it or not, and Esc gives the focus back to its control' },
    { file: 'e2e/camera-zoom.spec.ts', title: 'Esc with a selection being dragged and a dock menu open: the selection goes first, the menu stays; the next Esc closes the menu' },
  ],
  'layers.tab': [
    { file: 'e2e/keys.spec.ts', title: '? opens and closes the sheet on every screen, that screen’s sections first and highlighted; Esc closes it and the focus goes back' },
    { file: 'e2e/keys.spec.ts', title: 'the sheet opened over the camera list owns the focus: Tab stays in it, Close works, and the list has the focus back' },
    { file: 'e2e/camera-transport.spec.ts', title: 'an open menu keeps the focus: Tab and Shift+Tab go round its buttons, a focus moved outside comes back, and Enter acts in it, never on Play behind it' },
    { file: 'e2e/camera-switcher.spec.ts', title: 'focus moves to the list when the focused filter goes, and the screen behind the open list is inert' },
  ],
  'layers.items': [
    { file: 'e2e/camera-switcher.spec.ts', title: 'typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes' },
    { file: 'e2e/camera-transport.spec.ts', title: 'an open menu keeps the focus: Tab and Shift+Tab go round its buttons, a focus moved outside comes back, and Enter acts in it, never on Play behind it' },
    { file: 'e2e/keys.spec.ts', title: 'a held Esc over the sheet above a dock menu closes the sheet alone; a modified arrow moves nothing in the menu or the Settings sidebar' },
    { file: 'e2e/events-browser.spec.ts', title: '↑ and ↓ move through the Cameras checklist’s rows, in the menu and in the phone sheet, as in every menu' },
  ],
  'layers.ends': [
    { file: 'e2e/camera-switcher.spec.ts', title: 'typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes' },
  ],
  'layers.choose': [
    { file: 'e2e/camera-switcher.spec.ts', title: 'typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes' },
    { file: 'e2e/camera-transport.spec.ts', title: 'an open menu keeps the focus: Tab and Shift+Tab go round its buttons, a focus moved outside comes back, and Enter acts in it, never on Play behind it' },
  ],
  'layers.filter': [
    { file: 'e2e/camera-switcher.spec.ts', title: 'typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes' },
  ],
  'timeline.no-snap': [{ file: 'timeline-track-gestures.test.ts', title: '$pointer, $dx px, Alt $alt: $want' }],
};

describe('the camera view’s keys, from the table', () => {
  const rows = entries.filter((entry) => (entry.screen === 'camera' || entry.screen === 'timeline') && CAMERA[entry.id]);
  it.each(rows.map((entry) => [entry.id] as const))('%s does what its row says, and nothing while typing or in a dialog or a menu', (id) => {
    for (const each of CAMERA[id]) {
      if ('does' in each) {
        const input = { ...CAMERA_INPUT, ...each.input, key: each.press.key };
        expect(keyAction(input), `${each.press.key} ${JSON.stringify(each.input ?? {})}`).toBe(each.does);
        if (each.does === 'activity' || each.does === 'none') continue;
        // In a dialog (the camera list, the Boxes menu, this sheet) nothing at all.
        expect(keyAction({ ...input, inDialog: true })).toBe('none');
        // Typing in a field: at most the overlay comes back.
        expect(['none', 'activity']).toContain(keyAction({ ...input, allowed: false, typing: true }));
        if (!input.zoomHand) expect(keyAction({ ...input, repeat: true })).toBe('none');
      } else {
        expect(transportKey(each.press.key, each.press.shift ?? false, each.panelUp ?? true), `${each.press.key}`).toEqual(each.transport);
        if (each.transport === null) continue;
        const press = event(each.press);
        expect(transportKeyAllowed(press, null)).toBe(true);
        expect(transportKeyAllowed(press, field)).toBe(false);
        expect(transportKeyAllowed(press, dialog)).toBe(false);
        expect(transportKeyAllowed(press, menu)).toBe(false);
        expect(transportKeyAllowed({ ...press, repeat: true }, null)).toBe(false);
        for (const modifier of ['ctrlKey', 'metaKey', 'altKey'] as const) expect(transportKeyAllowed({ ...press, [modifier]: true }, null)).toBe(false);
      }
    }
  });

  it('takes Shift only where the table shows it (⇧← ⇧→ ⇧PgUp ⇧PgDn) and with = or +', () => {
    for (const key of ['r', 'g', 'j', 'k', 'l', 's', 'e', '[', ']', '-', '0']) {
      expect(transportKeyAllowed(event({ key, shift: true }), null), key).toBe(false);
      expect(transportKey(key, true), key).toBeNull();
    }
    for (const key of ['ArrowLeft', 'ArrowRight', 'PageUp', 'PageDown', '=', '+']) expect(transportKeyAllowed(event({ key, shift: true }), null), key).toBe(true);
  });
});

/**
 * The titles of the tests a test file's source declares and can run: `test('…'`, `it('…'`,
 * `test.only`, and `it.each(…)('…'`, read from its syntax tree, so a comment holds none. Never one marked skip, fixme
 * or todo, one inside a describe marked so, nor one whose body or describe skips it outright (`test.skip()` with no
 * condition); a skip that depends on the run (`test.skip(browserName !== 'chromium', …)`) leaves it runnable.
 */
function runnableTitles(source: string): Set<string> {
  const file = ts.createSourceFile('spec.ts', source, ts.ScriptTarget.Latest, false, ts.ScriptKind.TS);
  const found = new Set<string>();
  /** The names of a call's callee, `test.describe.skip` as test, describe, skip; `it.each(…)(…)` as it, each. */
  const names = (callee: ts.Expression): string[] => {
    if (ts.isIdentifier(callee)) return [callee.text];
    if (ts.isPropertyAccessExpression(callee)) return [...names(callee.expression), callee.name.text];
    if (ts.isCallExpression(callee)) return names(callee.expression);
    return [];
  };
  const title = (call: ts.CallExpression) => {
    const first = call.arguments[0];
    return first && (ts.isStringLiteral(first) || ts.isNoSubstitutionTemplateLiteral(first)) ? first.text : null;
  };
  const OFF = ['skip', 'fixme', 'todo'];
  /** A `test.skip()` or `test.fixme()` that skips whatever holds it, whatever the run: no condition, or `true`. */
  const skipsOutright = (statement: ts.Statement) => {
    if (!ts.isExpressionStatement(statement) || !ts.isCallExpression(statement.expression)) return false;
    const call = statement.expression;
    const [base, mark, ...rest] = names(call.expression);
    if ((base !== 'test' && base !== 'it') || !OFF.includes(mark) || rest.length) return false;
    return call.arguments.length === 0 || call.arguments[0].kind === ts.SyntaxKind.TrueKeyword;
  };
  /** The statements of a declaration's callback (its last argument), if it has a block. */
  const body = (call: ts.CallExpression): readonly ts.Statement[] => {
    const callback = call.arguments[call.arguments.length - 1];
    if (callback && (ts.isArrowFunction(callback) || ts.isFunctionExpression(callback)) && ts.isBlock(callback.body)) return callback.body.statements;
    return [];
  };
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node)) {
      const [base, ...marks] = names(node.expression);
      const named = title(node);
      const isTest = base === 'test' || base === 'it' || base === 'describe';
      if (isTest && named !== null) {
        // Marked off, or skipped outright from inside: nothing in it runs.
        if (marks.some((mark) => OFF.includes(mark)) || body(node).some(skipsOutright)) return;
        const describes = base === 'describe' || marks.includes('describe');
        if (!describes && marks.every((mark) => mark === 'only' || mark === 'each')) found.add(named);
      }
    }
    ts.forEachChild(node, visit);
  };
  // A file that skips itself outright at its top level runs nothing.
  if (file.statements.some(skipsOutright)) return found;
  visit(file);
  return found;
}
const titles = new Map<string, Set<string>>();
const sourceOf = (file: string) => readFileSync(fileURLToPath(new URL(file, import.meta.url)), 'utf8');
function testTitles(file: string): Set<string> {
  let found = titles.get(file);
  if (!found) {
    found = runnableTitles(sourceOf(file));
    titles.set(file, found);
  }
  return found;
}

describe('every row of the table is checked', () => {
  it.each(entries.map((entry) => [entry.id, entry] as const))('%s', (id, entry: KeyEntry & { screen: KeyScreen }) => {
    const unit = GRID[id] ?? ARRANGE[id] ?? CAMERA[id];
    const named = E2E[id] ?? [];
    expect(unit !== undefined || named.length > 0, `${id} (${entry.screen}) has no test`).toBe(true);
    for (const { file, title } of named) expect(testTitles(file).has(title), `${id}: no test "${title}" in ${file}`).toBe(true);
  });

  it('fails on a title no test file holds', () => {
    expect(testTitles('e2e/keys.spec.ts').has('a test that was never written')).toBe(false);
    expect(testTitles('e2e/keys.spec.ts').has(KEYS_SPEC_FIRST)).toBe(true);
  });

  it('fails on a named test that cannot run: skipped, fixme, commented out, or in a skipped describe', () => {
    const source = sourceOf('e2e/keys.spec.ts');
    const declared = `  test('${KEYS_SPEC_FIRST}'`;
    expect(source).toContain(declared);
    expect(runnableTitles(source).has(KEYS_SPEC_FIRST)).toBe(true);
    const disabled = {
      'test.skip': source.replace(declared, `  test.skip('${KEYS_SPEC_FIRST}'`),
      'test.fixme': source.replace(declared, `  test.fixme('${KEYS_SPEC_FIRST}'`),
      // The title kept only in a comment, its declaration renamed.
      'a line comment': source.replace(declared, `  // test('${KEYS_SPEC_FIRST}', async () => {});\n  test('renamed'`),
      'a block comment': source.replace(declared, `  /* test('${KEYS_SPEC_FIRST}', async () => {}); */\n  test('renamed'`),
      'a skipped describe': source.replace("test.describe('Keys and the cheat sheet'", "test.describe.skip('Keys and the cheat sheet'"),
      'a fixme describe': source.replace("test.describe('Keys and the cheat sheet'", "test.describe.fixme('Keys and the cheat sheet'"),
      'test.skip() in its body': source.replace(`${declared}, async ({ context, page }) => {`, `${declared}, async ({ context, page }) => {\n    test.skip();`),
      'test.skip() in its describe': source.replace("test.describe.configure({ mode: 'serial' });", "test.describe.configure({ mode: 'serial' });\n  test.skip();"),
    };
    for (const [how, changed] of Object.entries(disabled)) {
      expect(changed, how).not.toBe(source);
      expect(runnableTitles(changed).has(KEYS_SPEC_FIRST), how).toBe(false);
    }
    // A skip that depends on the run (the browser, a switch) leaves the test runnable.
    const conditional = source.replace(`${declared}, async ({ context, page }) => {`, `${declared}, async ({ context, page, browserName }) => {\n    test.skip(browserName !== 'chromium', 'Chrome only');`);
    expect(conditional).not.toBe(source);
    expect(runnableTitles(conditional).has(KEYS_SPEC_FIRST)).toBe(true);
  });
});

const KEYS_SPEC_FIRST = '? opens and closes the sheet on every screen, that screen’s sections first and highlighted; Esc closes it and the focus goes back';
