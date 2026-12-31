import { describe, expect, it, vi } from 'vitest';
import type { LiveStats } from '../src/lib/sw/live';
import type { TilePictureReadout } from '../src/ui/grid-pictures';
import { GridReadout, playing, READOUT_STORAGE_KEY, ReadoutSwitch, type GridFigures, type ReadoutSource } from '../src/ui/grid-readout';

describe('the switch kept for this device', () => {
  const memory = (initial?: string) => {
    const store = new Map<string, string>(initial === undefined ? [] : [[READOUT_STORAGE_KEY, initial]]);
    return { getItem: vi.fn((key: string) => store.get(key) ?? null), setItem: vi.fn((key: string, value: string) => { store.set(key, value); }), store };
  };

  it.each([[undefined, false], ['1', true], ['0', false], ['true', false]])('stored %s reads as %s', (stored, on) => {
    expect(new ReadoutSwitch(() => memory(stored)).on).toBe(on);
  });

  it('reads storage once, and writes each choice under its one key', () => {
    const storage = memory('1');
    const choice = new ReadoutSwitch(() => storage);
    expect(choice.on).toBe(true);
    expect(choice.on).toBe(true);
    expect(storage.getItem).toHaveBeenCalledTimes(1);
    choice.set(false);
    expect(choice.on).toBe(false);
    expect(storage.store.get(READOUT_STORAGE_KEY)).toBe('0');
    choice.set(true);
    expect(storage.store.get(READOUT_STORAGE_KEY)).toBe('1');
    expect(storage.getItem).toHaveBeenCalledTimes(1);
  });

  it('tells everything that follows it, at once and on each change, whoever makes it', () => {
    const choice = new ReadoutSwitch(() => memory('1'));
    const bar: boolean[] = [];
    const settings: boolean[] = [];
    const stop = choice.subscribe((on) => bar.push(on));
    choice.subscribe((on) => settings.push(on));
    choice.set(false);
    stop();
    choice.set(true);
    expect(bar).toEqual([true, false]);
    expect(settings).toEqual([true, false, true]);
  });

  it('still works for the visit when storage throws on read, and says nothing', () => {
    const error = vi.spyOn(console, 'error');
    const choice = new ReadoutSwitch(() => ({ getItem: () => { throw new Error('denied'); }, setItem: () => {} }));
    expect(choice.on).toBe(false);
    choice.set(true);
    expect(choice.on).toBe(true);
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
  });

  it('still works for the visit when storage throws on write, or cannot even be reached', () => {
    const throwing = new ReadoutSwitch(() => ({ getItem: () => null, setItem: () => { throw new Error('quota'); } }));
    expect(() => throwing.set(true)).not.toThrow();
    expect(throwing.on).toBe(true);
    const unreachable = new ReadoutSwitch(() => { throw new Error('SecurityError'); });
    expect(unreachable.on).toBe(false);
    expect(() => unreachable.set(true)).not.toThrow();
    expect(unreachable.on).toBe(true);
  });
});

const stats = (over: Partial<LiveStats> = {}) => ({
  sampledAtMs: 0, scoredDrawn: 0, unclocked: 0, late: 0, dropped: 0, receivedBytes: 0, codec: 'hevc', width: 3840, height: 2160,
  profile: 'main', reason: 'size', ...over,
}) as LiveStats;

const tile = (over: Partial<TilePictureReadout> = {}): TilePictureReadout => ({
  view: 1, started: true, startedAt: 0, paused: false, inView: true, pictured: true, stats: stats(), ...over,
});

it.each([
  ['playing', {}, true],
  ['not started', { started: false }, false],
  ['paused out of view', { paused: true, inView: false }, false],
  ['out of view', { inView: false }, false],
  ['before its first picture', { pictured: false }, false],
  ['with no stats yet', { stats: null }, false],
  ['with no picture size yet', { stats: stats({ width: 0, height: 0 }) }, false],
] as const)('a tile %s is playing: %s', (_, over, expected) => {
  expect(playing(tile(over))).toBe(expected);
});

