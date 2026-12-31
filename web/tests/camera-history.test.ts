import { describe, expect, it } from 'vitest';
import { backAction } from '../src/ui/camera-screen';
import { HistoryWatch, previousFor, readStamp, withStamp } from '../src/ui/camera-history';
import { parseRoute, type Route, type RouteChange } from '../src/ui/router';

describe('the screen before an entry', () => {
  const last = { screen: 'settings', previous: 'grid' };
  it.each([
    ['a pushed entry: the screen that was current, whatever its state', 'push', null, 'settings'],
    ['a pushed entry ignores a stamp it could only have copied', 'push', { swPrevious: 'camera' }, 'settings'],
    ['a replaced entry takes the place of the last', 'replace', null, 'grid'],
    ['an entry moved to keeps its stamp', 'pop', { swPrevious: 'grid' }, 'grid'],
    ['an entry moved to with nothing before it', 'pop', { swPrevious: null }, null],
    ['an unstamped entry moved to has nothing known before it', 'pop', null, null],
    ['a state of someone else’s is no stamp', 'pop', { other: 1 }, null],
    ['a page loaded on a stamped entry', 'load', { swPrevious: 'grid' }, 'grid'],
    ['a page loaded on an unstamped entry', 'load', null, null],
  ] as const)('%s', (_, change, state, expected) => {
    expect(previousFor(change, state, last)).toBe(expected);
  });

  it('a stamp keeps every other key of the entry’s state', () => {
    expect(withStamp({ other: 1, swPrevious: 'x' }, 'grid')).toEqual({ other: 1, swPrevious: 'grid' });
    expect(withStamp(null, null)).toEqual({ swPrevious: null });
    expect(withStamp('text', 'grid')).toEqual({ swPrevious: 'grid' });
  });

  it('reads only a string or null as a stamp', () => {
    expect(readStamp({ swPrevious: 'grid' })).toBe('grid');
    expect(readStamp({ swPrevious: null })).toBeNull();
    expect(readStamp({ swPrevious: 3 })).toBeUndefined();
    expect(readStamp(null)).toBeUndefined();
    expect(readStamp('grid')).toBeUndefined();
  });
});

/** A browser's session history, as far as the watch and the router use it, with a length limit like a browser's. */
class FakeHistory {
  entries: { address: string; state: unknown }[];
  index = 0;
  private listeners: ((route: Route, change: RouteChange) => void)[] = [];
  constructor(address: string, state: unknown = null, private readonly limit = 50) { this.entries = [{ address, state }]; }
  get length() { return this.entries.length; }
  get state() { return this.entries[this.index].state; }
  get address() { return this.entries[this.index].address; }
  replaceState(state: unknown, _title: string, address?: string) {
    this.entries[this.index] = { address: address ?? this.entries[this.index].address, state };
  }
  subscribe = (listener: (route: Route, change: RouteChange) => void) => { this.listeners.push(listener); return () => {}; };
  private notify(change: RouteChange) { for (const listener of this.listeners) listener(parseRoute(this.address), change); }
  /** The router's navigate: a new entry, forward entries dropped, the oldest dropped past the limit. */
  push(address: string) {
    this.entries = this.entries.slice(0, this.index + 1);
    this.entries.push({ address, state: null });
    if (this.entries.length > this.limit) this.entries.shift();
    this.index = this.entries.length - 1;
    this.notify('push');
  }
  /** The router's replace. */
  replace(address: string) {
    this.entries[this.index] = { address, state: null };
    this.notify('replace');
  }
  go(delta: number) {
    this.index += delta;
    this.notify('pop');
  }
  /** What the camera screen's back does. */
  back(previous: string | null) {
    if (backAction(previous) === 'history-back') this.go(-1);
    else this.replace('/');
  }
  watch() {
    return new HistoryWatch({ history: this }, parseRoute(this.address), this.subscribe);
  }
}

