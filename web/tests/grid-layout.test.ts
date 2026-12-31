import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  allowedSpan,
  clampSpan,
  effectiveCols,
  layout,
  pack,
  spanChoice,
  type LayoutResult,
  type LayoutTile,
  type Span,
} from '../src/ui/grid';

interface RefPlacement {
  i: number;
  c: number;
  r: number;
  cs: number;
  rs: number;
}

interface RefLayoutTile {
  i: number;
  x: number;
  y: number;
  w: number;
  h: number;
  cs: number;
  rs: number;
  c: number;
  r: number;
}

interface RefLayoutResult {
  mode: 'fit' | 'scroll';
  cols: number;
  asked: number;
  cell: { w: number; h: number };
  rowsUsed: number;
  tiles: RefLayoutTile[];
  width: number;
  height: number;
  smallest: number;
}

interface RefGridfit {
  allowedSpan(cs: number, rs: number): boolean;
  clampSpan(span: Span, cols: number): { cs: number; rs: number };
  pack(spans: readonly Span[], cols: number): { placements: RefPlacement[]; rows: number };
  effectiveCols(cols: number, W: number, o?: { gap?: number; minW?: number }): number;
  layout(
    spans: readonly Span[],
    cols: number,
    W: number,
    H: number,
    o?: { gap?: number; minW?: number },
  ): RefLayoutResult;
}

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ref = require(path.resolve(__dirname, 'reference/gridfit.cjs')) as RefGridfit;

const EPS = 1e-6;

/** Same 45 window/grid-area sizes from 280×160 to 2560×1440 used in the Fit-all sweep. */
const WINDOWS: readonly (readonly [number, number])[] = [
  [280, 160],
  [280, 500],
  [320, 568],
  [321, 600],
  [322, 600],
  [360, 640],
  [375, 667],
  [386, 700],
  [386, 740],
  [386, 742],
  [390, 844],
  [414, 896],
  [480, 320],
  [483, 700],
  [484, 700],
  [540, 960],
  [600, 400],
  [600, 900],
  [640, 360],
  [646, 500],
  [700, 500],
  [720, 1080],
  [768, 1024],
  [800, 600],
  [808, 450],
  [840, 342],
  [840, 350],
  [844, 390],
  [900, 900],
  [970, 600],
  [1020, 720],
  [1024, 768],
  [1152, 648],
  [1280, 720],
  [1280, 800],
  [1366, 768],
  [1436, 595],
  [1436, 852],
  [1440, 900],
  [1600, 900],
  [1680, 1050],
  [1920, 1080],
  [2048, 1152],
  [2560, 1080],
  [2560, 1440],
];

const s = (cs: number, rs: number): Span => ({ cs, rs });
const ones = (count: number): Span[] => Array.from({ length: count }, () => s(1, 1));

/** The owner's arrangement: one 2×2, one 1×2, eight 1×1. */
const OWNER_SPANS: readonly Span[] = [s(2, 2), s(1, 2), ...ones(8)];

