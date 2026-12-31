// The Fill rule: the tiles take the whole grid area, 2 px apart with nothing around them, as in the
// Mac app, whose own test of it is `GridFillTests`; the shared examples are in `grid-vectors.test.ts`. A phone held
// upright does so only while no picture loses more than a third.
import { describe, expect, it } from 'vitest';
import {
  ASPECT, FILL_MIN_SHOWN, GAP, MAX_FILL_ASPECT, allowedSpan, filledCell, fitAll, layout, pack, partInView, stretched,
  type Span, type Tile,
} from '../src/ui/grid';

const ONE: Span = { cs: 1, rs: 1 };
const ones = (n: number): Span[] => Array.from({ length: n }, () => ONE);
/** The design's own layout: three columns, one 2×2, one 1×2 and eight 1×1. */
const OWNER: Span[] = [{ cs: 2, rs: 2 }, { cs: 1, rs: 2 }, ...ones(8)];

const DESKTOP = [1436, 852] as const;
const PHONE = [386, 742] as const;
const AREAS = [[900, 620], [1440, 820], [1728, 1037], [3440, 1360], [1024, 1290], [844, 340]] as const;

type Grid = { readonly mode: string; readonly width: number; readonly height: number; readonly tiles: readonly Tile[] };

/** No tile overlaps another or leaves the grid, and together with the gaps they are all of it. */
function expectFull(grid: Grid, W: number, H: number, what: string) {
  expect(grid.width, what).toBeCloseTo(W, 6);
  if (grid.mode === 'fit') expect(grid.height, what).toBeCloseTo(H, 6);
  // Each tile with a gap to its right and below: the areas add up only if nothing is empty.
  const taken = grid.tiles.reduce((sum, t) => sum + (t.w + GAP) * (t.h + GAP), 0);
  expect(taken / ((grid.width + GAP) * (grid.height + GAP)), what).toBeCloseTo(1, 6);
  for (const [k, a] of grid.tiles.entries()) {
    expect(a.x > -1e-6 && a.y > -1e-6 && a.x + a.w < grid.width + 1e-6 && a.y + a.h < grid.height + 1e-6, what).toBe(true);
    for (const b of grid.tiles.slice(k + 1)) {
      const apart = a.x + a.w + GAP < b.x + 1e-6 || b.x + b.w + GAP < a.x + 1e-6 || a.y + a.h + GAP < b.y + 1e-6 || b.y + b.h + GAP < a.y + 1e-6;
      expect(apart, what).toBe(true);
    }
  }
}

describe('Fill takes the whole area', () => {
  it.each(AREAS)('%i × %i: 1 to 16 cameras, automatic and in 1 to 6 columns', (W, H) => {
    for (let n = 1; n <= 16; n++) {
      for (const aspect of [ASPECT, 4 / 3]) expectFull(fitAll(n, W, H, { pictures: 'fill', aspects: Array(n).fill(aspect) }), W, H, `${n} at ${aspect}`);
      for (let cols = 1; cols <= 6; cols++) expectFull(layout(ones(n), cols, W, H, { pictures: 'fill' }), W, H, `${n} in ${cols} columns`);
    }
  });

  it('leaves no cell empty, but for four larger tiles round one', () => {
    const spans = [1, 2, 3].flatMap((cs) => [1, 2, 3].map((rs) => ({ cs, rs }))).filter(({ cs, rs }) => allowedSpan(cs, rs));
    let lists: Span[][] = [[]];
    let left = 0;
    for (let length = 1; length <= 4; length++) {
      lists = lists.flatMap((list) => spans.map((span) => [...list, span]));
      for (const list of lists) for (let cols = 2; cols <= 6; cols++) {
        const { placements, rows } = pack(list, cols);
        const taken = stretched(placements, cols, rows).reduce((sum, cell) => sum + cell.cs * cell.rs, 0);
        if (Math.abs(taken - cols * rows) < 1e-6) continue;
        left++;
        expect(list.length === 4 && list.every((span) => span.cs * span.rs > 1), JSON.stringify(list)).toBe(true);
      }
    }
    // As many as the Mac app's own test counts.
    expect(left).toBe(65);
    for (let cols = 2; cols <= 6; cols++) expectFull(layout(OWNER, cols, 2000, 2000, { pictures: 'fill' }), 2000, 2000, `the owner's in ${cols}`);
  });
});

describe('automatic rows in Fill', () => {
  const rows = (n: number, aspect = ASPECT) => fitAll(n, ...DESKTOP, { pictures: 'fill', aspects: Array(n).fill(aspect) }).rows;

  it('are the ones that cut least, the shorter rows first', () => {
    expect([1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => rows(n)))
      .toEqual([[1], [1, 1], [1, 2], [2, 2], [2, 3], [2, 2, 2], [2, 2, 3], [2, 3, 3], [3, 3, 3]]);
    // Side by side cuts less of two 4:3 pictures, and one above the other less of two at 16:9.
    expect(rows(2, 4 / 3)).toEqual([2]);
  });

  it('cut the same share of every picture of the same proportions', () => {
    const shown = fitAll(5, ...DESKTOP, { pictures: 'fill' }).tiles.map(({ w, h }) => Math.min(ASPECT / (w / h), w / h / ASPECT));
    for (const part of shown) expect(part).toBeCloseTo(shown[0], 9);
    expect(shown[0]).toBeCloseTo(0.79, 2);
  });

  it('scroll only when the tiles would be under 160 × 90', () => {
    for (let n = 1; n <= 40; n++) {
      const grid = fitAll(n, ...DESKTOP, { pictures: 'fill' });
      expect(grid.mode).toBe('fit');
      for (const tile of grid.tiles) expect(tile.w >= 160 - 1e-6 && tile.h >= 90 - 1e-6).toBe(true);
    }
    const many = fitAll(16, 386, 500, { pictures: 'fill' });
    expect(many.mode).toBe('scroll');
    expect(many.rows).toEqual(Array(8).fill(2));
  });
});

