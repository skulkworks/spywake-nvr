import { describe, expect, it } from 'vitest';
import {
  DEFAULT_PICTURES,
  GRID_VERSION,
  LAYOUT_VERSION,
  frameForCamera,
  layoutStorageKey,
  parseLayout,
  parsePictures,
  serializeGrid,
  serializeLayout,
  spanForCamera,
  syncLayoutWithCatalog,
  type SavedLayout,
} from '../src/ui/grid';

describe('layoutStorageKey', () => {
  it('formats sw.grid.<installationId>.<userId>', () => {
    expect(layoutStorageKey('inst-42', 'usr-7')).toBe('sw.grid.inst-42.usr-7');
  });
});

describe('parseLayout rejections', () => {
  it('rejects invalid JSON', () => {
    expect(parseLayout('{not json')).toBeNull();
    expect(parseLayout('')).toBeNull();
  });

  it('rejects non-object JSON values', () => {
    expect(parseLayout('null')).toBeNull();
    expect(parseLayout('[]')).toBeNull();
    expect(parseLayout('42')).toBeNull();
    expect(parseLayout('"hello"')).toBeNull();
    expect(parseLayout('true')).toBeNull();
  });

  it('rejects a missing version or one other than 1 and 2', () => {
    expect(parseLayout(JSON.stringify({ cols: 3, order: [], spans: {}, frames: {} }))).toBeNull();
    expect(parseLayout(JSON.stringify({ v: 3, cols: 3, order: [], spans: {}, frames: {} }))).toBeNull();
    expect(parseLayout(JSON.stringify({ v: 0, cols: 3, order: [], spans: {}, frames: {} }))).toBeNull();
    expect(parseLayout(JSON.stringify({ v: '1', cols: 3, order: [], spans: {}, frames: {} }))).toBeNull();
  });

  it('rejects column counts outside integers 1..6', () => {
    for (const badCols of [0, 7, -1, 2.5, '3', null, undefined]) {
      const raw = JSON.stringify({ v: 1, cols: badCols, order: ['a'], spans: {}, frames: {} });
      expect(parseLayout(raw), `cols=${String(badCols)}`).toBeNull();
    }
  });
});

describe('parseLayout repairs', () => {
  it('drops camera IDs that are not non-empty strings', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 3,
      order: ['cam-1', '', 123, null, false, { id: 'x' }, 'cam-2'],
      spans: {},
      frames: {},
    });
    expect(parseLayout(raw)).toEqual({
      v: LAYOUT_VERSION,
      cols: 3,
      order: ['cam-1', 'cam-2'],
      spans: {},
      frames: {},
    });
  });

  it('keeps only the first occurrence of repeated camera IDs', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 2,
      order: ['b', 'a', 'b', 'c', 'a'],
      spans: {},
      frames: {},
    });
    expect(parseLayout(raw)?.order).toEqual(['b', 'a', 'c']);
  });

  it('repairs disallowed or malformed spans to 1×1 (omitted)', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 4,
      order: ['a', 'b', 'c', 'd', 'e', 'f', 'g'],
      spans: {
        a: [1, 3], // disallowed
        b: [3, 1], // disallowed
        c: [4, 2], // > MAX_SPAN
        d: [1.5, 1], // non-integer
        e: [0, 2], // < 1
        f: 'wide', // wrong shape
        g: [2, 2], // allowed
      },
      frames: {},
    });
    const parsed = parseLayout(raw);
    expect(parsed).toEqual({
      v: 1,
      cols: 4,
      order: ['a', 'b', 'c', 'd', 'e', 'f', 'g'],
      spans: { g: [2, 2] },
      frames: {},
    });
    expect(spanForCamera(parsed!, 'a')).toEqual({ cs: 1, rs: 1 });
    expect(spanForCamera(parsed!, 'g')).toEqual({ cs: 2, rs: 2 });
  });

  it('replaces non-finite frame coordinates with 0.5', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 3,
      order: ['porch', 'drive'],
      spans: { porch: [1, 2], drive: [2, 1] },
      frames: {
        porch: ['bad', 0.2],
        drive: [0.8, null],
      },
    });
    const parsed = parseLayout(raw);
    expect(parsed?.frames).toEqual({
      porch: [0.5, 0.2],
      drive: [0.8, 0.5],
    });
  });

  it('clamps out-of-range frame coordinates into [0, 1]', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 3,
      order: ['porch', 'drive'],
      spans: { porch: [1, 2], drive: [2, 1] },
      frames: {
        porch: [-0.4, 2.5],
        drive: [1.2, -5],
      },
    });
    const parsed = parseLayout(raw);
    expect(parsed?.frames).toEqual({
      porch: [0, 1],
      drive: [1, 0],
    });
  });

  it('keeps frames on every span, since in Fill any tile can be cropped', () => {
    const raw = JSON.stringify({
      v: 1,
      cols: 3,
      order: ['one', 'two', 'three', 'bad', 'tall'],
      spans: {
        two: [2, 2],
        three: [3, 3],
        bad: [1, 3], // repaired to 1×1, does not crop
        tall: [1, 2], // crops
      },
      frames: {
        one: [0.2, 0.3],
        two: [0.2, 0.3],
        three: [0.2, 0.3],
        bad: [0.2, 0.3],
        tall: [0.35, 0.5],
      },
    });
    const parsed = parseLayout(raw);
    expect(parsed?.frames).toEqual({
      one: [0.2, 0.3], two: [0.2, 0.3], three: [0.2, 0.3], bad: [0.2, 0.3], tall: [0.35, 0.5],
    });
  });

  it('repairs missing or non-collection order, spans, and frames fields', () => {
    const raw = JSON.stringify({ v: 1, cols: 1 });
    expect(parseLayout(raw)).toEqual({
      v: 1,
      cols: 1,
      order: [],
      spans: {},
      frames: {},
    });
  });
});

