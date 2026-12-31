import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  ASPECT,
  GAP,
  MAX_COLS,
  MAX_SPAN,
  MIN_W,
  columnsFromFitAll,
  fitAll,
  rowCounts,
  scrollFallback,
  type FitAllResult,
  type Tile,
} from '../src/ui/grid';

interface RefTile {
  i: number;
  x: number;
  y: number;
  w: number;
  h: number;
  cs: number;
  rs: number;
}

interface RefFitAllResult {
  mode: 'fit' | 'scroll';
  cols?: number;
  rows: number[];
  tiles: RefTile[];
  width: number;
  height: number;
  smallest: number;
  largest: number;
  area: number;
}

interface RefGridfit {
  ASPECT: number;
  GAP: number;
  MIN_W: number;
  MAX_SPAN: number;
  MAX_COLS: number;
  rowCounts(n: number, r: number): number[];
  fitAll(n: number, W: number, H: number, o?: { gap?: number; minW?: number }): RefFitAllResult;
  scrollFallback(
    n: number,
    W: number,
    o?: { gap?: number; minW?: number },
    H?: number,
  ): RefFitAllResult;
}

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ref = require(path.resolve(__dirname, 'reference/gridfit.cjs')) as RefGridfit;

const EPS = 1e-6;

/** 45 window/grid-area sizes from 280×160 to 2560×1440, including all design & brief check sizes. */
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

function expectClose(actual: number, expected: number, label: string): void {
  expect(Math.abs(actual - expected), `${label}: ${actual} vs ${expected}`).toBeLessThanOrEqual(EPS);
}

function expectTileMatch(actual: Tile, expected: RefTile, label: string): void {
  expect(actual.i, `${label}.i`).toBe(expected.i);
  expect(actual.cs, `${label}.cs`).toBe(expected.cs);
  expect(actual.rs, `${label}.rs`).toBe(expected.rs);
  expectClose(actual.x, expected.x, `${label}.x`);
  expectClose(actual.y, expected.y, `${label}.y`);
  expectClose(actual.w, expected.w, `${label}.w`);
  expectClose(actual.h, expected.h, `${label}.h`);
}

function expectFitAllMatch(actual: FitAllResult, expected: RefFitAllResult, label: string): void {
  expect(actual.mode, `${label}.mode`).toBe(expected.mode);
  if (actual.mode === 'scroll') {
    expect(actual.cols, `${label}.cols`).toBe(expected.cols);
  } else {
    expect(expected.cols, `${label}.cols`).toBeUndefined();
  }
  expect(actual.rows, `${label}.rows`).toEqual(expected.rows);
  expectClose(actual.width, expected.width, `${label}.width`);
  expectClose(actual.height, expected.height, `${label}.height`);
  expectClose(actual.smallest, expected.smallest, `${label}.smallest`);
  expectClose(actual.largest, expected.largest, `${label}.largest`);
  expectClose(actual.area, expected.area, `${label}.area`);
  expect(actual.tiles.length, `${label}.tiles.length`).toBe(expected.tiles.length);
  for (let i = 0; i < actual.tiles.length; i++) {
    expectTileMatch(actual.tiles[i], expected.tiles[i], `${label}.tiles[${i}]`);
  }
}

describe('grid constants', () => {
  it('match the design specification and reference gridfit.js', () => {
    expect(ASPECT).toBe(16 / 9);
    expect(GAP).toBe(2);
    expect(MIN_W).toBe(160);
    expect(MAX_SPAN).toBe(3);
    expect(MAX_COLS).toBe(6);

    expect(ASPECT).toBe(ref.ASPECT);
    expect(GAP).toBe(ref.GAP);
    expect(MIN_W).toBe(ref.MIN_W);
    expect(MAX_SPAN).toBe(ref.MAX_SPAN);
    expect(MAX_COLS).toBe(ref.MAX_COLS);
  });
});

describe('fitAll against reference gridfit.js', () => {
  it('matches rowCounts for 0..24 cameras and 1..24 rows', () => {
    for (let n = 0; n <= 24; n++) {
      for (let r = 1; r <= Math.max(1, n); r++) {
        expect(rowCounts(n, r)).toEqual(ref.rowCounts(n, r));
      }
    }
  });

  it('matches fitAll across 0..24 cameras at 45 window sizes', () => {
    expect(WINDOWS.length).toBeGreaterThanOrEqual(40);
    for (const [W, H] of WINDOWS) {
      for (let n = 0; n <= 24; n++) {
        const actual = fitAll(n, W, H);
        const expected = ref.fitAll(n, W, H);
        expectFitAllMatch(actual, expected, `fitAll(${n}, ${W}, ${H})`);
      }
    }
  });

  it('matches scrollFallback across 1..24 cameras at 45 window sizes', () => {
    for (const [W, H] of WINDOWS) {
      for (let n = 1; n <= 24; n++) {
        const actual = scrollFallback(n, W, {}, H);
        const expected = ref.scrollFallback(n, W, {}, H);
        expectFitAllMatch(actual, expected, `scrollFallback(${n}, ${W}, {}, ${H})`);
      }
    }
  });
});

