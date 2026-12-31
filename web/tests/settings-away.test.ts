// Watching from away on the settings page: the words of every state and problem, the devices still to come home, the
// test's answers, search only where it is offered, and an offer beside a new device's code that comes once.
import { describe, expect, it } from 'vitest';
import type { PeerDevice } from '../src/lib/sw/api';
import { AWAY_HELP, AWAY_OFFERED, AWAY_RESET_HELP, awayDevices, awayStatus, awayTestLine, takeAwayOffer } from '../src/ui/settings/away';
import { searchSettings, visibleSections } from '../src/ui/settings/sections';

const device = (name: string, set_up: boolean): PeerDevice => ({ id: name, name, set_up });

describe('watching from away', () => {
  it.each([
    [{ state: 'off' }, 'quiet', 'Off'],
    [{ state: 'off', problem: 'another_server' }, 'slow', 'Turned itself off'],
    [{ state: 'starting' }, 'slow', 'Starting…'],
    [{ state: 'ready' }, 'good', 'Ready'],
    [{ state: 'unreachable', problem: 'relay' }, 'bad', 'Can’t reach the relay'],
    [{ state: 'unreachable', problem: 'name_service' }, 'bad', 'Our service didn’t answer'],
    [{ state: 'unreachable', problem: 'pass' }, 'bad', 'The relay turned this server away'],
    [{ state: 'unreachable' }, 'bad', 'Not working'],
    [{ state: 'something new' as 'ready' }, 'bad', 'Not working'],
  ] as const)('says how %o stands', (access, tone, label) => {
    const status = awayStatus(access);
    expect(status).toMatchObject({ tone, label });
    // Whatever is wrong with our side, home goes on, and the page says so.
    if (tone === 'bad') expect(status.help).toContain('Watching at home still works.');
  });

  it('names the devices that have to come home once', () => {
    const four = [device('Phone', true), device('MacBook', true), device('Mac mini', true), device('Kitchen iPad', false)];
    expect(awayDevices(four)).toBe('3 of 4 devices are set up. Open Spywake at home once on Kitchen iPad.');
    expect(awayDevices(four.slice(0, 3))).toBe('All 3 devices are set up.');
    expect(awayDevices([device('Phone', true)])).toBe('Your device is set up.');
    expect(awayDevices([device('Phone', false)])).toBe('0 of 1 device is set up. Open Spywake at home once on Phone.');
    expect(awayDevices(['A', 'B', 'C'].map((name) => device(name, false)))).toBe('0 of 3 devices are set up. Open Spywake at home once on A, B and C.');
    expect(awayDevices(['A', 'B', 'C', 'D', 'E'].map((name) => device(name, false)))).toContain('on A, B, C and 2 others.');
    expect(awayDevices([])).toBe('No phone or Mac app is signed in to this server yet.');
  });

  it('says what a test found', () => {
    expect(awayTestLine('ok')).toEqual({ tone: 'info', text: 'Works. The server reached itself through the relay.' });
    const bad = (['relay', 'name_service', 'no_answer'] as const).map(awayTestLine);
    expect(bad.every((line) => line.tone === 'bad')).toBe(true);
    expect(new Set(bad.map((line) => line.text)).size).toBe(3);
  });

  it('uses no word an owner would have to look up', () => {
    const problems = ['relay', 'name_service', 'pass', undefined] as const;
    const said = [AWAY_HELP, AWAY_RESET_HELP, ...problems.map((problem) => JSON.stringify(awayStatus({ state: 'unreachable', problem }))),
      ...(['ok', 'relay', 'name_service', 'no_answer'] as const).map((result) => awayTestLine(result).text)].join(' ');
    expect(said).not.toMatch(/tunnel|iroh|peer|\bNAT\b|endpoint/i);
  });

  it('is found by search only where it is offered', () => {
    const found = (capabilities: string[]) => searchSettings('watch away', visibleSections('admin'), capabilities).map((hit) => hit.row?.id);
    expect(found(['connection.peer.v1'])).not.toContain('watch-away');
    expect(found(['connection.peer.v1', AWAY_OFFERED])).toContain('watch-away');
  });

  it('is offered beside a new device’s code once for each server', () => {
    const kept = new Map<string, string>();
    const storage = () => ({ getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => { kept.set(key, value); } }) as unknown as Storage;
    expect([takeAwayOffer(storage, 'a'), takeAwayOffer(storage, 'a'), takeAwayOffer(storage, 'b')]).toEqual([true, false, true]);
    expect(takeAwayOffer(() => { throw new Error('no storage'); }, 'a')).toBe(false);
  });
});