describe('serializeLayout and round-trip', () => {
  it('omits 1×1 spans and centred [0.5, 0.5] frames from serialized output', () => {
    const layoutData: SavedLayout = {
      v: 1,
      cols: 3,
      order: ['carport', 'porch', 'yard'],
      spans: {
        carport: [2, 2],
        porch: [1, 2],
        yard: [1, 1],
      },
      frames: {
        porch: [0.5, 0.5],
        carport: [0.2, 0.8],
      },
    };
    const serialized = serializeLayout(layoutData);
    const json = JSON.parse(serialized) as Record<string, unknown>;
    expect(json).toEqual({
      v: 2,
      pictures: 'fill',
      cols: 3,
      order: ['carport', 'porch', 'yard'],
      spans: { carport: [2, 2], porch: [1, 2] },
      // A 2×2 keeps its frame: in Fill it can be cropped.
      frames: { carport: [0.2, 0.8] },
    });
  });

  it('round-trips a layout with non-default spans and frames to an equal layout', () => {
    const original: SavedLayout = {
      v: 1,
      cols: 3,
      order: ['carport', 'porch', 'driveway', 'gate', 'patio'],
      spans: {
        carport: [2, 2],
        porch: [1, 2],
        gate: [3, 2],
      },
      frames: {
        porch: [0.35, 0.5],
        gate: [0.5, 0.25],
      },
    };
    const roundTripped = parseLayout(serializeLayout(original));
    expect(roundTripped).toEqual(original);
  });
});

describe('serializeLayout column count', () => {
  it.each([0, 7, 2.5, Number.NaN, -1])('throws a RangeError for %s columns instead of writing text that reads back as nothing', (cols) => {
    expect(() => serializeLayout({ v: 1, cols, order: ['a'], spans: { a: [2, 2] }, frames: {} })).toThrow(RangeError);
  });

  it.each([1, 6])('writes %s columns', (cols) => {
    expect(parseLayout(serializeLayout({ v: 1, cols, order: ['a'], spans: {}, frames: {} }))?.cols).toBe(cols);
  });
});

describe('a camera ID named like an Object.prototype member', () => {
  it('keeps the span and frame of a camera called __proto__ through read, write and catalog sync', () => {
    const text = '{"v":1,"cols":3,"order":["__proto__","b"],"spans":{"__proto__":[2,1]},"frames":{"__proto__":[0.5,0.2]}}';
    const parsed = parseLayout(text)!;
    expect(Object.getPrototypeOf(parsed.spans)).toBe(Object.prototype);
    expect(Object.getPrototypeOf(parsed.frames)).toBe(Object.prototype);
    expect(spanForCamera(parsed, '__proto__')).toEqual({ cs: 2, rs: 1 });
    expect(frameForCamera(parsed, '__proto__')).toEqual({ x: 0.5, y: 0.2 });
    expect(spanForCamera(parsed, 'b')).toEqual({ cs: 1, rs: 1 });
    const again = parseLayout(serializeLayout(parsed))!;
    expect(spanForCamera(again, '__proto__')).toEqual({ cs: 2, rs: 1 });
    expect(frameForCamera(again, '__proto__')).toEqual({ x: 0.5, y: 0.2 });
    const synced = syncLayoutWithCatalog(parsed, ['b', '__proto__', 'c']);
    expect(synced.order).toEqual(['__proto__', 'b', 'c']);
    expect(spanForCamera(synced, '__proto__')).toEqual({ cs: 2, rs: 1 });
  });
});