/** A grid of simulated tiles: each draws `fps` pictures and receives `bps` bits a second while the clock runs. */
function harness(cameras: Record<string, { fps: number; bps: number; live?: boolean; tile?: Partial<TilePictureReadout> }>) {
  let now = 1_000_000;
  const timers: { ms: number; run: () => void; stopped: boolean }[] = [];
  const published: (GridFigures | null)[] = [];
  const counters = new Map(Object.keys(cameras).map((id) => [id, { drawn: 0, bytes: 0 }]));
  let work = 0;
  const source: ReadoutSource = {
    readout: () => Object.fromEntries(Object.entries(cameras).map(([id, camera]) => {
      const counter = counters.get(id)!;
      return [id, tile({ stats: stats({ sampledAtMs: now, scoredDrawn: counter.drawn, receivedBytes: counter.bytes }), ...camera.tile })];
    })),
    get pageWorkMs() { return work; },
  };
  const grid = new GridReadout({
    every: (ms, run) => {
      const timer = { ms, run, stopped: false };
      timers.push(timer);
      return () => { timer.stopped = true; };
    },
    now: () => now,
    live: (id) => cameras[id].live !== false,
    publish: (figures) => { published.push(figures); },
  });
  const second = () => {
    now += 1_000;
    work += 4;
    for (const [id, camera] of Object.entries(cameras)) {
      const counter = counters.get(id)!;
      counter.drawn += camera.fps;
      counter.bytes += camera.bps / 8;
    }
    for (const timer of timers) if (!timer.stopped) timer.run();
  };
  const running = () => timers.filter((timer) => !timer.stopped);
  return { grid, source, published, second, running, cameras, counters, last: () => published.at(-1) };
}

describe('the grid’s readout', () => {
  it('runs no timer and publishes nothing until it is given the grid’s pictures', () => {
    const h = harness({ a: { fps: 20, bps: 6_000_000 } });
    h.second();
    expect(h.running()).toEqual([]);
    expect(h.published).toEqual([]);
    expect(h.grid.ticks).toBe(0);
    h.grid.run(null);
    expect(h.published).toEqual([]);
  });

  it('reads at once and then on one timer a second; "–" until a second reading, then each tile’s figures and totals that add up', () => {
    const h = harness({ a: { fps: 20, bps: 6_000_000 }, b: { fps: 15, bps: 500_000 }, c: { fps: 30, bps: 8_000_000 } });
    h.grid.run(h.source);
    expect(h.running().map(({ ms }) => ms)).toEqual([1_000]);
    expect(h.grid.ticks).toBe(1);
    const first = h.last()!;
    expect([...first.tiles.values()].map(({ fps }) => fps)).toEqual(['– fps', '– fps', '– fps']);
    expect(first.totals).toMatchObject({ playing: 3, fps: null, mbps: null, page: null, text: '3 playing · – fps · – Mbit/s · page –' });
    h.second();
    const figures = h.last()!;
    expect(Object.fromEntries([...figures.tiles].map(([id, view]) => [id, `${view.size} · ${view.codec} · ${view.fps} | ${view.mbps} · ${view.late} · ${view.dropped}`]))).toEqual({
      a: '4K · H.265 · 20 fps | 6.0 Mbit/s · 0% late · 0 dropped',
      b: '4K · H.265 · 15 fps | 0.5 Mbit/s · 0% late · 0 dropped',
      c: '4K · H.265 · 30 fps | 8.0 Mbit/s · 0% late · 0 dropped',
    });
    expect(figures.totals).toMatchObject({ playing: 3, fps: 65, mbps: 14.5, page: 0.004, rates: '65 fps · 15 Mbit/s', text: '3 playing · 65 fps · 15 Mbit/s · page 0.4%' });
    expect(h.running()).toHaveLength(1);
  });

  it('publishes only when a figure shown changes, and keeps each unchanged tile’s object', () => {
    const h = harness({ a: { fps: 20, bps: 6_000_000 }, b: { fps: 15, bps: 500_000 } });
    h.grid.run(h.source);
    h.second();
    h.second();
    const count = h.published.length;
    const before = h.last()!;
    for (let i = 0; i < 5; i++) h.second();
    expect(h.published.length).toBe(count);
    h.cameras.a.fps = 25;
    h.second();
    const after = h.last()!;
    expect(h.published.length).toBe(count + 1);
    expect(after.tiles.get('b')).toBe(before.tiles.get('b'));
    expect(after.tiles.get('a')).not.toBe(before.tiles.get('a'));
  });

  it('shows no figures for a tile whose camera is not live or whose view is not playing, and they do not count', () => {
    const h = harness({
      a: { fps: 20, bps: 6_000_000 }, off: { fps: 0, bps: 0, live: false }, paused: { fps: 0, bps: 0, tile: { paused: true, inView: false } },
      waiting: { fps: 0, bps: 0, tile: { pictured: false } },
    });
    h.grid.run(h.source);
    h.second();
    expect([...h.last()!.tiles.keys()]).toEqual(['a']);
    expect(h.last()!.totals).toMatchObject({ playing: 1, fps: 20, mbps: 6 });
  });

  it('starts a tile again from "–" when it stops playing and comes back, or its view is replaced', () => {
    const h = harness({ a: { fps: 20, bps: 6_000_000 } });
    h.grid.run(h.source);
    h.second();
    expect(h.last()!.tiles.get('a')!.fps).toBe('20 fps');
    h.cameras.a.tile = { paused: true, inView: false };
    h.second();
    expect(h.last()!.tiles.has('a')).toBe(false);
    h.cameras.a.tile = {};
    h.second();
    expect(h.last()!.tiles.get('a')!.fps).toBe('– fps');
    h.second();
    expect(h.last()!.tiles.get('a')!.fps).toBe('20 fps');
    h.cameras.a.tile = { view: 2 };
    h.second();
    expect(h.last()!.tiles.get('a')!.fps).toBe('– fps');
  });

  it('stops its timer and publishes null when stopped, and starts afresh when run again', () => {
    const h = harness({ a: { fps: 20, bps: 6_000_000 } });
    h.grid.run(h.source);
    h.second();
    h.grid.run(null);
    expect(h.running()).toEqual([]);
    expect(h.last()).toBeNull();
    const ticks = h.grid.ticks;
    h.second();
    h.second();
    expect(h.grid.ticks).toBe(ticks);
    h.grid.run(h.source);
    expect(h.running()).toHaveLength(1);
    expect(h.last()!.tiles.get('a')!.fps).toBe('– fps');
    h.grid.run(h.source);
    expect(h.running()).toHaveLength(1);
    h.grid.dispose();
    expect(h.running()).toEqual([]);
  });
});

