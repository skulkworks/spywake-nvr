import { describe, expect, it, vi } from 'vitest';
import { layoutStorageKey } from '../src/ui/grid';
import {
  arrange,
  cameraAddress,
  cameraForKey,
  drawnClock,
  gridKeyAction,
  gridKeyAllowed,
  nextTick,
  gridEmpty,
  numberKeyFor,
  parseSaved,
  gridInset,
  gridSpace,
  readSavedLayout,
  sameIds,
  TICK_MS,
  topOffset,
  type Arrangement,
} from '../src/ui/grid-screen';

const ids = (count: number) => Array.from({ length: count }, (_, index) => `cam-${index + 1}`);
const sizes = (result: Arrangement) => result.tiles.map((tile) => [tile.id, Math.round(tile.w), Math.round(tile.h)]);

// The design's owner layout: three columns, the first camera 2×2, the second 1×2, eight more 1×1.
const OWNER = JSON.stringify({ v: 1, cols: 3, order: ids(10), spans: { 'cam-1': [2, 2], 'cam-2': [1, 2] }, frames: { 'cam-2': [0.35, 0.5] } });

describe('which arrangement a catalog gets', () => {
  it.each([
    // [what, cameras, saved, W, H, kind, mode, rows or columns as drawn]
    ['no layout saved: Fit all, 10 cameras on a desktop', 10, null, 1436, 852, 'fit-all', 'fit', [3, 3, 4]],
    ['no layout saved: Fit all, 16 on a desktop', 16, null, 1436, 852, 'fit-all', 'fit', [4, 4, 4, 4]],
    ['no layout saved: 16 on a phone in landscape scroll in five columns', 16, null, 840, 340, 'fit-all', 'scroll', [5]],
    ['a value that is not JSON: Fit all', 3, 'not json{', 1436, 852, 'fit-all', 'fit', [1, 2]],
    ['a value of another version: Fit all', 3, JSON.stringify({ v: 3, cols: 3, order: ids(3) }), 1436, 852, 'fit-all', 'fit', [1, 2]],
    ['version 2 with the picture setting alone: Fit all', 3, JSON.stringify({ v: 2, pictures: 'whole' }), 1436, 852, 'fit-all', 'fit', [1, 2]],
    ['a column count the model rejects: Fit all', 3, JSON.stringify({ v: 1, cols: 9, order: ids(3) }), 1436, 852, 'fit-all', 'fit', [1, 2]],
    ['the owner layout on a desktop: three columns that fit', 10, OWNER, 1436, 852, 'layout', 'fit', [3]],
    ['the owner layout on a phone: the two columns the window can show, shrunk to fit', 10, OWNER, 386, 742, 'layout', 'fit', [2]],
    ['a one-column layout of ten on a desktop scrolls', 10, JSON.stringify({ v: 1, cols: 1, order: ids(10) }), 1436, 852, 'layout', 'scroll', [1]],
  ] as const)('%s', (_, count, saved, W, H, kind, mode, shape) => {
    const result = arrange(ids(count), parseSaved(saved), W, H);
    expect(result.kind).toBe(kind);
    expect(result.mode).toBe(mode);
    expect(result.tiles).toHaveLength(count);
    if (kind === 'fit-all' && mode === 'fit') {
      const rows = [...new Set(result.tiles.map((tile) => Math.round(tile.y)))].map((y) => result.tiles.filter((tile) => Math.round(tile.y) === y).length);
      expect(rows).toEqual(shape);
    } else {
      expect([result.cols]).toEqual(shape);
    }
    // Inside the arrangement's own size, in the order drawn.
    for (const tile of result.tiles) {
      expect(tile.x).toBeGreaterThanOrEqual(-0.001);
      expect(tile.x + tile.w).toBeLessThanOrEqual(result.width + 0.001);
      expect(tile.y + tile.h).toBeLessThanOrEqual(result.height + 0.001);
    }
  });

  it('places the owner layout as the design gives it at 1440 × 900', () => {
    const result = arrange(ids(10), parseSaved(OWNER), 1436, 852);
    expect(sizes(result).slice(0, 3)).toEqual([['cam-1', 602, 340], ['cam-2', 300, 340], ['cam-3', 300, 169]]);
    expect(Math.round(result.width)).toBe(904);
  });

  it('syncs the saved layout with the catalog: gone cameras dropped, new ones at the end at 1×1', () => {
    const catalog = ['cam-2', 'cam-new', ...ids(10).slice(2)];
    const result = arrange(catalog, parseSaved(OWNER), 1436, 852);
    expect(result.tiles.map((tile) => tile.id)).toEqual(['cam-2', ...ids(10).slice(2), 'cam-new']);
    expect(result.tiles.map((tile) => `${tile.cs}×${tile.rs}`)).toEqual(['1×2', ...Array(9).fill('1×1')]);
  });

  it('draws nothing for an empty catalog, saved layout or not, never a negative size', () => {
    expect(arrange([], null, 1436, 852)).toMatchObject({ kind: 'fit-all', tiles: [], width: 0, height: 0 });
    expect(arrange([], parseSaved(OWNER), 1436, 852)).toMatchObject({ kind: 'layout', tiles: [], width: 0, height: 0 });
  });

  it.each([
    // [what, saved layout, expected order: by row, then by column, of each tile's top-left cell]
    ['a 2×2 after two 1×1s takes the top left', { v: 1, cols: 3, order: ['a', 'b', 'c', 'd'], spans: { c: [2, 2] } }, ['c', 'a', 'b', 'd']],
    ['a 1×1 fills the cell beside a 1×2, above a later 2×1', { v: 1, cols: 2, order: ['a', 'b', 'c'], spans: { a: [1, 2], b: [2, 1] } }, ['a', 'c', 'b']],
  ])('numbers a saved layout in reading order when packing moves a camera: %s', (_, saved, expected) => {
    const result = arrange(saved.order, parseSaved(JSON.stringify(saved)), 1436, 852);
    expect(result.tiles.map((tile) => tile.id)).toEqual(expected);
    // Reading order as drawn: each tile starts below, or level with and right of, the one before.
    result.tiles.slice(1).forEach((tile, index) => {
      const before = result.tiles[index];
      expect(tile.y > before.y + 0.5 || (Math.abs(tile.y - before.y) <= 0.5 && tile.x > before.x)).toBe(true);
    });
    expect(result.tiles.map((tile) => cameraForKey(String(expected.indexOf(tile.id) + 1), result.tiles))).toEqual(expected);
  });

  it('keeps Fit all in the catalog order, which is already reading order', () => {
    for (const count of [1, 3, 5, 10, 16]) {
      const result = arrange(ids(count), null, 1436, 852);
      expect(result.tiles.map((tile) => tile.id)).toEqual(ids(count));
    }
    expect(arrange(ids(16), null, 840, 340).tiles.map((tile) => tile.id)).toEqual(ids(16));
  });

  it('reads the saved layout once into the form the arrangement takes', () => {
    expect(parseSaved(null)).toBeNull();
    expect(parseSaved('not json{')).toBeNull();
    expect(parseSaved(JSON.stringify({ v: 1, cols: 9, order: ids(3) }))).toBeNull();
    const parsed = parseSaved(OWNER);
    expect(parsed).toMatchObject({ v: 1, cols: 3, order: ids(10) });
    // The same parsed layout gives the same arrangement every time, with nothing parsed again.
    expect(arrange(ids(10), parsed, 1436, 852)).toEqual(arrange(ids(10), parsed, 1436, 852));
  });

  it('follows the catalog order in Fit all', () => {
    expect(arrange(['b', 'a', 'c'], null, 1436, 852).tiles.map((tile) => tile.id)).toEqual(['b', 'a', 'c']);
  });
});

