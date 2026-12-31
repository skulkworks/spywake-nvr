import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { holdWords } from '../src/ui/boxes';
import { DEVICE_DEFAULTS } from '../src/ui/device-settings';
import { parseGrid } from '../src/ui/grid-setting';
import { gridSummary, holdHelp } from '../src/ui/settings/device-page';
import { DEVICE_ROWS, LAYOUT_KEPT } from '../src/ui/settings/device-rows';
import { SECTIONS } from '../src/ui/settings/sections';

// The names, help and defaults this device's settings have in both clients: the Mac and iOS app's tests read the same file.
type Row = { id: keyof typeof DEVICE_ROWS; title: string; help: string; default: unknown };
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/device-settings.json', import.meta.url), 'utf8')) as {
  boxesMenu: { entries: string[]; choices: Record<string, string[]>; help: Record<string, string>; keys: Record<string, string>; notes: { kept: string; admin: string } };
  hold: { neededUs: number | null; capUs: number; settings: string; menu: string }[]; groups: { title: string; rows: Row[] }[]; layouts: { stored: string | null; words: string }[]; cameras: Record<string, string>;
};
const rows = shared.groups.flatMap((group) => group.rows);

describe('This device, the same in every client', () => {
  it('has the shared rows, in order, with the shared names and help', () => {
    expect(Object.keys(DEVICE_ROWS)).toEqual(rows.map((row) => row.id));
    for (const row of rows) {
      expect(DEVICE_ROWS[row.id].title).toBe(row.title);
      if (row.id === 'grid-layout') expect(`${LAYOUT_KEPT}: ${gridSummary(null, new Map())}`).toBe(row.help);
      else expect(DEVICE_ROWS[row.id].help).toBe(row.help);
    }
  });

  it('says how long live is held here once it was measured', () => {
    for (const { neededUs, capUs, settings, menu } of shared.hold) {
      const needed = neededUs === null ? null : Math.min(neededUs, capUs);
      expect(holdHelp(needed)).toBe(DEVICE_ROWS['live-picture'].help.replace('about 0.2 s', settings));
      expect(holdWords(needed)).toBe(`Live is held ${menu} so boxes sit on the picture`);
    }
  });

  it('offers every one of them to the search, in the page’s order', () => {
    const device = SECTIONS.find((section) => section.id === 'device')!;
    expect(device.rows.map((row) => row.id)).toEqual([...rows.map((row) => row.id), 'sign-out']);
    for (const row of rows) expect(device.rows.find((each) => each.id === row.id)?.title).toBe(row.title);
  });

  /** The rows the page draws only where the server has something, read from the page itself. */
  it('searches a row the page can hide only where the page has it', () => {
    const page = readFileSync(new URL('../src/ui/settings/DevicePage.svelte', import.meta.url), 'utf8');
    const conditions: Record<string, string> = { analysis: 'analysis.v1' };
    const open: (string | undefined)[] = [];
    const needs = new Map<string, string | undefined>();
    for (const [, condition, end, row, toggled] of page.slice(page.indexOf('<SectionPage')).matchAll(/\{#if ([^}]+)\}|(\{\/if\})|<SettingsRow id="([^"]+)"|@render toggle\('([^']+)'/g)) {
      if (condition !== undefined) open.push(conditions[condition]);
      else if (end) open.pop();
      else needs.set(row ?? toggled, open.find((each) => each !== undefined));
    }
    const device = SECTIONS.find((section) => section.id === 'device')!;
    expect([...needs.keys()].sort()).toEqual(device.rows.map((row) => row.id).sort());
    expect([...needs.values()].filter((need) => need !== undefined)).toHaveLength(5);
    for (const row of device.rows) expect([row.id, row.capability]).toEqual([row.id, needs.get(row.id)]);
  });

  it('starts a new device with the shared defaults', () => {
    const { boxesPeople, boxesVehicles, boxesAnimals, boxesOther, ...now } = DEVICE_DEFAULTS;
    const classes = [boxesPeople && 'People', boxesVehicles && 'Vehicles', boxesAnimals && 'Animals', boxesOther && 'Other'].filter(Boolean);
    expect({
      'tile-activity': now.tileActivity, 'grid-picture': parseGrid(null).pictures, 'grid-layout': parseGrid(null).layout, readout: false,
      'camera-picture': now.cameraFit, 'live-picture': now.liveHold, 'show-boxes': now.boxes, 'box-classes': classes,
      'snapshot-boxes': now.snapshotBoxes, 'show-camera-text': now.showCameraText, 'snapshot-camera-text': now.snapshotCameraText,
      'keyboard-shortcuts': null,
    }).toEqual(Object.fromEntries(rows.map((row) => [row.id, row.default])));
  });

  it('describes a grid layout in the shared words', () => {
    const names = new Map(Object.entries(shared.cameras));
    for (const { stored, words } of shared.layouts) expect(gridSummary(parseGrid(stored).layout, names)).toBe(words);
  });
});

// The Mac's Boxes was a menu of submenus, and the web's button had nothing to say it opens one (2026-12-26). Both are one
// panel now; the apps' `DeviceSettingsTests` holds the same words.
describe('the Boxes panel, the same in every client', () => {
  const source = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
  const { entries, choices, help, keys, notes } = shared.boxesMenu;

  it('has the shared entries, choices, keys, help and notes, in order', () => {
    const svelte = source('../src/ui/BoxesMenu.svelte');
    const lists = Object.fromEntries([...svelte.matchAll(/const (classes|still) = \[([\s\S]*?)\] as const/g)]
      .map(([, name, items]) => [name, [...items.matchAll(/label: '([^']+)'/g)].map((match) => match[1])]));
    const markup = svelte.slice(svelte.indexOf('data-boxes-menu\n'), svelte.indexOf('<style>'));
    const found: string[] = [];
    for (const [, words, list, label] of markup.matchAll(/(?:<legend>|<span class="title">|<span>|<kbd>)([^<{]+)(?=<)|\{#each (classes|still) as|label: '([^']+)'/g)) {
      found.push(...(list ? lists[list] : [(words ?? label).trim()]));
    }
    // This page comes from its own server, never an older one: `olderServer` is for the apps.
    expect(found).toEqual(entries.flatMap((entry) => [entry, keys[entry] ?? [], choices[entry] ?? []].flat()));
    expect(holdWords(0)).toBe(help['Boxes exact']);
    expect(markup).toContain(`<span class="hint">${help['Picture soonest']}</span>`);
    const said = markup.replace(/<[^>]*>/g, '').replace(/\s+/g, ' ');
    expect(said).toContain(notes.kept);
    expect(said).toContain(notes.admin);
  });

  it('opens from a button with a chevron, which stays when the bar gives up its words', () => {
    for (const [file, button] of [['CameraTools', 'data-boxes-button'], ['Frame', 'data-grid-boxes']] as const) {
      const svelte = source(`../src/ui/${file}.svelte`);
      const from = svelte.indexOf(button);
      expect(svelte.slice(from, svelte.indexOf('</button>', from))).toContain('<svg class="opens"');
      expect(svelte).not.toMatch(/\.opens[^{}]*\{[^}]*display: none/);
    }
  });
});