describe('fitAll against design document numbers', () => {
  // Desktop 1440×900 (grid area 1436×852), 1 to 16 cameras.
  const desktopTable: readonly {
    n: number;
    rows: readonly number[];
    topW: number;
    topH: number;
    bottomW: number;
    bottomH: number;
    coveragePct: number;
  }[] = [
    { n: 1, rows: [1], topW: 1436, topH: 808, bottomW: 1436, bottomH: 808, coveragePct: 95 },
    { n: 2, rows: [1, 1], topW: 756, topH: 425, bottomW: 756, bottomH: 425, coveragePct: 52 },
    { n: 3, rows: [1, 2], topW: 794, topH: 447, bottomW: 717, bottomH: 403, coveragePct: 76 },
    { n: 4, rows: [2, 2], topW: 717, topH: 403, bottomW: 717, bottomH: 403, coveragePct: 95 },
    { n: 5, rows: [2, 3], topW: 717, topH: 403, bottomW: 477, bottomH: 269, coveragePct: 79 },
    { n: 6, rows: [2, 2, 2], topW: 503, topH: 283, bottomW: 503, bottomH: 283, coveragePct: 70 },
    { n: 7, rows: [2, 2, 3], topW: 515, topH: 290, bottomW: 477, bottomH: 269, coveragePct: 80 },
    { n: 8, rows: [2, 3, 3], topW: 553, topH: 311, bottomW: 477, bottomH: 269, coveragePct: 91 },
    { n: 9, rows: [3, 3, 3], topW: 477, topH: 269, bottomW: 477, bottomH: 269, coveragePct: 94 },
    { n: 10, rows: [3, 3, 4], topW: 477, topH: 269, bottomW: 358, bottomH: 201, coveragePct: 86 },
    { n: 11, rows: [3, 4, 4], topW: 477, topH: 269, bottomW: 358, bottomH: 201, coveragePct: 78 },
    { n: 12, rows: [3, 3, 3, 3], topW: 376, topH: 212, bottomW: 376, bottomH: 212, coveragePct: 78 },
    { n: 13, rows: [3, 3, 3, 4], topW: 382, topH: 215, bottomW: 358, bottomH: 201, coveragePct: 84 },
    { n: 14, rows: [3, 3, 4, 4], topW: 395, topH: 222, bottomW: 358, bottomH: 201, coveragePct: 90 },
    { n: 15, rows: [3, 4, 4, 4], topW: 432, topH: 243, bottomW: 358, bottomH: 201, coveragePct: 96 },
    { n: 16, rows: [4, 4, 4, 4], topW: 358, topH: 201, bottomW: 358, bottomH: 201, coveragePct: 94 },
  ];

  it.each(desktopTable)(
    '1436×852 with $n camera(s): rows $rows, $topW×$topH / $bottomW×$bottomH ($coveragePct%)',
    ({ n, rows, topW, topH, bottomW, bottomH, coveragePct }) => {
      const res = fitAll(n, 1436, 852);
      expect(res.mode).toBe('fit');
      expect(res.rows).toEqual(rows);
      const first = res.tiles[0];
      const last = res.tiles[res.tiles.length - 1];
      expect(Math.round(first.w)).toBe(topW);
      expect(Math.round(first.h)).toBe(topH);
      expect(Math.round(last.w)).toBe(bottomW);
      expect(Math.round(last.h)).toBe(bottomH);
      expect(Math.round((res.area / (1436 * 852)) * 100)).toBe(coveragePct);
    },
  );

  it('10 cameras at 1436×595 gives 4·3·3 at 350 px', () => {
    const res = fitAll(10, 1436, 595);
    expect(res.mode).toBe('fit');
    expect(res.rows).toEqual([4, 3, 3]);
    expect(Math.round(res.smallest)).toBe(350);
    expect(Math.round(res.largest)).toBe(350);
  });

  it('16 cameras at 840×350 scroll in five columns (5·5·5·1, tiles 166 px wide)', () => {
    const res = fitAll(16, 840, 350);
    expect(res.mode).toBe('scroll');
    if (res.mode !== 'scroll') throw new Error('expected scroll mode');
    expect(res.cols).toBe(5);
    expect(res.rows).toEqual([5, 5, 5, 1]);
    expect(Math.round(res.smallest)).toBe(166);
    expect(Math.round(res.largest)).toBe(166);
  });

  it('16 cameras at 386×700 scroll in two columns of 192 px tiles while 14 still fit', () => {
    const res16 = fitAll(16, 386, 700);
    expect(res16.mode).toBe('scroll');
    if (res16.mode !== 'scroll') throw new Error('expected scroll mode');
    expect(res16.cols).toBe(2);
    expect(Math.round(res16.smallest)).toBe(192);

    const res14 = fitAll(14, 386, 700);
    expect(res14.mode).toBe('fit');
  });
});

