import { get } from 'svelte/store';
import { describe, expect, it } from 'vitest';
import { refusedLayout } from '../src/ui/arrange-mode';
import { layoutStorageKey, type SavedLayout } from '../src/ui/grid';
import { gridWrites, parseGrid, readGrid, writeGrid, writeLayout, writePictures } from '../src/ui/grid-setting';

class MemoryStorage {
  readonly items = new Map<string, string>();
  refuse = false;
  get length() { return this.items.size; }
  clear() { this.items.clear(); }
  key(index: number) { return [...this.items.keys()][index] ?? null; }
  getItem(key: string) { return this.items.get(key) ?? null; }
  setItem(key: string, value: string) {
    if (this.refuse) throw new DOMException('full', 'QuotaExceededError');
    this.items.set(key, value);
  }
  removeItem(key: string) {
    if (this.refuse) throw new DOMException('blocked', 'SecurityError');
    this.items.delete(key);
  }
}

const LAYOUT: SavedLayout = { v: 1, cols: 3, order: ['a', 'b', 'c'], spans: { a: [2, 2] }, frames: { b: [0.5, 0.2] } };

describe('this device’s grid record', () => {
  it('is Fit all with Fill when nothing is stored', () => {
    const storage = new MemoryStorage();
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: null, pictures: 'fill' });
  });

  it('reads version 1 data as Fill, keeping its layout', () => {
    const storage = new MemoryStorage();
    storage.setItem(layoutStorageKey('inst', 'usr'), JSON.stringify({ v: 1, cols: 3, order: ['a', 'b', 'c'], spans: { a: [2, 2] }, frames: { b: [0.5, 0.2] } }));
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: LAYOUT, pictures: 'fill' });
  });

  it('round-trips the setting with a layout and without one', () => {
    for (const layout of [LAYOUT, null]) {
      for (const pictures of ['whole', 'fill'] as const) {
        const storage = new MemoryStorage();
        expect(writeGrid(() => storage, 'inst', 'usr', { layout, pictures })).toBe(true);
        expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout, pictures });
      }
    }
  });

  it('stores nothing for Fit all with Fill, and removes what was there', () => {
    const storage = new MemoryStorage();
    writeGrid(() => storage, 'inst', 'usr', { layout: null, pictures: 'whole' });
    expect(storage.length).toBe(1);
    writeGrid(() => storage, 'inst', 'usr', { layout: null, pictures: 'fill' });
    expect(storage.length).toBe(0);
  });

  it('sets the picture setting alone, keeping the stored layout (Settings → This device)', () => {
    const storage = new MemoryStorage();
    writeGrid(() => storage, 'inst', 'usr', { layout: LAYOUT, pictures: 'fill' });
    writePictures(() => storage, 'inst', 'usr', 'whole');
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: LAYOUT, pictures: 'whole' });
    writePictures(() => storage, 'inst', 'usr', 'fill');
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: LAYOUT, pictures: 'fill' });
  });

  it('sets the layout alone, keeping the stored picture setting (Done after a layout change only)', () => {
    const storage = new MemoryStorage();
    writeGrid(() => storage, 'inst', 'usr', { layout: null, pictures: 'whole' });
    writeLayout(() => storage, 'inst', 'usr', LAYOUT);
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: LAYOUT, pictures: 'whole' });
    writeLayout(() => storage, 'inst', 'usr', null);
    expect(readGrid(() => storage, 'inst', 'usr')).toEqual({ layout: null, pictures: 'whole' });
  });

  it('starts a partial write from the stored record, not this page\'s refused one, while storage can be read', () => {
    const storage = new MemoryStorage();
    const key = layoutStorageKey('inst', 'partial');
    // Tab A's three columns are refused once: this page shows them from memory.
    storage.refuse = true;
    expect(writeGrid(() => storage, 'inst', 'partial', { layout: LAYOUT, pictures: 'fill' })).toBe(false);
    storage.refuse = false;
    expect(readGrid(() => storage, 'inst', 'partial').layout).toEqual(LAYOUT);
    // Tab B saves five columns.
    storage.setItem(key, JSON.stringify({ v: 2, pictures: 'fill', cols: 5, order: ['a', 'b', 'c'], spans: {}, frames: {} }));
    // Tab A changes only Pictures: storage keeps B's five columns, with Whole, and A shows what is stored again.
    expect(writePictures(() => storage, 'inst', 'partial', 'whole')).toBe(true);
    expect(JSON.parse(storage.getItem(key)!)).toMatchObject({ cols: 5, pictures: 'whole' });
    expect(refusedLayout(key)).toBeUndefined();
    expect(readGrid(() => storage, 'inst', 'partial')).toMatchObject({ layout: { cols: 5 }, pictures: 'whole' });
    // The same for the layout alone: the stored picture setting is kept, not the refused record's.
    storage.refuse = true;
    writeGrid(() => storage, 'inst', 'partial', { layout: null, pictures: 'fill' });
    storage.refuse = false;
    expect(writeLayout(() => storage, 'inst', 'partial', LAYOUT)).toBe(true);
    expect(JSON.parse(storage.getItem(key)!)).toMatchObject({ cols: 3, pictures: 'whole' });
  });

  it('starts a partial write from this page\'s refused record while storage cannot be read', () => {
    const storage = new MemoryStorage();
    storage.refuse = true;
    writeGrid(() => storage, 'inst', 'unreadable', { layout: LAYOUT, pictures: 'fill' });
    const unreadable = () => ({
      getItem: () => { throw new DOMException('blocked', 'SecurityError'); },
      setItem: () => { throw new DOMException('blocked', 'SecurityError'); },
      removeItem: () => { throw new DOMException('blocked', 'SecurityError'); },
    }) as unknown as Storage;
    expect(writePictures(unreadable, 'inst', 'unreadable', 'whole')).toBe(false);
    expect(readGrid(unreadable, 'inst', 'unreadable')).toEqual({ layout: LAYOUT, pictures: 'whole' });
  });

  it('keeps a record the browser refuses in memory for the page, and tells the grid of every write', () => {
    const storage = new MemoryStorage();
    const before = get(gridWrites);
    storage.refuse = true;
    expect(writeGrid(() => storage, 'inst', 'refused', { layout: null, pictures: 'whole' })).toBe(false);
    expect(refusedLayout(layoutStorageKey('inst', 'refused'))).toBe('{"v":2,"pictures":"whole"}');
    expect(readGrid(() => storage, 'inst', 'refused').pictures).toBe('whole');
    storage.refuse = false;
    expect(writeGrid(() => storage, 'inst', 'refused', { layout: null, pictures: 'fill' })).toBe(true);
    expect(refusedLayout(layoutStorageKey('inst', 'refused'))).toBeUndefined();
    expect(get(gridWrites)).toBe(before + 2);
  });

  it('reads text it cannot parse as Fit all with Fill', () => {
    expect(parseGrid('{oops')).toEqual({ layout: null, pictures: 'fill' });
    expect(parseGrid(null)).toEqual({ layout: null, pictures: 'fill' });
  });
});
