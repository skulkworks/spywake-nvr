import { describe, expect, it } from 'vitest';
import type { CameraState, Footage, Health, StreamState } from '../src/lib/sw/api';
import {
  FILTER_FROM, canSwitch, clipHasShortMainWithSub, filterRows, followPin, footageCovers, recordedStreamAt, handOver, highlightAfter, keptHighlight, liveDeniedFor, neighbour, showsFilter, SWIPE_MAX_MS,
  SWIPE_MIN_PX, SwipeWatch, switcherRows, switchTarget, takeHandover, type RowsInput,
} from '../src/ui/camera-switcher';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { GRID_AREA_PADDING, gridOrder } from '../src/ui/camera-screen';
import { arrange } from '../src/ui/grid-screen';
import { parseLayout } from '../src/ui/grid';
import { parseRoute } from '../src/ui/router';
import { cameraLists } from '../src/ui/camera-list';
import type { CatalogCamera } from '../src/ui/cameras';

const S = 1_000_000;
const NOW_MS = Date.UTC(2026, 11, 16, 12, 0, 0);
const NOW_US = NOW_MS * 1000;

function health(state: StreamState, sinceMs = NOW_MS - 60_000): Health {
  const stream = {
    state, since_us: sinceMs * 1000, last_picture_us: null, reconnects: 0, current_video: [], probe: { width: 1920, height: 1080 },
  } as unknown as Health['streams']['main'];
  return { capabilities: [], streams: { main: stream, sub: { ...stream } } } as unknown as Health;
}

const cam = (id: string, name: string, state: CameraState = 'active'): CatalogCamera =>
  ({ id, name, enabled: state !== 'disabled', state });

describe('whether there is another camera to switch to', () => {
  const lists = (grid: string[], hidden: string[] = [], disabled: string[] = []) => ({ grid, hidden, disabled });
  it.each([
    ['one camera, on screen', lists(['a']), false],
    ['none', lists([]), false],
    ['two in the grid', lists(['a', 'b']), true],
    ['one, and one Hidden', lists(['a'], ['b']), true],
    ['the camera on screen is the Hidden one, alone', lists([], ['a']), false],
    // A Disabled camera is in no list to switch to.
    ['one, and one Disabled', lists(['a'], [], ['b']), false],
    // From a Disabled camera's page the one camera there is can be opened.
    ['on a Disabled camera, one in the grid', lists(['b'], [], ['a']), true],
  ] as const)('%s: %s', (_, given, expected) => {
    expect(canSwitch({ grid: [...given.grid], hidden: [...given.hidden], disabled: [...given.disabled] }, 'a')).toBe(expected);
  });
});

describe('the switcher’s order is the grid’s', () => {
  const cameras = ['a', 'b', 'c', 'd'].map((id) => cam(id, id));

  it('follows the order the grid last drew when it drew the same cameras', () => {
    expect(gridOrder(cameras, null, 1440, 900, ['d', 'b', 'a', 'c'])).toEqual(['d', 'b', 'a', 'c']);
  });

  it('follows the order the grid would draw in this window otherwise, with the saved layout', () => {
    // c is 2 × 2 and drawn top left, before a and b.
    const saved = parseLayout(JSON.stringify({ v: 1, cols: 3, order: ['a', 'b', 'c', 'd'], spans: { c: [2, 2] } }))!;
    const expected = arrange(['a', 'b', 'c', 'd'], saved, 1440 - 2 * GRID_AREA_PADDING, 900 - 2 * GRID_AREA_PADDING).tiles.map((tile) => tile.id);
    expect(gridOrder(cameras, saved, 1440, 900, null)).toEqual(expected);
    expect(expected[0]).toBe('c');
    // A drawn order of other cameras (one added since) is not used.
    expect(gridOrder(cameras, saved, 1440, 900, ['a', 'b', 'c'])).toEqual(expected);
  });

  it('leaves Hidden and Disabled cameras out', () => {
    const order = gridOrder([...cameras, cam('quiet', 'quiet', 'hidden'), cam('off', 'off', 'disabled')], null, 1440, 900, null);
    expect(order).not.toContain('quiet');
    expect(order).not.toContain('off');
  });
});