describe('following history from the page’s load', () => {
  it('a camera opened from the grid goes back one step; after number keys, still one step', () => {
    const h = new FakeHistory('/');
    const watch = h.watch();
    h.push('/camera/a');
    expect(watch.previous).toBe('grid');
    expect(backAction(watch.previous)).toBe('history-back');
    h.replace('/camera/b');
    h.replace('/camera/c');
    expect(watch.previous).toBe('grid');
    h.go(-1);
    expect(h.entries[h.index].address).toBe('/');
    expect(h.length).toBe(2);
  });

  it('a camera opened from the events browser goes back one step to it; after number keys, still one step', () => {
    const h = new FakeHistory('/events?classes=person');
    const watch = h.watch();
    h.push('/camera/a?ev=1');
    expect(watch.previous).toBe('events');
    expect(backAction(watch.previous)).toBe('history-back');
    h.replace('/camera/b');
    expect(watch.previous).toBe('events');
    h.go(-1);
    expect(h.entries[h.index].address).toBe('/events?classes=person');
  });

  it('a camera opened by a typed address or a link has nothing before it: back replaces it with the grid', () => {
    const h = new FakeHistory('/camera/a');
    const watch = h.watch();
    expect(watch.previous).toBeNull();
    expect(backAction(watch.previous)).toBe('replace-grid');
    expect(h.state).toEqual({ swPrevious: null });
  });

  it('a typed address while signed out goes through sign-in and back to the camera with nothing before it', () => {
    const h = new FakeHistory('/camera/a');
    const watch = h.watch();
    h.replace('/sign-in?next=%2Fcamera%2Fa');
    h.replace('/camera/a');
    expect(watch.previous).toBeNull();
  });

  it('keeps each entry’s stamp through a reload, and back and forward', () => {
    const h = new FakeHistory('/');
    h.watch();
    h.push('/camera/a');
    expect(h.state).toEqual({ swPrevious: 'grid' });
    // A reload of the camera's entry: a new page, a new watch, the stamp read back.
    expect(h.watch().previous).toBe('grid');
    const watch = h.watch();
    h.go(-1);
    expect(watch.previous).toBeNull();
    h.go(1);
    expect(watch.previous).toBe('grid');
  });

  it('a camera reached from settings goes to the grid by replacing, never back to settings', () => {
    const h = new FakeHistory('/settings');
    const watch = h.watch();
    h.push('/camera/a');
    expect(watch.previous).toBe('settings');
    expect(backAction(watch.previous)).toBe('replace-grid');
  });

  it('a second camera opened after going back, with the first camera’s entry ahead, still goes back one step', () => {
    const h = new FakeHistory('/');
    const watch = h.watch();
    h.push('/camera/a');
    h.go(-1);
    h.push('/camera/b');
    expect(h.length).toBe(2);
    expect(watch.previous).toBe('grid');
    h.back(watch.previous);
    expect(h.entries.map((entry) => entry.address)).toEqual(['/', '/camera/b']);
    expect(h.index).toBe(0);
  });

  it('a camera reached from settings that has a forward entry goes to the grid by replacing, not back to settings', () => {
    const h = new FakeHistory('/');
    const watch = h.watch();
    h.push('/settings');
    h.push('/settings/cameras');
    h.go(-1);
    h.push('/camera/a');
    expect(watch.previous).toBe('settings');
    h.back(watch.previous);
    expect(h.address).toBe('/');
    expect(h.entries.map((entry) => entry.address)).toEqual(['/', '/settings', '/']);
  });

  it('many visits leave no extra grid entries: each back is one step', () => {
    const h = new FakeHistory('/');
    const watch = h.watch();
    for (const id of ['a', 'b', 'c', 'd']) {
      h.push(`/camera/${id}`);
      h.back(watch.previous);
      expect(h.address).toBe('/');
    }
    expect(h.entries.map((entry) => entry.address)).toEqual(['/', '/camera/d']);
  });

  it('at history’s length limit, a pushed camera still goes back one step to the grid', () => {
    const h = new FakeHistory('/', null, 3);
    const watch = h.watch();
    h.push('/settings');
    h.push('/');
    h.push('/camera/a');
    expect(h.length).toBe(3);
    expect(watch.previous).toBe('grid');
    h.back(watch.previous);
    expect(h.address).toBe('/');
  });

  it('forward through history again finds each entry’s stamp', () => {
    const h = new FakeHistory('/');
    const watch = h.watch();
    h.push('/settings');
    h.push('/camera/a');
    h.go(-2);
    expect(watch.previous).toBeNull();
    h.go(2);
    expect(watch.previous).toBe('settings');
    h.go(-1);
    expect(watch.previous).toBe('grid');
  });

  it('stamping keeps whatever else an entry’s state holds', () => {
    const h = new FakeHistory('/camera/a', { scroll: 120 });
    h.watch();
    expect(h.state).toEqual({ scroll: 120, swPrevious: null });
  });
});