describe('the size the tiles are placed in', () => {
  const box = { width: 1440, height: 856 };
  /** The size and the scrollbar's room, for a grid that fits or scrolls whatever its size. */
  const never = () => ({ mode: 'scroll' }) as const;
  const always = () => ({ mode: 'fit' }) as const;
  const gridSize = (...input: Parameters<typeof gridSpace>) => {
    const { width, height, gutter } = gridSpace(...input);
    return { width, height, gutter };
  };

  it('has 2 px around it with Whole and on a phone held upright, and nothing around it in Fill', () => {
    expect([gridInset('whole', false), gridInset('whole', true), gridInset('fill', true), gridInset('fill', false)]).toEqual([2, 2, 2, 0]);
    expect(gridSize(box, 2, 0, never)).toEqual({ width: 1436, height: 852, gutter: false });
    expect(gridSize(box, 0, 0, never)).toEqual({ width: 1440, height: 856, gutter: false });
  });

  it('keeps a scrollbar’s room whether or not one shows, so a layout at the threshold cannot flip', () => {
    // Six in one column of Fill on a phone held upright, which scroll only at the full width.
    expect(gridSize(box, 2, 15, never)).toEqual({ width: 1421, height: 852, gutter: true });
    expect(gridSize(box, 2, 15, always)).toEqual({ width: 1421, height: 852, gutter: true });
    expect(gridSize(box, 0, 15, never)).toEqual({ width: 1425, height: 856, gutter: true });
  });

  it('keeps none for a grid in Fill that fits the full width, so it reaches both edges', () => {
    const asked: number[][] = [];
    expect(gridSize(box, 0, 15, (...size) => { asked.push(size); return always(); })).toEqual({ width: 1440, height: 856, gutter: false });
    expect(asked).toEqual([[1440, 856]]);
    const fits = (count: number) => (W: number, H: number) => arrange(ids(count), null, W, H, 'fill');
    expect(gridSize({ width: 390, height: 500 }, 0, 15, fits(4))).toMatchObject({ width: 390, gutter: false });
    expect(gridSize({ width: 390, height: 500 }, 0, 15, fits(16))).toMatchObject({ width: 375, gutter: true });
  });

  it('gives the arrangement made at that size, placing the tiles once when they fit the full width and never in no room', () => {
    const place = vi.fn((W: number, H: number) => arrange(ids(4), null, W, H, 'fill'));
    expect(gridSpace(box, 0, 15, place).arrangement).toEqual(arrange(ids(4), null, 1440, 856, 'fill'));
    expect(gridSpace(box, 0, 0, place).arrangement?.width).toBe(1440);
    expect(gridSpace(box, 2, 15, place).arrangement).toEqual(arrange(ids(4), null, 1421, 852, 'fill'));
    expect(place).toHaveBeenCalledTimes(3);
    expect(gridSpace({ width: 0, height: 500 }, 0, 15, place).arrangement).toBeNull();
    expect(place).toHaveBeenCalledTimes(3);
  });

  it('is never negative', () => {
    expect(gridSize({ width: 3, height: 3 }, 2, 15, never)).toEqual({ width: 0, height: 0, gutter: true });
  });
});