describe('the switcher’s rows', () => {
  const cameras = [cam('a', 'Porch'), cam('b', 'Driveway'), cam('c', 'Barn', 'hidden'), cam('d', 'Old shed', 'disabled'), cam('e', 'Gate', 'hidden')];
  const base = (over: Partial<RowsInput> = {}): RowsInput => ({
    lists: cameraLists(cameras, ['b', 'a']),
    cameras,
    current: 'a',
    health: new Map([['a', health('live')], ['b', health('offline')]]),
    now: NOW_MS,
    timeZone: 'UTC',
    activity: new Map(),
    liveDenied: new Set(),
    ...over,
  });

  it('follows a camera hidden while the list is open: its group and the number labels change, and the highlight stays on the camera it was on', () => {
    const before = switcherRows(base());
    // Highlighted: Barn, the first Hidden camera.
    const at = before.findIndex((row) => row.id === 'c');
    // Driveway hidden meanwhile: Porch is now the grid's only camera, key 1, and Driveway is under the Hidden heading.
    const changed = cameras.map((camera) => (camera.id === 'b' ? { ...camera, state: 'hidden' as const } : camera));
    const after = switcherRows(base({ lists: cameraLists(changed, ['b', 'a']), cameras: changed }));
    expect(after.map((row) => [row.id, row.key, row.group])).toEqual([
      ['a', '1', 'grid'], ['b', null, 'hidden'], ['c', null, 'hidden'], ['e', null, 'hidden'],
    ]);
    expect(after[keptHighlight(before, at, after)].id).toBe('c');
  });

  it('keeps the highlight at its place when its camera leaves the list, and on the last row when the list got shorter', () => {
    const rows = (...ids: string[]) => ids.map((id) => ({ id }));
    expect(keptHighlight(rows('a', 'b', 'c'), 1, rows('a', 'c'))).toBe(1);
    expect(keptHighlight(rows('a', 'b', 'c'), 2, rows('a', 'b'))).toBe(1);
    expect(keptHighlight(rows('a', 'b'), 0, rows('b', 'a'))).toBe(1);
    expect(keptHighlight(rows('a'), 0, [])).toBe(-1);
    expect(keptHighlight([], -1, rows('a'))).toBe(0);
  });

  it('lists the grid’s cameras in its order with their number keys, then the Hidden ones without, the one on screen marked, a Disabled one left out', () => {
    const rows = switcherRows(base());
    expect(rows.map((row) => [row.id, row.name, row.key, row.current, row.group])).toEqual([
      ['b', 'Driveway', '1', false, 'grid'], ['a', 'Porch', '2', true, 'grid'], ['c', 'Barn', null, false, 'hidden'], ['e', 'Gate', null, false, 'hidden'],
    ]);
  });

  it('says a Hidden camera is hidden from the grid', () => {
    const row = switcherRows(base({ health: new Map([['c', health('live')]]) })).find((each) => each.id === 'c');
    expect(row?.spoken).toBe('Barn, Live, hidden from the grid');
  });

  it('gives only the first ten of the grid a number key, 0 for the tenth', () => {
    const ids = Array.from({ length: 12 }, (_, i) => `c${i}`);
    const many = ids.map((id) => cam(id, id));
    const rows = switcherRows(base({ lists: cameraLists(many, ids), cameras: many, current: 'c0', health: new Map() }));
    expect(rows.map((row) => row.key)).toEqual(['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', null, null]);
  });

  it('says each camera’s state as its grid tile does', () => {
    const rows = switcherRows(base({ health: new Map([['a', health('live')], ['b', health('offline')], ['c', health('live')], ['e', health('live')]]) }));
    expect(rows.map((row) => [row.id, row.words, row.tone])).toEqual([['b', 'Offline', 'bad'], ['a', 'Live', 'live'], ['c', 'Live', 'live'], ['e', 'Live', 'live']]);
    const connecting = switcherRows(base({ health: new Map([['a', health('connecting', NOW_MS - 1_000)]]) }));
    expect(connecting.find((row) => row.id === 'a')).toMatchObject({ words: 'Connecting', tone: 'slow', pulse: true });
  });

  it('says "Recordings only" for a camera this person may play back but not watch live', () => {
    const rows = switcherRows(base({ liveDenied: new Set(['b']) }));
    expect(rows.find((row) => row.id === 'b')).toMatchObject({ words: 'Recordings only', tone: 'recorded' });
  });

  it('says nothing of the state while signed out', () => {
    const rows = switcherRows(base({ health: null }));
    expect(rows.map((row) => row.words)).toEqual(['', '', '', '']);
  });

  it('carries the class of an event going on, and says it', () => {
    const rows = switcherRows(base({ activity: new Map([['b', { cls: 'person', label: 'Person' }]]) }));
    expect(rows[0].activity).toEqual({ cls: 'person', label: 'Person' });
    expect(rows[0].spoken).toBe('Driveway, Offline. Offline for 1m, since 11:59, Person event now');
    expect(rows[1].activity).toBeNull();
    expect(rows[1].spoken).toBe('Porch, Live, on screen');
  });

  it('knows which cameras are recordings only from the session’s grants', () => {
    const grants = [
      { camera_id: 'a', live: true, playback: true }, { camera_id: 'b', live: false, playback: true }, { camera_id: 'c', live: true, playback: false },
    ];
    expect([...liveDeniedFor({ role: 'viewer', grants })]).toEqual(['b']);
    expect([...liveDeniedFor({ role: 'admin', grants })]).toEqual([]);
    expect([...liveDeniedFor(null)]).toEqual([]);
  });
});