/** Owner's arrangement plus 22 other mixes of allowed and disallowed (1×3, 3×1) spans. */
const SPAN_MIXES: readonly { readonly name: string; readonly spans: readonly Span[] }[] = [
  { name: 'owner (2×2, 1×2, eight 1×1)', spans: OWNER_SPANS },
  { name: 'empty', spans: [] },
  { name: 'single 1×1', spans: [s(1, 1)] },
  { name: 'single 2×2', spans: [s(2, 2)] },
  { name: 'single 3×3', spans: [s(3, 3)] },
  { name: 'single disallowed 1×3', spans: [s(1, 3)] },
  { name: 'single disallowed 3×1', spans: [s(3, 1)] },
  { name: 'all 1×1 (10 tiles)', spans: ones(10) },
  { name: 'two 2×1 and four 1×1', spans: [s(2, 1), s(2, 1), ...ones(4)] },
  { name: 'two 1×2 and five 1×1', spans: [s(1, 2), s(1, 2), ...ones(5)] },
  { name: '3×2 hero plus six 1×1', spans: [s(3, 2), ...ones(6)] },
  { name: '2×3 tower plus six 1×1', spans: [s(2, 3), ...ones(6)] },
  { name: '3×3 centerpiece plus seven 1×1', spans: [s(3, 3), ...ones(7)] },
  { name: 'spanned interleaved after 1×1s', spans: [s(1, 1), s(2, 2), s(1, 1), s(1, 2), s(2, 1), s(1, 1)] },
  { name: 'all seven allowed spans', spans: [s(1, 1), s(1, 2), s(2, 1), s(2, 2), s(2, 3), s(3, 2), s(3, 3)] },
  { name: 'spanned only (no 1×1 tiles)', spans: [s(2, 1), s(2, 1), s(1, 2), s(2, 2)] },
  { name: 'three 2×1 plus one 1×1', spans: [s(2, 1), s(2, 1), s(2, 1), s(1, 1)] },
  { name: 'disallowed 1×3 and 3×1 with 1×1s', spans: [s(1, 3), s(3, 1), ...ones(6)] },
  { name: 'disallowed mixed with allowed', spans: [s(3, 1), s(2, 2), s(1, 3), s(3, 2), s(1, 2), ...ones(4)] },
  { name: 'two 3×3 plus 2×3 and 3×2', spans: [s(3, 3), s(3, 3), s(2, 3), s(3, 2), ...ones(3)] },
  { name: 'tall staircase (2×3, 1×2, 1×3, 2×2)', spans: [s(2, 3), s(1, 2), s(1, 3), s(2, 2), ...ones(5)] },
  { name: 'wide strip (3×1, 2×1, 3×2, 2×1)', spans: [s(3, 1), s(2, 1), s(3, 2), s(2, 1), ...ones(5)] },
  { name: '24 cameras mixed', spans: [s(3, 3), s(2, 2), s(3, 2), s(2, 3), s(1, 2), s(2, 1), s(1, 3), s(3, 1), ...ones(16)] },
];

function expectClose(actual: number, expected: number, label: string): void {
  expect(Math.abs(actual - expected), `${label}: ${actual} vs ${expected}`).toBeLessThanOrEqual(EPS);
}

function expectLayoutTileMatch(actual: LayoutTile, expected: RefLayoutTile, label: string): void {
  expect(actual.i, `${label}.i`).toBe(expected.i);
  expect(actual.c, `${label}.c`).toBe(expected.c);
  expect(actual.r, `${label}.r`).toBe(expected.r);
  expect(actual.cs, `${label}.cs`).toBe(expected.cs);
  expect(actual.rs, `${label}.rs`).toBe(expected.rs);
  expectClose(actual.x, expected.x, `${label}.x`);
  expectClose(actual.y, expected.y, `${label}.y`);
  expectClose(actual.w, expected.w, `${label}.w`);
  expectClose(actual.h, expected.h, `${label}.h`);
}

function expectLayoutMatch(actual: LayoutResult, expected: RefLayoutResult, label: string): void {
  expect(actual.mode, `${label}.mode`).toBe(expected.mode);
  expect(actual.cols, `${label}.cols`).toBe(expected.cols);
  expect(actual.asked, `${label}.asked`).toBe(expected.asked);
  expect(actual.rowsUsed, `${label}.rowsUsed`).toBe(expected.rowsUsed);
  expectClose(actual.cell.w, expected.cell.w, `${label}.cell.w`);
  expectClose(actual.cell.h, expected.cell.h, `${label}.cell.h`);
  expectClose(actual.width, expected.width, `${label}.width`);
  expectClose(actual.height, expected.height, `${label}.height`);
  expectClose(actual.smallest, expected.smallest, `${label}.smallest`);
  expect(actual.tiles.length, `${label}.tiles.length`).toBe(expected.tiles.length);
  for (let i = 0; i < actual.tiles.length; i++) {
    expectLayoutTileMatch(actual.tiles[i], expected.tiles[i], `${label}.tiles[${i}]`);
  }
}

