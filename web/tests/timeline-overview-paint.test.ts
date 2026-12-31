import { describe, expect, it } from 'vitest';
import { buildOverviewScene, OVERVIEW_FADED_ALPHA, overviewHeightPx, paintOverviewScene, type OverviewRowInput, type OverviewSceneInput } from '../src/ui/timeline/overview-paint';
import { setTimeFormat } from '../src/ui/time-format';
import { rowCoverageAt, rowStretches, type RowFootage } from '../src/ui/timeline/overview';
import { HOUR_US, MIN_US } from '../src/ui/timeline/units';

const NOW = Date.parse('2026-12-16T12:00:00Z') * 1_000;
const colours = {
  well: 'well', coverage: 'coverage', coverageEdge: 'edge', coverageSub: 'sub', coverageSubEdge: 'sub-edge', playhead: 'playhead', beforeOldest: 'old', future: 'future', loadingHatch: 'hatch',
  midnightLine: 'midnight', tick: 'tick', tickLabel: 'label', tickLabelMidnight: 'label-midnight', live: 'live', hoverLine: 'hover-line',
  person: 'person', vehicle: 'vehicle', animal: 'animal', unknown: 'unknown', accent: 'accent', bad: 'bad',
};
type Row = Partial<RowFootage> & Partial<Pick<OverviewRowInput, 'offlineFromUs' | 'faded' | 'divider'>>;
const row = ({ offlineFromUs = null, faded, divider, ...over }: Row = {}): OverviewRowInput => ({
  ...rowStretches({ main: [], subOnly: [], earliestUs: null, loadedFromUs: NOW - 10 * HOUR_US, loadedUntilUs: Infinity, bins: null, noAccess: false, ...over },
    { startUs: NOW - 30 * HOUR_US, endUs: NOW + 30 * HOUR_US }, NOW),
  offlineFromUs, faded, divider,
});
const input = (over: Partial<OverviewSceneInput> = {}): OverviewSceneInput => ({
  range: { startUs: NOW - 4 * HOUR_US, endUs: NOW }, nowUs: NOW, widthPx: 1000, dpr: 2, rowHeightPx: 18, axisPx: 18, densityPx: 4, edgePx: 2, hatchPx: 12,
  timeZone: 'Europe/London', rows: [row()], hoverRow: null, hoverX: null, colours,
  font: { family: 'sans-serif', sizePx: 11, weightMedium: '500', weightBold: '700' }, ...over,
});

