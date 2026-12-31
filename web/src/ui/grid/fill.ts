import { MAX_FILL_ASPECT } from './constants';

/** The share of a picture of proportions `aspect` in view when it covers a tile of `w × h`. */
export function partInView({ w, h }: { readonly w: number; readonly h: number }, aspect: number): number {
  return Math.min((aspect * h) / w, w / (aspect * h));
}

/**
 * The cells of a layout in Fill on a phone held upright whose rows can't take the area's height without cropping over a
 * third of a picture (`layout`): a tile crops a third of a 16:9 picture's height at most.
 * `full` is the width each cell takes when the row fills the width of the grid area, and `h` the height the cells have
 * when the pictures show whole. The cells keep that height and take the full width, unless that would make them wider
 * than `MAX_FILL_ASPECT`: then they grow taller, up to the area's height `H`. A cell already as tall as `H` that still
 * cannot fill the width within the limit stays at the limit, narrower than `full`.
 */
export function filledCell(full: number, h: number, H: number): { readonly w: number; readonly h: number } {
  const height = Math.min(Math.max(h, full / MAX_FILL_ASPECT), Math.max(h, H));
  return { w: Math.min(full, height * MAX_FILL_ASPECT), h: height };
}

/** The cells a tile covers, in columns and rows; a stretched tile's can be parts of a cell. */
export interface Cells {
  readonly c: number;
  readonly r: number;
  readonly cs: number;
  readonly rs: number;
}

/** What rounding leaves between two edges that meet. */
const TOUCH = 1e-6;

function overlap(a: Cells, b: Cells): boolean {
  return a.c < b.c + b.cs - TOUCH && b.c < a.c + a.cs - TOUCH && a.r < b.r + b.rs - TOUCH && b.r < a.r + a.rs - TOUCH;
}

/**
 * Each placement's cells in a layout of `cols` columns and `rows` rows, grown until none is empty. In a row that no
 * taller tile reaches, the tiles share the width in proportion to their own. In the other rows a tile grows into empty
 * cells beside it, a cell's width or height at a time, going round the tiles in reading order until none can grow and
 * trying down, right, up and left in that order. Only four larger tiles round an empty cell leave it empty.
 */
export function stretched(placements: readonly Cells[], cols: number, rows: number): Cells[] {
  const cells: Cells[] = placements.map(({ c, r, cs, rs }) => ({ c, r, cs, rs }));
  let order = cells.map((_, i) => i).sort((a, b) => cells[a].r - cells[b].r || cells[a].c - cells[b].c);
  for (let r = 0; r < rows; r++) {
    const line = order.filter((i) => overlap(cells[i], { c: 0, r, cs: cols, rs: 1 }));
    const used = line.reduce((sum, i) => sum + cells[i].cs, 0);
    if (used >= cols || line.some((i) => cells[i].rs !== 1)) continue;
    let c = 0;
    for (const i of line) {
      const cs = (cells[i].cs * cols) / used;
      cells[i] = { c, r, cs, rs: 1 };
      c += cs;
    }
    order = order.filter((i) => !line.includes(i));
  }
  const grow = (i: number): boolean => {
    const { c, r, cs, rs } = cells[i];
    const steps: readonly (readonly [beside: Cells, grown: Cells])[] = [
      [{ c, r: r + rs, cs, rs: 1 }, { c, r, cs, rs: rs + 1 }],
      [{ c: c + cs, r, cs: 1, rs }, { c, r, cs: cs + 1, rs }],
      [{ c, r: r - 1, cs, rs: 1 }, { c, r: r - 1, cs, rs: rs + 1 }],
      [{ c: c - 1, r, cs: 1, rs }, { c: c - 1, r, cs: cs + 1, rs }],
    ];
    const step = steps.find(([beside]) => beside.c >= 0 && beside.r >= 0 && beside.c + beside.cs <= cols && beside.r + beside.rs <= rows
      && !cells.some((other) => overlap(other, beside)));
    if (step) cells[i] = step[1];
    return step !== undefined;
  };
  // Every tile has its turn in each round, so the rounds end only after one in which none grew.
  while (order.filter(grow).length > 0);
  return cells;
}