describe('where the arrangement sits', () => {
  it.each([
    ['fits: centred vertically', 'fit', 600, 852, false, 126],
    ['fits exactly', 'fit', 852, 852, false, 0],
    ['an odd half pixel rounds down', 'fit', 601, 852, false, 125],
    ['scrolls: at the top', 'scroll', 2000, 852, false, 0],
    ['with the all-cameras timeline open it fits against the top, the spare height below', 'fit', 597, 781, true, 0],
    ['with the timeline open a scrolling grid is at the top too', 'scroll', 2000, 600, true, 0],
  ] as const)('%s', (_, mode, height, H, docked, expected) => {
    expect(topOffset({ mode, height }, H, docked)).toBe(expected);
  });
});

describe('reading the saved layout', () => {
  const key = layoutStorageKey('install', 'user');

  type Reach = () => Pick<Storage, 'getItem'> | undefined;
  const blocked = (): never => { throw new DOMException('blocked', 'SecurityError'); };
  const cases: [string, Reach, string | null][] = [
    ['nothing saved', () => ({ getItem: () => null }), null],
    ['a saved value', () => ({ getItem: (k: string) => (k === key ? 'saved' : null) }), 'saved'],
    ['no storage at all', () => undefined, null],
    ['storage that throws when reached', blocked, null],
    ['storage that throws when read', () => ({ getItem: blocked }), null],
  ];
  it.each(cases)('%s', (_, storage, expected) => {
    expect(readSavedLayout(storage, 'install', 'user')).toBe(expected);
  });
});