describe('the all-cameras timeline scene', () => {
  it('is as tall as the axis and the rows, in device pixels', () => {
    expect(overviewHeightPx(20, 18, 18)).toBe(378);
    const scene = buildOverviewScene(input({ rows: [row(), row(), row()] }));
    expect(scene).toMatchObject({ width: 2000, height: (18 + 3 * 18) * 2 });
    expect(scene.fills.filter((f) => f.kind === 'well').map((f) => [f.y, f.h])).toEqual([[40, 28], [76, 28], [112, 28]]);
  });

  it('draws recorded footage and sub stream only stretches inside the row\'s well', () => {
    const scene = buildOverviewScene(input({ rows: [row({
      main: [{ startUs: NOW - 3 * HOUR_US, endUs: NOW - 2 * HOUR_US }],
      subOnly: [{ startUs: NOW - 2 * HOUR_US, endUs: NOW - HOUR_US }],
    })] }));
    expect(scene.fills.find((f) => f.kind === 'recorded')).toMatchObject({ x: 500, w: 500, y: 40, h: 28, fill: 'coverage' });
    expect(scene.fills.find((f) => f.kind === 'sub-only')).toMatchObject({ x: 1000, w: 500, fill: 'sub' });
    // Each with its brighter edge, 2 px along the well's bottom (68 device pixels).
    expect(scene.fills.filter((f) => f.kind === 'edge').map(({ x, y, w, h, fill }) => ({ x, y, w, h, fill }))).toEqual([
      { x: 500, y: 64, w: 500, h: 4, fill: 'edge' }, { x: 1000, y: 64, w: 500, h: 4, fill: 'sub-edge' },
    ]);
  });

  it('draws the playhead white at a past time and orange only while it is dragged', () => {
    const at = { selectedUs: NOW - 2 * HOUR_US };
    const playhead = (over: Partial<OverviewSceneInput>) => buildOverviewScene(input(over)).fills.find((f) => f.kind === 'playhead');
    expect(playhead(at)).toMatchObject({ x: 998, w: 4, fill: 'playhead' });
    expect(playhead({ ...at, dragging: true })).toMatchObject({ fill: 'accent' });
    expect(playhead({ dragging: true })).toBeUndefined();
  });

  it('draws at every time what the card says is there', () => {
    const newest = { main: [{ startUs: NOW - 5 * HOUR_US, endUs: NOW - 3 * HOUR_US }, { startUs: NOW - 90 * MIN_US, endUs: NOW }], subOnly: [{ startUs: NOW - 3 * HOUR_US, endUs: NOW - 2 * HOUR_US }] };
    const bins = [{ startUs: NOW - 200 * MIN_US, endUs: NOW - 170 * MIN_US, count: 1, cls: 'person' as const, byClass: { person: 1 } }, { startUs: NOW - 5 * MIN_US, endUs: NOW + 10 * MIN_US, count: 2, cls: 'animal' as const, byClass: { animal: 2 } }];
    const rows = [
      row({ ...newest, bins }),
      // The hours loaded end before the view does: the newest footage, known from the mirror, is not drawn yet.
      row({ ...newest, bins, loadedFromUs: NOW - 4 * HOUR_US, loadedUntilUs: NOW - 2.5 * HOUR_US }),
      row({ ...newest, loadedFromUs: NOW - HOUR_US, earliestUs: NOW - 3.5 * HOUR_US }),
      row({ ...newest, bins, loadedFromUs: null, loadedUntilUs: null }),
      row({ ...newest, bins, noAccess: true }),
    ];
    const range = { startUs: NOW - 4 * HOUR_US, endUs: NOW + HOUR_US };
    const { fills, width } = buildOverviewScene(input({ range, rows }));
    const states = new Set(['loading', 'before-oldest', 'recorded', 'sub-only']);
    for (const [i, each] of rows.entries()) {
      for (let timeUs = range.startUs + 7 * MIN_US / 2; timeUs < range.endUs; timeUs += 7 * MIN_US) {
        const x = (width * (timeUs - range.startUs)) / (range.endUs - range.startUs);
        const over = fills.filter((f) => f.x <= x && x < f.x + f.w && (f.row === i || f.kind === 'future'));
        const future = over.some((f) => f.kind === 'future');
        const state = over.findLast((f) => states.has(f.kind))?.kind ?? 'none';
        const said = rowCoverageAt(each, timeUs, NOW);
        const where = `row ${i}, ${(NOW - timeUs) / MIN_US} min ago`;
        expect(said.coverage === 'no-access' ? 'none' : said.coverage, where).toBe(future ? 'future' : state);
        expect(said.bin?.cls, where).toBe(over.find((f) => f.kind === 'density')?.cls);
      }
    }
  });

  // Before the oldest footage there is nothing to load, so it is never hatched.
  it('hatches what is not loaded, darkens before the oldest footage, and draws nothing else for a row without access', () => {
    const scene = buildOverviewScene(input({ rows: [
      row({ loadedFromUs: NOW - HOUR_US, earliestUs: NOW - 2 * HOUR_US }),
      row({ loadedFromUs: null }),
      row({ noAccess: true, loadedFromUs: null }),
    ] }));
    expect(scene.fills.filter((f) => f.kind === 'loading').map((f) => [f.row, f.x, f.w])).toEqual([[0, 1000, 500], [1, 0, 2000]]);
    expect(scene.fills.find((f) => f.kind === 'before-oldest')).toMatchObject({ row: 0, x: 0, w: 1000 });
    expect(scene.fills.filter((f) => f.row === 2).map((f) => f.kind)).toEqual(['well']);
  });

  it('draws a 4 px event strip just above the footage’s edge, in the busiest class\'s colour, stronger when busier', () => {
    const at = NOW - 2 * HOUR_US;
    const scene = buildOverviewScene(input({ rows: [row(), row({ bins: [
      { startUs: at, endUs: at + 5 * MIN_US, count: 1, cls: 'person', byClass: { person: 1 } },
      { startUs: at + 5 * MIN_US, endUs: at + 10 * MIN_US, count: 4, cls: 'animal', byClass: { animal: 3, person: 1 } },
    ] })] }));
    const strips = scene.fills.filter((f) => f.kind === 'density');
    // Row 1's well ends at (18 + 2 × 18 − 2) × 2 = 104 device pixels, and the edge takes the last 4.
    expect(strips.map((f) => ({ x: f.x, y: f.y, h: f.h, fill: f.fill, cls: f.cls, row: f.row }))).toEqual([
      { x: 1000, y: 92, h: 8, fill: 'person', cls: 'person', row: 1 },
      { x: 1042, y: 92, h: 8, fill: 'animal', cls: 'animal', row: 1 },
    ]);
    expect(strips[0].alpha).toBeLessThan(strips[1].alpha);
    // Drawn over the coverage, under the axis lines.
    const kinds = scene.fills.map((f) => f.kind);
    expect(kinds.indexOf('density')).toBeLessThan(kinds.indexOf('tick'));
  });

  it('draws the offline tail in red from the last footage to now', () => {
    const scene = buildOverviewScene(input({ rows: [row({ offlineFromUs: NOW - HOUR_US })] }));
    expect(scene.fills.find((f) => f.kind === 'offline')).toMatchObject({ x: 1500, w: 500, h: 4, fill: 'bad' });
  });

  it('darkens the future, draws now\'s line, the hovered row and the pointer\'s line', () => {
    const scene = buildOverviewScene(input({ range: { startUs: NOW - 4 * HOUR_US + HOUR_US / 2, endUs: NOW + HOUR_US / 2 }, hoverRow: 0, hoverX: 250 }));
    expect(scene.fills.find((f) => f.kind === 'future')).toMatchObject({ x: 1750, w: 250, fill: 'future' });
    expect(scene.fills.find((f) => f.kind === 'now')).toMatchObject({ x: 1748, w: 4, fill: 'live' });
    expect(scene.fills.find((f) => f.kind === 'hover')).toMatchObject({ row: 0, fill: 'accent' });
    expect(scene.fills.find((f) => f.kind === 'hover-line')).toMatchObject({ x: 500, w: 1 });
  });

  it('labels the axis in the server\'s time zone, midnight with its day', () => {
    const scene = buildOverviewScene(input({ range: { startUs: NOW - 14 * HOUR_US, endUs: NOW } }));
    const texts = scene.labels.map((l) => l.text);
    expect(texts).toContain('Wed 16');
    expect(texts).toContain('06:00');
    expect(scene.labels.find((l) => l.text === 'Wed 16')!.fill).toBe('label-midnight');
  });

  it('leaves out a label that runs off either end, so none is pushed over its neighbour', () => {
    setTimeFormat('12h');
    try {
      const font = { family: 'sans-serif', sizePx: 10.5, weightMedium: '500', weightBold: '700' };
      const left = (l: { x: number; text: string }) => l.x - (l.text.length * font.sizePx * 0.3);
      const right = (l: { x: number; text: string }) => l.x + (l.text.length * font.sizePx * 0.3);
      // Hours 64 px apart, the closest they come; the range slides a pixel at a time past the edges.
      for (let px = 0; px < 64; px++) {
        const startUs = NOW - 6 * HOUR_US + Math.round((px * HOUR_US) / 64);
        const scene = buildOverviewScene(input({ range: { startUs, endUs: startUs + 5 * HOUR_US }, widthPx: 320, font }));
        const ticks = scene.fills.filter((f) => f.kind === 'tick' || f.kind === 'midnight');
        expect(ticks.length, `${px}`).toBeGreaterThanOrEqual(5);
        expect(scene.labels.length).toBeGreaterThanOrEqual(3);
        for (const [i, label] of scene.labels.entries()) {
          expect(left(label), `${px}: ${label.text}`).toBeGreaterThanOrEqual(0);
          expect(right(label), `${px}: ${label.text}`).toBeLessThanOrEqual(320);
          if (i > 0) expect(left(label) - right(scene.labels[i - 1]), `${px}: ${label.text}`).toBeGreaterThan(0);
        }
      }
    } finally {
      setTimeFormat(null);
    }
  });

  it('paints every fill and label', () => {
    const calls: string[] = [];
    const ctx = new Proxy({}, {
      get: (_t, key) => (typeof key === 'string' && ['fillRect', 'fillText', 'stroke', 'clearRect'].includes(key) ? () => calls.push(key) : () => {}),
      set: () => true,
    }) as never;
    const scene = buildOverviewScene(input({ rows: [row({ loadedFromUs: null })] }));
    paintOverviewScene(ctx, scene, 2, 12);
    expect(calls.filter((c) => c === 'fillRect')).toHaveLength(scene.fills.filter((f) => f.kind !== 'loading').length);
    expect(calls.filter((c) => c === 'stroke')).toHaveLength(1);
    expect(calls.filter((c) => c === 'fillText')).toHaveLength(scene.labels.length);
  });

  it('draws a divider as a line across its row and nothing else, and a Disabled camera’s row faded', () => {
    const covered = { main: [{ startUs: NOW - 3 * HOUR_US, endUs: NOW - 2 * HOUR_US }] };
    const scene = buildOverviewScene(input({ rows: [row(covered), row({ divider: true, noAccess: true }), row({ ...covered, faded: true })] }));
    expect(scene.fills.filter((f) => f.row === 1).map((f) => f.kind)).toEqual(['divider']);
    const line = scene.fills.find((f) => f.kind === 'divider')!;
    expect(line).toMatchObject({ x: 0, w: 2000, fill: 'tick' });
    // Row 1 runs from 72 to 108 device pixels: the line sits on its middle, on a whole device pixel.
    expect(Math.abs(line.y + line.h / 2 - 90)).toBeLessThanOrEqual(0.5);
    expect(Number.isInteger(line.y)).toBe(true);
    const recorded = (r: number) => scene.fills.find((f) => f.kind === 'recorded' && f.row === r)!;
    expect(recorded(2).alpha).toBeCloseTo(recorded(0).alpha * OVERVIEW_FADED_ALPHA);
    expect(scene.fills.filter((f) => f.row === 2).every((f) => f.alpha <= OVERVIEW_FADED_ALPHA)).toBe(true);
  });
});