describe('filtering the list', () => {
  const cameras = [cam('1', 'Front door'), cam('2', 'Back garden'), cam('3', 'Garage'), cam('4', 'Café terrace', 'hidden'), cam('5', 'Front gate', 'hidden')];
  const rows = switcherRows({
    lists: cameraLists(cameras, ['1', '2', '3']),
    cameras,
    current: '1', health: new Map(), now: NOW_MS, timeZone: 'UTC', activity: new Map(), liveDenied: new Set(),
  });
  const names = (text: string) => filterRows(rows, text).map((row) => row.name);

  it('keeps every row for no words', () => {
    expect(names('')).toEqual(['Front door', 'Back garden', 'Garage', 'Café terrace', 'Front gate']);
    expect(names('   ')).toHaveLength(5);
  });

  it('keeps the rows whose name holds every word typed, in any case and without accents, in the list’s order, over both groups', () => {
    expect(names('front')).toEqual(['Front door', 'Front gate']);
    expect(names('GAR')).toEqual(['Back garden', 'Garage']);
    expect(names('cafe')).toEqual(['Café terrace']);
    expect(names('gate fr')).toEqual(['Front gate']);
    expect(names('zebra')).toEqual([]);
  });

  it('shows the filter field only for a long list', () => {
    expect(showsFilter(FILTER_FROM - 1)).toBe(false);
    expect(showsFilter(FILTER_FROM)).toBe(true);
  });
});

describe('the list’s keys', () => {
  it('moves the highlight with the arrows, Home and End, and stops at the ends', () => {
    expect(highlightAfter('ArrowDown', 0, 4)).toBe(1);
    expect(highlightAfter('ArrowDown', 3, 4)).toBe(3);
    expect(highlightAfter('ArrowUp', 1, 4)).toBe(0);
    expect(highlightAfter('ArrowUp', 0, 4)).toBe(0);
    expect(highlightAfter('Home', 2, 4)).toBe(0);
    expect(highlightAfter('End', 0, 4)).toBe(3);
    expect(highlightAfter('Enter', 2, 4)).toBeNull();
    expect(highlightAfter('ArrowDown', -1, 0)).toBe(-1);
  });
});

