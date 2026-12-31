// The camera grid's layout against the worked examples every client shares (the Mac app's `GridFillTests` reads the
// same file): the same area, cameras and choices must give the same rectangles.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { fitAll, layout, type PictureFit } from '../src/ui/grid';

type Case = {
  area: [number, number]; cameras: number; columns: number; pictures: PictureFit; scrolls: boolean; tiles: number[][];
  spans?: [number, number][]; aspects?: number[]; phoneUpright?: boolean;
};
const { cases } = JSON.parse(readFileSync(new URL('../../shared-fixtures/grid-layout-vectors.json', import.meta.url), 'utf8')) as { cases: Case[] };

const named = cases.map((c, number) => [
  `${number}: ${c.cameras} in ${c.area.join(' × ')}, ${c.columns || 'automatic'} columns, ${c.pictures}${c.phoneUpright ? ', phone upright' : ''}${c.spans ? ', spans' : ''}${c.aspects ? ', other proportions' : ''}`, c,
] as const);

describe('the shared examples of the grid’s layout', () => {
  it('are all there', () => { expect(cases.length).toBeGreaterThan(60); });

  it.each(named)('%s', (_name, c) => {
    const [W, H] = c.area;
    const options = { pictures: c.pictures, aspects: c.aspects, phoneUpright: c.phoneUpright };
    const spans = (c.spans ?? Array.from({ length: c.cameras }, () => [1, 1])).map(([cs, rs]) => ({ cs, rs }));
    const grid = c.columns === 0 ? fitAll(c.cameras, W, H, options) : layout(spans, c.columns, W, H, options);
    expect(grid.mode === 'scroll').toBe(c.scrolls);
    expect(grid.tiles).toHaveLength(c.tiles.length);
    grid.tiles.forEach((tile, i) => {
      [tile.x, tile.y, tile.w, tile.h].forEach((value, k) => expect(Math.abs(value - c.tiles[i][k]), `tile ${i}: ${value} for ${c.tiles[i][k]}`).toBeLessThan(0.002));
    });
  });
});
