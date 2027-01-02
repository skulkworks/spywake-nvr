import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';
import type { Footage } from '../src/lib/sw/api';
import { rowEntries, rowRuns, rowSaves, saveFrom, saveRow } from '../src/ui/event-row-menu';

const words = (JSON.parse(readFileSync(new URL('../../shared-fixtures/events-words.json', import.meta.url), 'utf8')) as { rowMenu: string[] }).rowMenu;
const S = 1_000_000;
const NOW = 1_800_000_000 * S;
const LIMITS = { export_max_duration_us: 600 * S, export_max_bytes: 1e9, export_max_gaps: 100, playback_max_duration_us: 3_600 * S };
const ability = { skipGaps: true, limits: LIMITS };
const row = { members: [{ id: 'a', start_us: NOW - 100 * S, end_us: NOW - 80 * S }, { id: 'b', start_us: NOW - 60 * S, end_us: NOW - 40 * S }], startUs: NOW - 100 * S, endUs: NOW - 40 * S, active: false };
const camera = { id: 'cam', name: 'Garden', from: { mainUs: NOW - 9_000 * S, mainAbsent: false } };

describe('an event’s right-click menu', () => {
  it('has the apps’ entries in their order, and Share and Send a link… only where they can be', () => {
    expect(rowEntries({ saves: true, shares: true, sends: true }).map((entry) => entry.label)).toEqual(words);
    expect(rowEntries({ saves: false, shares: false })).toEqual([{ id: 'open', label: 'Open' }, { id: 'save', label: 'Save event', disabled: true, group: true }]);
  });

  // 2 January 2027: Open and Save event in the Events list did nothing, as the row was asked for once the menu had closed.
  it('does what was chosen with the row it was drawn for, though the list has let go of it', () => {
    let shown: string | null = 'row';
    const save = vi.fn(), runs = rowRuns(shown, { save });
    shown = null;
    runs.save();
    runs.link();
    expect([shown, save.mock.calls]).toEqual([null, [['row']]]);
  });

  it('saves only what has footage', () => {
    const footage = new Map([['cam', { main: { earliest_us: NOW - 9_000 * S }, sub: null } as unknown as Footage]]);
    expect(rowSaves(row, saveFrom(true, footage, 'cam'), NOW, ability)).toBe(true);
    expect(saveFrom(true, footage, 'other')).toBeNull();
    expect(rowSaves(row, null, NOW, ability)).toBe(false);
    expect(rowSaves(row, { mainUs: NOW - 10 * S, mainAbsent: false }, NOW, ability)).toBe(false);
  });

  it('saves the whole row with 3 s either side, as the player does', async () => {
    const exportHead = vi.fn(async () => ({ status: 200, headers: new Headers() })), save = vi.fn();
    const outcome = await saveRow({ exportHead, origin: 'https://nvr.test' }, row, camera, { nowUs: NOW, timeZone: 'UTC', ability }, null, save);
    expect(exportHead).toHaveBeenCalledWith('cam', { stream: 'main', start_us: NOW - 103 * S, end_us: NOW - 37 * S, gaps: 'skip' });
    expect(outcome.kind).toBe('saving');
    expect(save.mock.calls[0][0]).toMatch(/^https:\/\/nvr\.test\/v0\/cameras\/cam\/export\?/);
  });

  it('offers the rest of one that crosses a change of format', async () => {
    const change = NOW - 70 * S;
    const exportHead = vi.fn(async (_id: string, query: { end_us: number }) => (query.end_us > change
      ? { status: 409, headers: new Headers({ 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(change) }) } : { status: 200, headers: new Headers() }));
    const outcome = await saveRow({ exportHead, origin: '' }, row, camera, { nowUs: NOW, timeZone: 'UTC', ability }, null, vi.fn());
    expect(outcome.next).toEqual({ range: { start_us: change, end_us: NOW - 37 * S }, part: 2 });
  });
});