describe('allowedSpan', () => {
  it('matches the full 3×3 table', () => {
    const table: readonly (readonly [number, number, boolean])[] = [
      [1, 1, true],
      [1, 2, true],
      [1, 3, false],
      [2, 1, true],
      [2, 2, true],
      [2, 3, true],
      [3, 1, false],
      [3, 2, true],
      [3, 3, true],
    ];
    for (const [cs, rs, expected] of table) {
      expect(allowedSpan(cs, rs), `${cs}×${rs}`).toBe(expected);
      expect(allowedSpan(cs, rs), `ref ${cs}×${rs}`).toBe(ref.allowedSpan(cs, rs));
    }
  });

  it('rejects out-of-range and non-integer spans', () => {
    expect(allowedSpan(0, 1)).toBe(false);
    expect(allowedSpan(1, 0)).toBe(false);
    expect(allowedSpan(-1, 1)).toBe(false);
    expect(allowedSpan(4, 2)).toBe(false);
    expect(allowedSpan(2, 4)).toBe(false);
    expect(allowedSpan(4, 4)).toBe(false);
    expect(allowedSpan(1.5, 1)).toBe(false);
    expect(allowedSpan(1, 1.5)).toBe(false);
    expect(allowedSpan(NaN, 1)).toBe(false);
    expect(allowedSpan(Infinity, 1)).toBe(false);
  });
});

describe('spanChoice (what the size picker can offer)', () => {
  it('gives the reason for every cell of the 3×3 picker at 1, 2 and 3 columns', () => {
    const ok = { available: true };
    const half = { available: false, reason: 'under-half' };
    const needs = (columns: number) => ({ available: false, reason: 'needs-columns', columns });
    // rows: cs = 1, 2, 3; columns of each row: rs = 1, 2, 3
    const table: Record<number, unknown[][]> = {
      1: [[ok, needs(2), half], [needs(2), needs(2), needs(2)], [half, needs(3), needs(3)]],
      2: [[ok, ok, half], [ok, ok, ok], [half, needs(3), needs(3)]],
      3: [[ok, ok, half], [ok, ok, ok], [half, ok, ok]],
    };
    for (const cols of [1, 2, 3]) {
      for (let cs = 1; cs <= 3; cs++) {
        for (let rs = 1; rs <= 3; rs++) {
          expect(spanChoice(cs, rs, cols), `${cs}×${rs} at ${cols} columns`).toEqual(table[cols][cs - 1][rs - 1]);
        }
      }
    }
  });

  it('agrees with clampSpan: a span is available exactly when clamping leaves it alone', () => {
    for (let cols = 1; cols <= 6; cols++) {
      for (let cs = 1; cs <= 3; cs++) {
        for (let rs = 1; rs <= 3; rs++) {
          if (!allowedSpan(cs, rs)) continue;
          const kept = clampSpan({ cs, rs }, cols);
          expect(spanChoice(cs, rs, cols).available, `${cs}×${rs} at ${cols}`).toBe(kept.cs === cs && kept.rs === rs);
        }
      }
    }
  });
});