describe('fixed columns in Fill', () => {
  it('scroll when a cell would show under half of a picture’s height, and then show all of it', () => {
    expect(layout(ones(2), 1, ...DESKTOP, { pictures: 'fill' }).scrolls).toBeNull();
    const column = layout(ones(3), 1, ...DESKTOP, { pictures: 'fill' });
    expect(column.scrolls).toBe('flat');
    expect(column.tiles[0]).toMatchObject({ w: 1436, h: 807.75 });
    expect(layout(ones(16), 3, 844, 340, { pictures: 'fill' }).scrolls).toBe('narrow');
  });

  it('keep each tile’s own size and place in the layout however far it is stretched', () => {
    const [two, one] = layout([{ cs: 2, rs: 2 }, ONE], 3, ...DESKTOP, { pictures: 'fill' }).tiles;
    expect(two).toMatchObject({ cs: 2, rs: 2, c: 0, r: 0 });
    expect(one).toMatchObject({ cs: 1, rs: 1, c: 2, r: 0, h: 852 });
  });
});

describe('Fill on a phone held upright', () => {
  const upright = { pictures: 'fill', phoneUpright: true } as const;

  const PHONES = [PHONE, [371, 565], [426, 830]] as const;

  it('takes the whole height when that crops no picture by more than a third', () => {
    expect([3, 5, 9, 12].map((n) => fitAll(n, ...PHONE, upright).rows)).toEqual([[1, 1, 1], [1, 1, 1, 2], [1, 2, 2, 2, 2], [2, 2, 2, 2, 2, 2]]);
    for (const n of [3, 5, 9, 12]) expectFull(fitAll(n, ...PHONE, upright), ...PHONE, `${n}`);
  });

  it('fills a small phone with five and eight, which a quarter left short', () => {
    expect([5, 8].map((n) => fitAll(n, 371, 565, upright).rows)).toEqual([[1, 2, 2], [2, 2, 2, 2]]);
    for (const n of [5, 8]) expectFull(fitAll(n, 371, 565, upright), 371, 565, `${n}`);
  });

  it('shows one or two whole, as wide as the phone, and leaves the rest of the height empty', () => {
    expect(fitAll(1, ...PHONE, upright).tiles[0]).toMatchObject({ w: 386, h: 386 / ASPECT });
    expect(fitAll(2, ...PHONE, upright).height).toBeCloseTo((2 * 386) / ASPECT + GAP, 6);
  });

  it('scrolls rather than crop more than a third', () => {
    expect(fitAll(13, ...PHONE, { ...upright, aspects: Array(13).fill(4 / 3) })).toMatchObject({ mode: 'scroll', scrolls: 'fill' });
  });

  it.each(PHONES)('%i × %i: 1 to 16 cameras lose a third at most, with nothing beside a row', (W, H) => {
    for (let n = 1; n <= 16; n++) for (const aspect of [ASPECT, 4 / 3]) {
      const { tiles } = fitAll(n, W, H, { ...upright, aspects: Array(n).fill(aspect) });
      const rows = new Map<number, number>();
      for (const tile of tiles) {
        expect(partInView(tile, aspect), `${n}`).toBeGreaterThanOrEqual(FILL_MIN_SHOWN - 1e-9);
        rows.set(tile.y, (rows.get(tile.y) ?? -GAP) + tile.w + GAP);
      }
      for (const width of rows.values()) expect(width, `${n}`).toBeCloseTo(W, 6);
    }
  });

  it('lays out chosen columns the same way', () => {
    expectFull(layout(ones(3), 1, ...PHONE, upright), ...PHONE, 'three in one column');
    expectFull(layout(ones(12), 2, ...PHONE, upright), ...PHONE, 'twelve in two');
    expect(layout(ones(6), 2, ...PHONE, upright).height).toBeLessThan(400);
  });

  it('scrolls one column of six at the crop limit', () => {
    const column = layout(ones(6), 1, ...PHONE, upright);
    expect(column.scrolls).toBe('fill');
    expect(column.cell.w).toBeCloseTo(386, 9);
    expect(column.cell.h).toBeCloseTo(386 / MAX_FILL_ASPECT, 9);
  });

  it.each([
    // [what, full, h, H, w, h]
    ['already full width at 16:9: unchanged', 477.33, 268.5, 852, 477.33, 268.5],
    ['wider within the limit: the height kept', 477.33, 211.5, 852, 477.33, 211.5],
    ['wider than the limit: taller, to the limit', 1436, 425, 852, 1436, 1436 / MAX_FILL_ASPECT],
    ['the limit taller than the area: as tall as the area, as wide as the limit lets it', 4000, 1392, 1392, 1392 * MAX_FILL_ASPECT, 1392],
  ] as const)('a cell %s', (_what, full, h, H, w, expectedH) => {
    const cell = filledCell(full, h, H);
    expect(cell.w).toBeCloseTo(w, 6);
    expect(cell.h).toBeCloseTo(expectedH, 6);
  });
});

it('Whole is laid out as with no setting at all, whatever the pictures’ proportions', () => {
  for (const [W, H] of [...AREAS, DESKTOP, PHONE]) {
    for (let n = 1; n <= 16; n++) expect(fitAll(n, W, H, { pictures: 'whole', aspects: Array(n).fill(1), phoneUpright: W < H })).toEqual(fitAll(n, W, H));
    expect(layout(OWNER, 3, W, H, { pictures: 'whole' })).toEqual(layout(OWNER, 3, W, H));
  }
});