describe('previous and next camera', () => {
  const order = ['a', 'b', 'c'];
  it('steps through the grid’s order and round from the last to the first', () => {
    expect(neighbour(order, 'a', 1)).toBe('b');
    expect(neighbour(order, 'c', 1)).toBe('a');
    expect(neighbour(order, 'a', -1)).toBe('c');
    expect(neighbour(order, 'b', -1)).toBe('a');
  });
  it('goes nowhere with one camera, or from a camera not in the order', () => {
    expect(neighbour(['a'], 'a', 1)).toBeNull();
    expect(neighbour(order, 'x', 1)).toBeNull();
  });
});

describe('the mode carried across a switch', () => {
  const entry = (footage: Footage) => ({ kind: 'entry', footage } as const);
  const kept = (earliestS: number, lastEndS: number | null, recording: boolean) => entry({
    main: { earliest_us: NOW_US - earliestS * S, last_end_us: lastEndS === null ? null : NOW_US - lastEndS * S, recording_since_us: recording ? NOW_US - earliestS * S : null, rewrites: 0 },
  });
  const at = NOW_US - 600 * S;

  it('knows whether a camera’s footage reaches a time, from its footage entry', () => {
    expect(footageCovers(kept(3600, null, true), at, NOW_US)).toBe(true);
    expect(footageCovers(kept(300, null, true), at, NOW_US)).toBe(false);
    expect(footageCovers(kept(3600, 900, false), at, NOW_US)).toBe(false);
    expect(footageCovers(kept(3600, 300, false), at, NOW_US)).toBe(true);
    expect(footageCovers({ kind: 'none' }, at, NOW_US)).toBe(false);
    // A server that does not say: the time is tried, and the screen says what it finds there.
    expect(footageCovers({ kind: 'unknown' }, at, NOW_US)).toBe(true);
    // Sub alone counts.
    expect(footageCovers(entry({ main: null, sub: { earliest_us: at - S, recording_since_us: at - S, rewrites: 0 } }), at, NOW_US)).toBe(true);
  });

  it('plays a time back from the stream that has it: main when main does, else sub', () => {
    const run = (earliestS: number, recording: boolean) => ({ earliest_us: NOW_US - earliestS * S, last_end_us: null, recording_since_us: recording ? NOW_US - earliestS * S : null, rewrites: 0 });
    expect(recordedStreamAt(entry({ main: run(3600, true), sub: run(3600, true) }), at, NOW_US)).toBe('main');
    expect(recordedStreamAt(entry({ main: null, sub: run(3600, true) }), at, NOW_US)).toBe('sub');
    // Main began after that time; sub has it.
    expect(recordedStreamAt(entry({ main: run(300, true), sub: run(3600, true) }), at, NOW_US)).toBe('sub');
    // Neither, nothing recorded, or a server that does not say: main, as before.
    expect(recordedStreamAt(entry({ main: run(300, true), sub: run(300, true) }), at, NOW_US)).toBe('main');
    expect(recordedStreamAt({ kind: 'none' }, at, NOW_US)).toBe('main');
    expect(recordedStreamAt({ kind: 'unknown' }, at, NOW_US)).toBe('main');
  });

  it('goes by the footage known while the timeline has never been opened: SD for a clip whose HD is gone', () => {
    const never = prepareCoverageHistory({ items: [], footage: null, endedRuns: [], nowUs: 0, loadedDays: new Set(), timeZone: 'UTC' });
    const run = (earliestS: number) => ({ earliest_us: NOW_US - earliestS * S, last_end_us: null, recording_since_us: NOW_US - earliestS * S, rewrites: 0 });
    expect(recordedStreamAt(entry({ main: run(300), sub: run(3600) }), at, NOW_US, never)).toBe('sub');
    expect(recordedStreamAt(entry({ main: run(3600), sub: run(3600) }), at, NOW_US, never)).toBe('main');
  });

  it('picks SD up front from loaded coverage for late main, no main, or a lone key before the start, and stays main when sub or coverage is missing', () => {
    const dayStart = Math.floor(NOW_US / (86_400 * S)) * 86_400 * S;
    const evStart = dayStart + 3_600 * S;
    const dayKey = new Date(dayStart / 1000).toISOString().slice(0, 10);
    const history = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [
          // Lone keyframe 2 min before evStart, nothing during evStart, then main resumes later.
          { start_us: evStart - 120 * S, end_us: evStart - 119 * S, recorded_us: S },
          { start_us: evStart + 240 * S, end_us: evStart + 241 * S, recorded_us: S },
          // Late main start 5 s into a second event at evStart + 600 s.
          { start_us: evStart + 605 * S, end_us: evStart + 630 * S, recorded_us: 25 * S },
        ] },
        { stream: 'sub', runs: [
          { start_us: evStart, end_us: evStart + 20 * S, recorded_us: 20 * S },
          { start_us: evStart + 600 * S, end_us: evStart + 630 * S, recorded_us: 30 * S },
        ] },
      ],
      footage: null,
      endedRuns: [],
      nowUs: NOW_US,
      loadedDays: new Set([dayKey]),
      timeZone: 'UTC',
    });
    const bracketed = entry({
      main: { earliest_us: evStart - 120 * S, last_end_us: evStart + 630 * S, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: evStart, last_end_us: evStart + 630 * S, recording_since_us: null, rewrites: 0 },
    });
    // Lone keyframe before start / no main at start with sub covering: sub.
    expect(recordedStreamAt(bracketed, evStart + 5 * S, NOW_US, history)).toBe('sub');
    // Main starting late (5 s after clip start) with sub covering: sub.
    expect(recordedStreamAt(bracketed, evStart + 600 * S, NOW_US, history)).toBe('sub');
    // Sub missing at the start (gap in both streams): stays main.
    expect(recordedStreamAt(bracketed, evStart - 60 * S, NOW_US, history)).toBe('main');
    // Coverage not loaded yet while footage entry spans the time: stays main.
    expect(recordedStreamAt(bracketed, evStart + 5 * S, NOW_US)).toBe('main');
  });

  it('uses loaded coverage when it classifies a sub hole beyond main’s last run, and falls back to footage only while loading', () => {
    const dayStart = Math.floor(NOW_US / (86_400 * S)) * 86_400 * S;
    const prevDayStart = dayStart - 86_400 * S;
    const evStart = dayStart + 3_600 * S;
    const dayKey = new Date(dayStart / 1000).toISOString().slice(0, 10);
    const history = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [{ start_us: evStart, end_us: evStart + 60 * S, recorded_us: 60 * S }] },
        { stream: 'sub', runs: [
          { start_us: evStart, end_us: evStart + 120 * S, recorded_us: 120 * S },
          { start_us: evStart + 300 * S, end_us: evStart + 360 * S, recorded_us: 60 * S },
        ] },
      ],
      footage: null,
      endedRuns: [],
      nowUs: NOW_US,
      loadedDays: new Set([dayKey]),
      timeZone: 'UTC',
    });
    const footage = entry({
      main: { earliest_us: prevDayStart, last_end_us: evStart + 60 * S, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: prevDayStart, last_end_us: evStart + 360 * S, recording_since_us: null, rewrites: 0 },
    });
    // Past main's last run and inside a known hole between sub runs: must not choose sub just because sub's footage brackets it.
    expect(recordedStreamAt(footage, evStart + 200 * S, NOW_US, history)).toBe('main');
    // Still loading the previous day: footage entry decides (only sub's footage reaches prevDayStart + 60 s).
    const subOnlyFootage = entry({
      main: { earliest_us: evStart, last_end_us: evStart + 60 * S, recording_since_us: null, rewrites: 0 },
      sub: { earliest_us: prevDayStart, last_end_us: evStart + 360 * S, recording_since_us: null, rewrites: 0 },
    });
    const loadingHistory = prepareCoverageHistory({
      items: [],
      footage: subOnlyFootage.kind === 'entry' ? subOnlyFootage.footage : null,
      endedRuns: [],
      nowUs: NOW_US,
      loadedDays: new Set([dayKey]),
      timeZone: 'UTC',
    });
    expect(recordedStreamAt(subOnlyFootage, prevDayStart + 60 * S, NOW_US, loadingHistory)).toBe('sub');
  });

  it('detects a short real main end with a sub run covering the start, ignoring window-cut ends, live ends, and sub gaps', () => {
    const dayStart = Math.floor(NOW_US / (86_400 * S)) * 86_400 * S;
    const prevDayStart = dayStart - 86_400 * S;
    const prevDayKey = new Date(prevDayStart / 1000).toISOString().slice(0, 10);
    const todayKey = new Date(dayStart / 1000).toISOString().slice(0, 10);
    const clipStart = dayStart + 3_600 * S;
    // Real main end 400 ms after clipStart, with a sub run containing clipStart: true.
    const realEnd = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [{ start_us: clipStart - 2 * S, end_us: clipStart + 400_000, recorded_us: 2.4 * S }] },
        { stream: 'sub', runs: [{ start_us: clipStart - 10 * S, end_us: clipStart + 30 * S, recorded_us: 40 * S }] },
      ],
      footage: null, endedRuns: [], nowUs: NOW_US, loadedDays: new Set([todayKey]), timeZone: 'UTC',
    });
    expect(clipHasShortMainWithSub(realEnd, clipStart, NOW_US, S)).toBe(true);
    // Main end >= 1 s after clipStart: false.
    expect(clipHasShortMainWithSub(realEnd, clipStart - 600_000, NOW_US, S)).toBe(false);
    // Unloaded day: false.
    expect(clipHasShortMainWithSub(realEnd, prevDayStart + 3_600 * S, NOW_US, S)).toBe(false);
    // Main run clipped at midnight because the next day is not loaded: false.
    const nearMidnight = dayStart - 400_000;
    const midnightCut = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [{ start_us: nearMidnight - 10 * S, end_us: dayStart + 60 * S, recorded_us: 70 * S }] },
        { stream: 'sub', runs: [{ start_us: nearMidnight - 10 * S, end_us: dayStart + 60 * S, recorded_us: 70 * S }] },
      ],
      footage: null, endedRuns: [], nowUs: NOW_US, loadedDays: new Set([prevDayKey]), timeZone: 'UTC',
    });
    expect(clipHasShortMainWithSub(midnightCut, nearMidnight, NOW_US, S)).toBe(false);
    // Main run still recording up to nowUs: false.
    const liveEndStart = NOW_US - 400_000;
    const liveRun = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [{ start_us: liveEndStart - 10 * S, end_us: NOW_US, recorded_us: 10.4 * S }] },
        { stream: 'sub', runs: [{ start_us: liveEndStart - 10 * S, end_us: NOW_US, recorded_us: 10.4 * S }] },
      ],
      footage: null, endedRuns: [], nowUs: NOW_US, loadedDays: new Set([todayKey]), timeZone: 'UTC',
    });
    expect(clipHasShortMainWithSub(liveRun, liveEndStart, NOW_US, S)).toBe(false);
    // Sub spans clipStart in earliest..latest but has a gap at clipStart (no sub run covers clipStart): false.
    const subGap = prepareCoverageHistory({
      items: [
        { stream: 'main', runs: [{ start_us: clipStart - 2 * S, end_us: clipStart + 400_000, recorded_us: 2.4 * S }] },
        { stream: 'sub', runs: [
          { start_us: clipStart - 60 * S, end_us: clipStart - 10 * S, recorded_us: 50 * S },
          { start_us: clipStart + 10 * S, end_us: clipStart + 60 * S, recorded_us: 50 * S },
        ] },
      ],
      footage: null, endedRuns: [], nowUs: NOW_US, loadedDays: new Set([todayKey]), timeZone: 'UTC',
    });
    expect(clipHasShortMainWithSub(subGap, clipStart, NOW_US, S)).toBe(false);
  });

  it('live stays live, with the panel as it was, and nothing of this camera’s event', () => {
    expect(switchTarget('b', { panelUp: false, eventsUp: false, recorded: null }, kept(3600, null, true), NOW_US)).toEqual({ address: '/camera/b', at: null });
    expect(switchTarget('b', { panelUp: true, eventsUp: false, recorded: null }, kept(3600, null, true), NOW_US)).toEqual({ address: '/camera/b?panel=1', at: null });
  });

  it('away from live opens the same time where the other camera has footage there, playing or paused as it was', () => {
    const target = switchTarget('b', { panelUp: true, eventsUp: false, recorded: { timeUs: at, playing: true } }, kept(3600, null, true), NOW_US);
    expect(target).toEqual({ address: `/camera/b?t=${at}&panel=1`, at: { timeUs: at, playing: true } });
    const route = parseRoute(target!.address);
    expect(route).toMatchObject({ screen: 'camera', id: 'b', query: { t: at, panel: true } });
  });

  it('away from live opens live where the other camera has no footage at that time', () => {
    expect(switchTarget('b', { panelUp: true, eventsUp: false, recorded: { timeUs: at, playing: false } }, kept(300, null, true), NOW_US))
      .toEqual({ address: '/camera/b?panel=1', at: null });
    expect(switchTarget('b', { panelUp: false, eventsUp: false, recorded: { timeUs: at, playing: true } }, { kind: 'none' }, NOW_US))
      .toEqual({ address: '/camera/b', at: null });
  });

  it('keeps the timeline and the events each as they were', () => {
    const go = (panelUp: boolean, eventsUp: boolean) => switchTarget('b', { panelUp, eventsUp, recorded: null }, kept(3600, null, true), NOW_US)!.address;
    expect([go(false, true), go(true, true), go(true, false)]).toEqual(['/camera/b?events=1', '/camera/b?panel=1&events=1', '/camera/b?panel=1']);
  });

  it('takes no address that is not a camera’s', () => {
    expect(switchTarget('../x', { panelUp: false, eventsUp: false, recorded: null }, { kind: 'none' }, NOW_US)).toBeNull();
  });

  it('hands whether it was playing to the next screen once, for that camera and time only', () => {
    handOver('b', at, true);
    expect(takeHandover('c', at)).toBe(false);
    handOver('b', at, true);
    expect(takeHandover('b', at + 1)).toBe(false);
    handOver('b', at, true);
    expect(takeHandover('b', at)).toBe(true);
    expect(takeHandover('b', at)).toBe(false);
  });
});