describe('clampSpan', () => {
  it('clamps every allowed span at 1, 2, and 3 columns', () => {
    const cases: readonly (readonly [Span, number, Span])[] = [
      // 1 column: every tile is 1×1.
      [s(1, 1), 1, s(1, 1)],
      [s(1, 2), 1, s(1, 1)],
      [s(2, 1), 1, s(1, 1)],
      [s(2, 2), 1, s(1, 1)],
      [s(2, 3), 1, s(1, 1)],
      [s(3, 2), 1, s(1, 1)],
      [s(3, 3), 1, s(1, 1)],
      // 2 columns: 3×2 -> 2×1 (round(4/3) = 1), 3×3 -> 2×2 (round(6/3) = 2), others unchanged.
      [s(1, 1), 2, s(1, 1)],
      [s(1, 2), 2, s(1, 2)],
      [s(2, 1), 2, s(2, 1)],
      [s(2, 2), 2, s(2, 2)],
      [s(2, 3), 2, s(2, 3)],
      [s(3, 2), 2, s(2, 1)],
      [s(3, 3), 2, s(2, 2)],
      // 3 columns: every allowed span fits as-is.
      [s(1, 1), 3, s(1, 1)],
      [s(1, 2), 3, s(1, 2)],
      [s(2, 1), 3, s(2, 1)],
      [s(2, 2), 3, s(2, 2)],
      [s(2, 3), 3, s(2, 3)],
      [s(3, 2), 3, s(3, 2)],
      [s(3, 3), 3, s(3, 3)],
    ];

    for (const [span, cols, expected] of cases) {
      expect(clampSpan(span, cols), `${span.cs}×${span.rs} @ ${cols} cols`).toEqual(expected);
      expect(clampSpan(span, cols)).toEqual(ref.clampSpan(span, cols));
    }
  });

  it('brings disallowed 1×3 and 3×1 spans into the allowed set', () => {
    expect(clampSpan(s(1, 3), 1)).toEqual(s(1, 1));
    expect(clampSpan(s(1, 3), 2)).toEqual(s(1, 2));
    expect(clampSpan(s(1, 3), 3)).toEqual(s(1, 2));
    expect(clampSpan(s(3, 1), 1)).toEqual(s(1, 1));
    expect(clampSpan(s(3, 1), 2)).toEqual(s(2, 1));
    expect(clampSpan(s(3, 1), 3)).toEqual(s(3, 2));

    for (const span of [s(1, 3), s(3, 1)]) {
      for (let cols = 1; cols <= 6; cols++) {
        const clamped = clampSpan(span, cols);
        expect(clamped).toEqual(ref.clampSpan(span, cols));
        expect(allowedSpan(clamped.cs, clamped.rs)).toBe(true);
      }
    }
  });
});

describe('device layout against reference gridfit.js', () => {
  it('matches effectiveCols across 1..6 columns at 45 window sizes', () => {
    for (const [W] of WINDOWS) {
      for (let cols = 1; cols <= 6; cols++) {
        expect(effectiveCols(cols, W)).toBe(ref.effectiveCols(cols, W));
      }
    }
  });

  it('matches pack across all 23 span mixes and 1..6 columns', () => {
    expect(SPAN_MIXES.length).toBeGreaterThanOrEqual(21);
    for (const mix of SPAN_MIXES) {
      for (let cols = 1; cols <= 6; cols++) {
        expect(pack(mix.spans, cols), `pack(${mix.name}, ${cols})`).toEqual(
          ref.pack(mix.spans, cols),
        );
      }
    }
  });

  it('matches layout across 23 span mixes, 1..6 columns, and 45 window sizes', () => {
    expect(WINDOWS.length).toBeGreaterThanOrEqual(40);
    for (const mix of SPAN_MIXES) {
      for (let cols = 1; cols <= 6; cols++) {
        for (const [W, H] of WINDOWS) {
          const actual = layout(mix.spans, cols, W, H);
          const expected = ref.layout(mix.spans, cols, W, H);
          expectLayoutMatch(actual, expected, `layout(${mix.name}, ${cols}, ${W}, ${H})`);
        }
      }
    }
  });
});