describe('the page’s work share', () => {
  function pageHarness() {
    let now = 0;
    let open = false;
    let work = 2_500;
    const runs: (() => void)[] = [];
    const pages: (number | null)[] = [];
    const source: ReadoutSource = { readout: () => ({}), get pageWorkMs() { return open ? work : null; } };
    const grid = new GridReadout({
      every: (_, run) => { runs.push(run); return () => {}; },
      now: () => now, live: () => true,
      publish: (figures) => { if (figures) pages.push(figures.totals.page); },
    });
    const tick = (ms: number, more = 0) => { now += ms; work += more; for (const run of runs) run(); return pages.at(-1); };
    return { grid, source, tick, pages, setOpen: (value: boolean) => { open = value; }, addWork: (ms: number) => { work += ms; } };
  }

  it('is never taken from a reading made while no view was open: "–" until two real readings, and never above 100%', () => {
    // 2,500 ms of message time already on the page from an earlier visit to the grid; the first reading comes before
    // any tile has opened its view.
    const h = pageHarness();
    h.grid.run(h.source);
    expect(h.pages.at(-1)).toBeNull();
    h.setOpen(true);
    h.addWork(0.5);
    expect(h.tick(1_000), 'one real reading').toBeNull();
    expect(h.tick(1_000, 4)).toBe(0.004);
    expect(h.tick(1_000, 10)).toBe(0.007);
    expect(Math.max(...h.pages.filter((page) => page !== null))).toBeLessThanOrEqual(1);
  });

  it('starts again when every camera is removed and one is added back', () => {
    const h = pageHarness();
    h.setOpen(true);
    h.grid.run(h.source);
    h.tick(1_000, 4);
    expect(h.pages.at(-1)).toBe(0.004);
    h.setOpen(false);
    expect(h.tick(1_000), 'no view open').toBeNull();
    h.addWork(300);
    h.setOpen(true);
    expect(h.tick(1_000), 'one real reading again').toBeNull();
    expect(h.tick(1_000, 2)).toBe(0.002);
    expect(Math.max(...h.pages.filter((page) => page !== null))).toBeLessThanOrEqual(1);
  });
});

it('a tile whose stats stop coming shows "–" for its rates after three seconds, and the totals are unknown with it', () => {
  const h = harness({ a: { fps: 20, bps: 6_000_000 }, b: { fps: 15, bps: 500_000 } });
  h.grid.run(h.source);
  h.second();
  expect(h.last()!.totals.fps).toBe(35);
  // Tile a's stats stand still from here: its reading keeps the same time and counters.
  const frozen = h.source.readout().a;
  const readout = h.source.readout.bind(h.source);
  h.source.readout = () => ({ ...readout(), a: frozen });
  for (let i = 0; i < 3; i++) h.second();
  expect(h.last()!.tiles.get('a')!.fps).toBe('20 fps');
  h.second();
  expect(h.last()!.tiles.get('a')!.fps).toBe('– fps');
  expect(h.last()!.totals).toMatchObject({ playing: 2, fps: null, mbps: null });
  h.source.readout = readout;
  h.second();
  h.second();
  expect(h.last()!.tiles.get('a')!.fps).toBe('20 fps');
  expect(h.last()!.totals.fps).toBe(35);
});