describe('a sideways swipe on the picture', () => {
  const finger = (id: number, x: number, y: number, t: number) => ({ id, x, y, t });

  it('to the left is the next camera, to the right the previous one', () => {
    const swipe = new SwipeWatch();
    swipe.down(finger(1, 300, 200, 0));
    expect(swipe.up(finger(1, 300 - SWIPE_MIN_PX - 10, 210, 200))).toBe(1);
    swipe.down(finger(2, 100, 200, 1000));
    expect(swipe.up(finger(2, 100 + SWIPE_MIN_PX + 10, 190, 1200))).toBe(-1);
  });

  it('is none when too short, too steep, too slow, with a second finger, or cancelled', () => {
    const swipe = new SwipeWatch();
    swipe.down(finger(1, 300, 200, 0));
    expect(swipe.up(finger(1, 300 - SWIPE_MIN_PX + 1, 200, 100))).toBeNull();
    swipe.down(finger(1, 300, 200, 0));
    expect(swipe.up(finger(1, 200, 120, 100))).toBeNull();
    swipe.down(finger(1, 300, 200, 0));
    expect(swipe.up(finger(1, 100, 200, SWIPE_MAX_MS + 1))).toBeNull();
    swipe.down(finger(1, 300, 200, 0));
    swipe.down(finger(2, 400, 200, 10));
    expect(swipe.up(finger(1, 100, 200, 100))).toBeNull();
    expect(swipe.up(finger(2, 600, 200, 120))).toBeNull();
    swipe.down(finger(3, 300, 200, 0));
    swipe.cancel(3);
    expect(swipe.up(finger(3, 100, 200, 100))).toBeNull();
  });

  it('is none when another finger touches anywhere on the page while it is down', () => {
    const swipe = new SwipeWatch();
    swipe.down(finger(1, 300, 200, 0));
    swipe.touched(1);
    swipe.touched(7);
    expect(swipe.up(finger(1, 100, 200, 100))).toBeNull();
    // A touch with no swipe under way changes nothing for the next one.
    swipe.touched(8);
    swipe.down(finger(2, 300, 200, 1000));
    swipe.touched(2);
    expect(swipe.up(finger(2, 100, 200, 1100))).toBe(1);
  });

  it('a press it was not given (a zoomed picture, a control) is no swipe', () => {
    const swipe = new SwipeWatch();
    expect(swipe.up(finger(4, 100, 200, 100))).toBeNull();
  });
});