describe('device layout against worked numbers', () => {
  it('owner layout (3 cols, 2×2 + 1×2 + eight 1×1) at 1436×852', () => {
    const res = layout(OWNER_SPANS, 3, 1436, 852);
    expect(res.mode).toBe('fit');
    expect(res.cols).toBe(3);
    expect(res.asked).toBe(3);
    expect(res.rowsUsed).toBe(5);
    expect(Math.round(res.cell.w)).toBe(300);
    expect(Math.round(res.cell.h)).toBe(169);
    expect(Math.round(res.width)).toBe(904);

    const tile2x2 = res.tiles[0];
    expect(tile2x2.cs).toBe(2);
    expect(tile2x2.rs).toBe(2);
    expect(Math.round(tile2x2.w)).toBe(602);
    expect(Math.round(tile2x2.h)).toBe(340);

    const tile1x2 = res.tiles[1];
    expect(tile1x2.cs).toBe(1);
    expect(tile1x2.rs).toBe(2);
    expect(Math.round(tile1x2.w)).toBe(300);
    expect(Math.round(tile1x2.h)).toBe(340);
  });

  it('owner 3-column layout at 386×740 narrows to 2 columns with full-width 2×2 and tall 1×2', () => {
    const res = layout(OWNER_SPANS, 3, 386, 740);
    expect(res.mode).toBe('fit');
    expect(res.cols).toBe(2);
    expect(res.asked).toBe(3);

    const tile2x2 = res.tiles[0];
    expect(tile2x2.cs).toBe(2);
    expect(tile2x2.rs).toBe(2);
    expect(Math.round(tile2x2.w)).toBe(372);
    expect(Math.round(tile2x2.h)).toBe(210);
    expectClose(tile2x2.w, res.width, '2×2 width equals grid width');

    const tile1x2 = res.tiles[1];
    expect(tile1x2.cs).toBe(1);
    expect(tile1x2.rs).toBe(2);
    expect(Math.round(tile1x2.w)).toBe(185);
    expect(Math.round(tile1x2.h)).toBe(210);
  });

  it('any layout in one column has every tile 1×1', () => {
    for (const mix of SPAN_MIXES) {
      const res = layout(mix.spans, 1, 1436, 852);
      expect(res.cols).toBe(1);
      for (const tile of res.tiles) {
        expect(tile.cs).toBe(1);
        expect(tile.rs).toBe(1);
      }
    }
  });
});

describe('device layout: more written cases', () => {
  it('fits the window whenever the mode says fit', () => {
    for (const mix of SPAN_MIXES) {
      for (let cols = 1; cols <= 6; cols++) {
        for (const [W, H] of WINDOWS) {
          const res = layout(mix.spans, cols, W, H);
          if (res.mode !== 'fit') continue;
          expect(res.width, `${mix.name} ${cols} ${W}×${H} width`).toBeLessThanOrEqual(W + EPS);
          expect(res.height, `${mix.name} ${cols} ${W}×${H} height`).toBeLessThanOrEqual(H + EPS);
        }
      }
    }
  });

  it('can leave an empty cell above a later tile when no 1×1 is left to fill it (the design sentence was corrected)', () => {
    // 2 columns: the 1×2 takes column 0 of rows 0-1, the 2×1 needs a whole row so goes to row 2,
    // the single 1×1 fills (0, 1), and (1, 1) stays empty with a tile drawn below it.
    const { placements, rows } = pack([{ cs: 1, rs: 2 }, { cs: 2, rs: 1 }, { cs: 1, rs: 1 }], 2);
    expect(rows).toBe(3);
    expect(placements).toEqual([
      { i: 0, c: 0, r: 0, cs: 1, rs: 2 },
      { i: 1, c: 0, r: 2, cs: 2, rs: 1 },
      { i: 2, c: 1, r: 0, cs: 1, rs: 1 },
    ]);
  });
});