describe('syncLayoutWithCatalog', () => {
  const base: SavedLayout = {
    v: 1,
    cols: 3,
    order: ['carport', 'porch', 'yard'],
    spans: { carport: [2, 2], porch: [1, 2] },
    frames: { porch: [0.35, 0.5] },
  };

  it('appends newly added cameras at the end in catalog order at 1×1', () => {
    const next = syncLayoutWithCatalog(base, ['yard', 'shed', 'carport', 'porch', 'gate']);
    expect(next).toEqual({
      v: 1,
      cols: 3,
      order: ['carport', 'porch', 'yard', 'shed', 'gate'],
      spans: { carport: [2, 2], porch: [1, 2] },
      frames: { porch: [0.35, 0.5] },
    });
    expect(spanForCamera(next, 'shed')).toEqual({ cs: 1, rs: 1 });
    expect(spanForCamera(next, 'gate')).toEqual({ cs: 1, rs: 1 });
  });

  it('drops removed cameras along with their span and frame', () => {
    const next = syncLayoutWithCatalog(base, ['carport', 'yard']);
    expect(next).toEqual({
      v: 1,
      cols: 3,
      order: ['carport', 'yard'],
      spans: { carport: [2, 2] },
      frames: {},
    });
  });

  it('handles simultaneous additions and removals', () => {
    const next = syncLayoutWithCatalog(base, ['driveway', 'porch', 'alley']);
    expect(next).toEqual({
      v: 1,
      cols: 3,
      order: ['porch', 'driveway', 'alley'],
      spans: { porch: [1, 2] },
      frames: { porch: [0.35, 0.5] },
    });
  });

  it('returns an equal layout when the catalog set is unchanged (preserving layout order)', () => {
    const next = syncLayoutWithCatalog(base, ['yard', 'porch', 'carport']);
    expect(next).toEqual(base);
    expect(next).not.toBe(base);
  });

  it('clears order, spans, and frames for an empty catalog', () => {
    const next = syncLayoutWithCatalog(base, []);
    expect(next).toEqual({
      v: 1,
      cols: 3,
      order: [],
      spans: {},
      frames: {},
    });
  });
});

describe('spanForCamera and frameForCamera', () => {
  it('returns saved values or defaults safely even for Object.prototype property names', () => {
    const saved: SavedLayout = {
      v: 1,
      cols: 3,
      order: ['porch', 'toString'],
      spans: { porch: [1, 2] },
      frames: { porch: [0.35, 0.5] },
    };
    expect(spanForCamera(saved, 'porch')).toEqual({ cs: 1, rs: 2 });
    expect(frameForCamera(saved, 'porch')).toEqual({ x: 0.35, y: 0.5 });
    expect(spanForCamera(saved, 'toString')).toEqual({ cs: 1, rs: 1 });
    expect(frameForCamera(saved, 'toString')).toEqual({ x: 0.5, y: 0.5 });
  });
});

describe('the picture setting in the stored record (version 2)', () => {
  const layoutData: SavedLayout = { v: 1, cols: 3, order: ['a', 'b'], spans: { a: [2, 2] }, frames: { b: [0.5, 0.1] } };

  it('reads version 1 data as Fill, with its layout', () => {
    const v1 = JSON.stringify({ v: 1, cols: 3, order: ['a', 'b'], spans: { a: [2, 2] }, frames: { b: [0.5, 0.1] } });
    expect(parsePictures(v1)).toBe('fill');
    expect(parseLayout(v1)).toEqual(layoutData);
  });

  it('is Fill when nothing is stored, the text cannot be read, or the value is not known', () => {
    expect(DEFAULT_PICTURES).toBe('fill');
    expect(parsePictures(null)).toBe('fill');
    expect(parsePictures('{not json')).toBe('fill');
    expect(parsePictures(JSON.stringify({ v: 2, pictures: 'stretch' }))).toBe('fill');
    expect(parsePictures(JSON.stringify({ v: 3, pictures: 'whole' }))).toBe('fill');
    expect(parsePictures(JSON.stringify({ v: 1, pictures: 'whole', cols: 3 }))).toBe('fill');
  });

  it('round-trips with a layout', () => {
    for (const pictures of ['fill', 'whole'] as const) {
      const text = serializeGrid(layoutData, pictures)!;
      expect(JSON.parse(text).v).toBe(GRID_VERSION);
      expect(parsePictures(text)).toBe(pictures);
      expect(parseLayout(text)).toEqual(layoutData);
    }
  });

  it('keeps Whole picture with no layout without turning Fit all into a layout', () => {
    const text = serializeGrid(null, 'whole');
    expect(text).toBe('{"v":2,"pictures":"whole"}');
    expect(parseLayout(text!)).toBeNull();
    expect(parsePictures(text)).toBe('whole');
  });

  it('stores nothing for Fit all with Fill, the default', () => {
    expect(serializeGrid(null, 'fill')).toBeNull();
  });

  it('reads a version 2 record without columns as Fit all, and one with bad columns as none', () => {
    expect(parseLayout(JSON.stringify({ v: 2, pictures: 'fill', order: ['a'] }))).toBeNull();
    expect(parseLayout(JSON.stringify({ v: 2, pictures: 'whole', cols: 9, order: ['a'] }))).toBeNull();
    expect(parsePictures(JSON.stringify({ v: 2, pictures: 'whole', cols: 9, order: ['a'] }))).toBe('whole');
  });
});