describe('a time in the address, kept while the picture is where it put it', () => {
  const T = 1_000 * S;
  const at = (over: Partial<{ kind: string; seekUs: number | null; pictureUs: number | null; live: boolean }>) =>
    ({ kind: 'seeking', seekUs: T, pictureUs: null, live: false, ...over });

  it('is kept while the seek to it is pending, and notes the picture it lands on', () => {
    expect(followPin({ timeUs: T, landed: undefined }, at({}))).toEqual({ timeUs: T, landed: undefined });
    expect(followPin({ timeUs: T, landed: undefined }, at({ kind: 'paused', seekUs: null, pictureUs: T - 20 }))).toEqual({ timeUs: T, landed: T - 20 });
    // A gap or before the oldest footage there: kept, with no picture.
    expect(followPin({ timeUs: T, landed: undefined }, at({ kind: 'gap', seekUs: null }))).toEqual({ timeUs: T, landed: null });
    expect(followPin({ timeUs: T, landed: T - 20 }, at({ kind: 'paused', seekUs: null, pictureUs: T - 20 }))).toEqual({ timeUs: T, landed: T - 20 });
  });

  it('goes once the person plays, seeks elsewhere, steps or goes live', () => {
    const landed = { timeUs: T, landed: T - 20 };
    expect(followPin(landed, at({ kind: 'playing', seekUs: null, pictureUs: T + 40 }))).toBeNull();
    expect(followPin(landed, at({ kind: 'following', seekUs: null, pictureUs: T + 40 }))).toBeNull();
    expect(followPin(landed, at({ kind: 'seeking', seekUs: T + 5 * S }))).toBeNull();
    expect(followPin(landed, at({ kind: 'paused', seekUs: null, pictureUs: T + 40 }))).toBeNull();
    expect(followPin(landed, at({ kind: 'live', seekUs: null, live: true }))).toBeNull();
    expect(followPin({ timeUs: T, landed: undefined }, at({ kind: 'playing', seekUs: null }))).toBeNull();
  });
});