describe('device layout properties over the sweep', () => {
  it('enforces non-overlap, bounds, allowed clamped spans, and no tile wider than the window', () => {
    for (const mix of SPAN_MIXES) {
      for (let cols = 1; cols <= 6; cols++) {
        for (const [W, H] of WINDOWS) {
          const res = layout(mix.spans, cols, W, H);
          expect(res.tiles.length).toBe(mix.spans.length);
          for (let i = 0; i < res.tiles.length; i++) {
            const a = res.tiles[i];
            expect(allowedSpan(a.cs, a.rs)).toBe(true);
            expect(a.w).toBeLessThanOrEqual(W + EPS);
            expect(a.x).toBeGreaterThanOrEqual(-EPS);
            expect(a.y).toBeGreaterThanOrEqual(-EPS);
            expect(a.x + a.w).toBeLessThanOrEqual(res.width + EPS);
            expect(a.y + a.h).toBeLessThanOrEqual(res.height + EPS);
            for (let j = i + 1; j < res.tiles.length; j++) {
              const b = res.tiles[j];
              const overlaps =
                a.x < b.x + b.w - EPS &&
                b.x < a.x + a.w - EPS &&
                a.y < b.y + b.h - EPS &&
                b.y < a.y + a.h - EPS;
              expect(
                overlaps,
                `overlap in layout(${mix.name}, ${cols}, ${W}, ${H}) between ${i} and ${j}`,
              ).toBe(false);
            }
          }
        }
      }
    }
  });

  /**
   * Exact packing gap invariant tested across every span mix and column count 1..6:
   * 1. When at least one tile clamps to 1×1: let `(rLast, cLast)` be the position of the last 1×1 tile
   *    placed in packing order (which is the last tile placed overall, because spanned tiles go first and
   *    1×1 tiles go last in input order). Every grid cell `(r, c)` before `(rLast, cLast)` in row-major
   *    order (`r < rLast || (r === rLast && c < cLast)`) is occupied — so gaps exist only after
   *    `(rLast, cLast)`, and in particular only at rows `r >= rLast` (after the last placed tile's row begins).
   * 2. For every layout (including layouts with zero 1×1 tiles, where a 1-column hole can precede a
   *    wider spanned tile): replaying placements in packing order (spanned first in input order, then
   *    1×1 in input order), no tile could have fit at any earlier row-major cell `(r, c)`.
   */
  it('leaves gaps only after the last placed 1×1 tile and satisfies first-fit optimality', () => {
    for (const mix of SPAN_MIXES) {
      for (let cols = 1; cols <= 6; cols++) {
        const { placements, rows } = pack(mix.spans, cols);
        const grid: boolean[][] = Array.from({ length: rows }, () =>
          Array.from({ length: cols }, () => false),
        );
        for (const p of placements) {
          for (let r = p.r; r < p.r + p.rs; r++) {
            for (let c = p.c; c < p.c + p.cs; c++) {
              expect(grid[r][c], `cell overlap at (${r},${c})`).toBe(false);
              grid[r][c] = true;
            }
          }
        }

        // Packing order: spanned tiles in input index order, then 1×1 tiles in input index order.
        const packingOrder = [
          ...placements.filter((p) => p.cs * p.rs > 1),
          ...placements.filter((p) => p.cs * p.rs === 1),
        ];

        // Property 1: when at least one 1×1 tile is present, no gap exists before the last placed tile.
        const lastPlaced = packingOrder[packingOrder.length - 1];
        if (lastPlaced && lastPlaced.cs === 1 && lastPlaced.rs === 1) {
          for (let r = 0; r < rows; r++) {
            for (let c = 0; c < cols; c++) {
              if (!grid[r][c]) {
                const afterLast =
                  r > lastPlaced.r || (r === lastPlaced.r && c > lastPlaced.c);
                expect(
                  afterLast,
                  `gap at (${r},${c}) before last placed tile (${lastPlaced.r},${lastPlaced.c}) in ${mix.name} @ ${cols} cols`,
                ).toBe(true);
              }
            }
          }
        }

        // Property 2: first-fit optimality in packing order (covers spanned-only layouts too).
        const replay: boolean[][] = Array.from({ length: rows }, () =>
          Array.from({ length: cols }, () => false),
        );
        const fitsIn = (r0: number, c0: number, cs: number, rs: number) => {
          if (c0 + cs > cols || r0 + rs > rows) return false;
          for (let r = r0; r < r0 + rs; r++) {
            for (let c = c0; c < c0 + cs; c++) {
              if (replay[r][c]) return false;
            }
          }
          return true;
        };
        for (const p of packingOrder) {
          for (let r = 0; r <= p.r; r++) {
            const cLimit = r === p.r ? p.c : cols;
            for (let c = 0; c < cLimit; c++) {
              expect(
                fitsIn(r, c, p.cs, p.rs),
                `tile ${p.i} (${p.cs}×${p.rs}) could have fit earlier at (${r},${c}) before (${p.r},${p.c})`,
              ).toBe(false);
            }
          }
          for (let r = p.r; r < p.r + p.rs; r++) {
            for (let c = p.c; c < p.c + p.cs; c++) replay[r][c] = true;
          }
        }
      }
    }
  });
});