describe('camera addresses', () => {
  it.each([
    ['00000000-0000-4000-8000-000000000002', '/camera/00000000-0000-4000-8000-000000000002'],
    ['bad id/with slash', null],
    ['', null],
  ])('the address for camera %j is %s', (id, expected) => {
    expect(cameraAddress(id)).toBe(expected);
  });
});

describe('number keys', () => {
  const tiles = ids(12).map((id) => ({ id }));

  it.each([
    ['1', 'cam-1'], ['2', 'cam-2'], ['9', 'cam-9'], ['0', 'cam-10'],
    ['a', null], ['10', null], [' ', null], ['Enter', null], ['F1', null],
  ])('key %j opens %s', (key, expected) => {
    expect(cameraForKey(key, tiles)).toBe(expected);
  });

  it('opens nothing for a key past the tiles drawn', () => {
    expect(cameraForKey('4', tiles.slice(0, 3))).toBeNull();
    expect(cameraForKey('0', tiles.slice(0, 9))).toBeNull();
    expect(cameraForKey('1', [])).toBeNull();
  });

  it.each([[0, '1'], [8, '9'], [9, '0'], [10, null], [-1, null]])('the tile drawn at %i shows %s', (index, expected) => {
    expect(numberKeyFor(index)).toBe(expected);
  });

  const press = (extra: Partial<Parameters<typeof gridKeyAllowed>[0]> = {}) =>
    ({ key: '1', ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, ...extra });

  /**
   * An element with `closest` that really reads the selector it is given (tags, `[attribute]`, `[attribute="value"]`
   * and `:not(...)` of those), so a wrong selector in `gridKeyAllowed` fails here. Anything else in it throws.
   */
  type Node = { tag: string; attrs: Record<string, string>; parent: Node | null };
  const node = (tag: string, attrs: Record<string, string> = {}, parent: Node | null = null): Node => ({ tag, attrs, parent });
  function matchesSimple(element: Node, selector: string): boolean {
    const parsed = /^([a-z]*)((?:\[[a-z-]+(?:="[^"]*")?\])*)((?::not\([^()]*\))*)$/.exec(selector);
    if (!parsed) throw new Error(`Selector this stand-in cannot read: ${selector}`);
    const [, tag, attrs, nots] = parsed;
    if (tag && tag !== element.tag) return false;
    for (const [, name, value] of attrs.matchAll(/\[([a-z-]+)(?:="([^"]*)")?\]/g)) {
      if (!(name in element.attrs) || (value !== undefined && element.attrs[name] !== value)) return false;
    }
    for (const [, inner] of nots.matchAll(/:not\(([^()]*)\)/g)) if (matchesSimple(element, inner)) return false;
    return true;
  }
  const target = (element: Node) => ({
    closest(selector: string) {
      const parts = selector.split(',').map((part) => part.trim());
      for (let at: Node | null = element; at; at = at.parent) if (parts.some((part) => matchesSimple(at!, part))) return at;
      return null;
    },
  });
  const page = node('main');
  const editor = node('div', { contenteditable: '' }, page);
  const locked = node('div', { contenteditable: 'false' }, page);

  it.each([
    ['a plain key on the page', press(), target(node('a', {}, page)), true],
    ['with Ctrl', press({ ctrlKey: true }), target(page), false],
    ['with Meta', press({ metaKey: true }), target(page), false],
    ['with Alt', press({ altKey: true }), target(page), false],
    ['with Shift', press({ shiftKey: true }), target(page), false],
    ['while composing text', press({ isComposing: true }), target(page), false],
    ['already handled', press({ defaultPrevented: true }), target(page), false],
    ['repeated while held down', press({ repeat: true }), target(page), false],
    ['I repeated while held down', press({ key: 'i', repeat: true }), target(page), false],
    ['I pressed once', press({ key: 'i', repeat: false }), target(page), true],
    ['typed in an input', press(), target(node('input', { type: 'text' }, page)), false],
    ['typed in a text area', press(), target(node('textarea', {}, page)), false],
    ['typed in a select', press(), target(node('select', {}, page)), false],
    ['typed inside an editable element', press(), target(node('span', {}, editor)), false],
    ['typed in an element marked not editable', press(), target(node('span', {}, locked)), true],
    ['on a button', press(), target(node('button', {}, page)), true],
    ['with no target', press(), null, true],
  ] as const)('%s', (_, event, element, expected) => {
    expect(gridKeyAllowed(event, element)).toBe(expected);
  });
});

describe('what the grid says with no tiles', () => {
  const active = { id: 'a', name: 'Porch', state: 'active' };
  const hidden = { id: 'h', name: 'Barn', state: 'hidden' };
  const hidden2 = { id: 'g', name: 'Gate', state: 'hidden' };
  const disabled = { id: 'd', name: 'Shed', state: 'disabled' };
  it.each([
    ['signed in, empty catalog, admin', 'signed-in', [], 'admin', { kind: 'no-cameras', role: 'admin' }],
    ['signed in, empty catalog, viewer', 'signed-in', [], 'viewer', { kind: 'no-cameras', role: 'viewer' }],
    ['signed in, an Active camera among others', 'signed-in', [disabled, hidden, active], 'admin', null],
    ['signed in, only Hidden and Disabled cameras: the Hidden ones in catalog order', 'signed-in', [hidden2, disabled, hidden], 'admin',
      { kind: 'none-active', hidden: [{ id: 'g', name: 'Gate' }, { id: 'h', name: 'Barn' }], allDisabled: false, admin: true }],
    ['signed in, only Disabled cameras, viewer', 'signed-in', [disabled], 'viewer', { kind: 'none-active', hidden: [], allDisabled: true, admin: false }],
    ['signed in, the catalog still loading', 'signed-in', null, 'admin', null],
    ['behind the sheet, empty catalog', 'ended', [], 'admin', null],
    ['behind the sheet, catalog unknown', 'ended', null, 'viewer', null],
    ['loading', 'loading', null, 'admin', null],
  ] as const)('%s', (_, phase, catalog, role, expected) => {
    expect(gridEmpty(phase, catalog, role)).toEqual(expected);
  });
});

describe('what a mirror event redraws', () => {
  it('computes the arrangement again only for different IDs or a different order', () => {
    expect(sameIds(['a', 'b'], ['a', 'b'])).toBe(true);
    expect(sameIds([], [])).toBe(true);
    expect(sameIds(['a', 'b'], ['b', 'a'])).toBe(false);
    expect(sameIds(['a'], ['a', 'b'])).toBe(false);
  });

  it.each([
    // [what, drawn at, clock now, drawn at afterwards]
    ['health 300 ms after a tick is drawn against the same time', 10_000, 10_300, 10_000],
    ['health 999 ms after', 10_000, 10_999, 10_000],
    ['health a full second after moves the time', 10_000, 11_000, 11_000],
    ['health after a long quiet spell catches up at once', 10_000, 70_500, 70_500],
    ['a clock behind the time drawn leaves it', 10_000, 9_000, 10_000],
  ])('%s', (_, drawn, wall, expected) => {
    expect(drawnClock(drawn, wall)).toBe(expected);
  });

  it.each([
    // [what, next change on its own, drawn at, next tick]
    ['a duration counting from a whole second ticks on it', 12_000, 11_000, 12_000],
    ['a change due within the tick waits for the tick', 11_200, 11_000, 12_000],
    ['a change due long after waits for it', 600_000, 11_000, 600_000],
  ])('%s', (_, nextChange, drawn, expected) => {
    expect(nextTick(nextChange, drawn)).toBe(expected);
  });

  it('whatever arrives, the time drawn against moves at most once a second', () => {
    // A stalled camera counting from 0, health arriving every 70 ms for ten seconds, and the timer.
    let drawn = 0;
    let timer = nextTick(1_000, drawn);
    const moves: number[] = [];
    const move = (next: number) => {
      if (next !== drawn) moves.push(next);
      drawn = next;
      timer = nextTick(Math.floor(drawn / 1000) * 1000 + 1000, drawn);
    };
    for (let wall = 0; wall <= 10_000; wall += 10) {
      if (wall >= timer) move(Math.max(wall, timer));
      if (wall % 70 === 0) move(drawnClock(drawn, wall));
    }
    expect(moves.length).toBeGreaterThanOrEqual(9);
    moves.slice(1).forEach((time, index) => expect(time - moves[index]).toBeGreaterThanOrEqual(TICK_MS));
  });
});

describe('the picture setting in the arrangement', () => {
  it('is drawn as passed: Fill takes the whole area with a layout and with Fit all, Whole is the grid as it was', () => {
    const whole = arrange(ids(10), parseSaved(OWNER), 1436, 852, 'whole');
    expect(whole).toEqual(arrange(ids(10), parseSaved(OWNER), 1436, 852));
    expect(whole.pictures).toBe('whole');
    expect(whole.width).toBeCloseTo(904.3, 0);
    for (const saved of [OWNER, null]) for (const count of [1, 2, 3, 6, 9, 10]) {
      const fill = arrange(ids(count), parseSaved(saved), 1436, 852, 'fill');
      expect([fill.pictures, fill.mode, Math.round(fill.width), Math.round(fill.height)]).toEqual(['fill', 'fit', 1436, 852]);
    }
  });

  it('goes by the pictures’ proportions and by whether a phone is held upright', () => {
    const tops = (aspects: number[]) => arrange(ids(2), null, 1436, 852, 'fill', { aspects }).tiles.map((tile) => Math.round(tile.y));
    expect(tops([16 / 9, 16 / 9])).toEqual([0, 427]);
    expect(tops([4 / 3, 4 / 3])).toEqual([0, 0]);
    expect(arrange(ids(1), null, 386, 742, 'fill', { phoneUpright: true }).height).toBeCloseTo(217.1, 1);
    expect(arrange(ids(1), null, 386, 742, 'fill').height).toBeCloseTo(742, 6);
    const column = parseSaved(JSON.stringify({ v: 1, cols: 1, order: ids(2) }));
    expect(arrange(ids(2), column, 386, 742, 'fill', { phoneUpright: true }).height).toBeCloseTo(436.25, 1);
  });

  it('a layout saved before Fill took the whole area keeps its columns, sizes and order, and fits without scrolling', () => {
    const before = arrange(ids(10), parseSaved(OWNER), 1436, 852, 'whole');
    const fill = arrange(ids(10), parseSaved(OWNER), 1436, 852, 'fill');
    expect(fill.tiles.map(({ id, cs, rs }) => [id, cs, rs])).toEqual(before.tiles.map(({ id, cs, rs }) => [id, cs, rs]));
    expect(fill.cols).toBe(3);
    // The last row has two cameras: they share its width.
    expect(fill.tiles.slice(-2).map((tile) => Math.round(tile.w))).toEqual([717, 717]);
  });
});

describe('B and W on the grid', () => {
  const press = (key: string) => ({ key, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false });
  const grid = { signedIn: true, overviewPossible: true, overviewShown: false, hasTiles: true, events: true, layer: false, arranging: false };

  it('switch the boxes and the tiles’ pictures, live and at a recorded time', () => {
    for (const recorded of [false, true]) {
      expect(gridKeyAction(press('b'), null, { ...grid, recorded })).toBe('boxes');
      expect(gridKeyAction(press('w'), null, { ...grid, recorded })).toBe('pictures');
    }
  });

  it('do nothing without tiles, while arranging or with a menu open; B needs a server that detects', () => {
    for (const state of [{ hasTiles: false }, { arranging: true }, { layer: true }, { signedIn: false }]) {
      expect(gridKeyAction(press('b'), null, { ...grid, ...state })).toBe('none');
      expect(gridKeyAction(press('w'), null, { ...grid, ...state })).toBe('none');
    }
    expect(gridKeyAction(press('b'), null, { ...grid, events: false })).toBe('none');
    expect(gridKeyAction(press('w'), null, { ...grid, events: false })).toBe('pictures');
  });
});