describe('a seek to the time in the address keeps it', () => {
  const T = 1_000 * S + 17;

  it('learns afresh where the picture lands after a seek to the pinned time, so the screen\'s own recovery keeps it', () => {
    const landed = { timeUs: T, landed: T - 20_000 };
    // Signed out: paused with no picture, then the screen seeks the pinned time again.
    const again = followPin(landed, { kind: 'seeking', seekUs: T, pictureUs: T - 20_000, live: false });
    expect(again).toEqual({ timeUs: T, landed: undefined });
    // It lands on another picture there (a new lane, another stream): still the time asked for.
    const after = followPin(again!, { kind: 'paused', seekUs: null, pictureUs: T - 40_000, live: false });
    expect(after).toEqual({ timeUs: T, landed: T - 40_000 });
  });
});

describe('the screen\'s own seek keeps the time in the address', () => {
  const T = 1_000 * S + 17;

  it('a seek marked as the screen\'s own, to the picture on screen, keeps t as it is and learns afresh where it lands', () => {
    const landed = { timeUs: T, landed: T - 20_000 };
    const seeking = followPin(landed, { kind: 'seeking', seekUs: T - 20_000, pictureUs: T - 20_000, live: false }, T - 20_000);
    expect(seeking).toEqual({ timeUs: T, landed: undefined });
    expect(followPin(seeking!, { kind: 'paused', seekUs: null, pictureUs: T - 20_000, live: false })).toEqual({ timeUs: T, landed: T - 20_000 });
  });

  it('the same seek made by the person drops it', () => {
    expect(followPin({ timeUs: T, landed: T - 20_000 }, { kind: 'seeking', seekUs: T - 20_000, pictureUs: T - 20_000, live: false })).toBeNull();
  });
});