describe('fitAll: more written cases', () => {
  it('10 cameras on a tablet (grid area 1020×720) give 3·3·2·2 at 317 px', () => {
    const res = fitAll(10, 1020, 720);
    expect(res.mode).toBe('fit');
    expect(res.rows).toEqual([3, 3, 2, 2]);
    expect(Math.round(res.smallest)).toBe(317);
    expect(Math.round(res.largest)).toBe(317);
  });

  it('10 cameras on a phone in portrait (grid area 386×742) give 1·1·2·2·2·2 at 192 to 267 px', () => {
    const res = fitAll(10, 386, 742);
    expect(res.mode).toBe('fit');
    expect(res.rows).toEqual([1, 1, 2, 2, 2, 2]);
    expect(Math.round(res.smallest)).toBe(192);
    expect(Math.round(res.largest)).toBe(267);
  });

  it('15 and 16 cameras still fit a phone in portrait at 386×742, in rows of two at 162 px', () => {
    for (const [n, rows] of [[15, [2, 2, 2, 2, 2, 2, 2, 1]], [16, [2, 2, 2, 2, 2, 2, 2, 2]]] as const) {
      const res = fitAll(n, 386, 742);
      expect(res.mode).toBe('fit');
      expect(res.rows).toEqual(rows);
      expect(Math.round(res.smallest)).toBe(162);
      expect(res.height).toBeLessThanOrEqual(742 + 1e-6);
    }
  });
});

describe('fitAll properties over the sweep', () => {
  it('enforces non-overlap, bounds, 16:9 ratio, minimum width, and window fit', () => {
    for (const [W, H] of WINDOWS) {
      for (let n = 0; n <= 24; n++) {
        const res = fitAll(n, W, H);
        expect(res.tiles.length).toBe(n);
        if (res.mode === 'fit') {
          expect(res.width).toBeLessThanOrEqual(W + EPS);
          expect(res.height).toBeLessThanOrEqual(H + EPS);
        }
        for (let i = 0; i < res.tiles.length; i++) {
          const a = res.tiles[i];
          // Inside reported width and height.
          expect(a.x).toBeGreaterThanOrEqual(-EPS);
          expect(a.y).toBeGreaterThanOrEqual(-EPS);
          expect(a.x + a.w).toBeLessThanOrEqual(res.width + EPS);
          expect(a.y + a.h).toBeLessThanOrEqual(res.height + EPS);
          // 16:9 proportions and at least 160 px wide.
          expect(Math.abs(a.w / a.h - 16 / 9)).toBeLessThanOrEqual(EPS);
          expect(a.w).toBeGreaterThanOrEqual(160 - EPS);
          // Pairwise non-overlapping.
          for (let j = i + 1; j < res.tiles.length; j++) {
            const b = res.tiles[j];
            const overlaps =
              a.x < b.x + b.w - EPS &&
              b.x < a.x + a.w - EPS &&
              a.y < b.y + b.h - EPS &&
              b.y < a.y + a.h - EPS;
            expect(overlaps, `overlap in fitAll(${n}, ${W}, ${H}) between ${i} and ${j}`).toBe(false);
          }
        }
      }
    }
  });
});

describe('columnsFromFitAll', () => {
  it('picks columns for 1, 4 and 10 cameras at 1440×900', () => {
    // 1 camera -> row [1] -> at least 2.
    expect(columnsFromFitAll(fitAll(1, 1440, 900))).toBe(2);
    // 4 cameras -> rows [2, 2] -> 2.
    expect(columnsFromFitAll(fitAll(4, 1440, 900))).toBe(2);
    // 10 cameras -> rows [3, 3, 4] -> 4.
    expect(columnsFromFitAll(fitAll(10, 1440, 900))).toBe(4);
  });

  it('caps at 6 and floors at 2 including empty and scroll results', () => {
    expect(columnsFromFitAll(fitAll(0, 1440, 900))).toBe(2);
    expect(columnsFromFitAll({ rows: [8, 8] })).toBe(6);
    expect(columnsFromFitAll(fitAll(16, 840, 350))).toBe(5);
    expect(columnsFromFitAll(fitAll(16, 386, 700))).toBe(2);
  });
});
