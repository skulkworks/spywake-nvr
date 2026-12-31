// What is drawn over a tile follows the tile's crop in Fill. A tile's canvas holds only the part of the
// picture in view (`shownPart`, `partBox`); the boxes are laid out on it through that part (`layoutBoxes`). So a box lands
// where the crop puts it, exactly as on a canvas of the whole picture clipped to the tile, and one wholly outside the
// visible part is not drawn. The tile's own marks (the activity outline, the
// chips, the readout panel) sit in tile coordinates, not picture fractions, and need nothing.
import { describe, expect, it } from 'vitest';
import { countLayout, hitBox, layoutBoxes, type BoxSurface, type Measure, type Rect } from '../src/lib/sw/box-paint';
import type { DrawnBox } from '../src/lib/sw/overlays';
import { cropRect, layout, type Span } from '../src/ui/grid';
import { partBox, pictureBox, shownPart } from '../src/ui/tile-picture';

const box = (identity: string, [x, y, width, height]: Rect, extra: Partial<DrawnBox> = {}): DrawnBox => ({
  identity, trackId: identity, x, y, width, height, classCode: 1, parent: 1, className: 'person', confidence: 0.91, status: 'measured',
  dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0, ...extra,
});
const measure: Measure = (text, size) => text.length * size * 0.6;

/** A Fill tile of the 6-camera layout at 1440 × 900 (3 columns, a 2×2 and a 1×2): its 1×1 cells are 477 × 212. */
const SIX: Span[] = [{ cs: 2, rs: 2 }, { cs: 1, rs: 2 }, ...Array.from({ length: 4 }, () => ({ cs: 1, rs: 1 }))];
const filled = layout(SIX, 3, 1436, 852, { pictures: 'fill' });

/** Lays out `boxes` on a tile of `w × h` with span `span` in Fill at `frame`, and gives each box's place in the tile. */
function onTile(w: number, h: number, span: Span, frame: { x: number; y: number }, boxes: DrawnBox[], aspect = 16 / 9) {
  const picture = pictureBox(w, h, span, frame, aspect, 0);
  const shown = shownPart(picture, w, h);
  const canvas = partBox(picture, shown);
  const surface: BoxSurface = { width: canvas.width, height: canvas.height, ratio: 1, view: shown, shown: null, tile: true };
  const laid = layoutBoxes(boxes, surface, measure);
  const inTile = (rect: Rect): Rect => [rect[0] + canvas.left, rect[1] + canvas.top, rect[2], rect[3]];
  // The same on a canvas of the whole picture that the tile clips, as tiles were drawn before.
  const whole = layoutBoxes(boxes, { width: picture.width, height: picture.height, ratio: 1, view: null, shown, tile: true }, measure);
  const inWhole = (rect: Rect): Rect => [rect[0] + picture.left, rect[1] + picture.top, rect[2], rect[3]];
  return { laid, shown, inTile, picture, canvas, whole, inWhole };
}

describe('boxes on a filled tile', () => {
  const one = filled.tiles.find((tile) => tile.cs === 1 && tile.rs === 1)!;
  const featured = filled.tiles.find((tile) => tile.cs === 2 && tile.rs === 2)!;

  it.each([
    ['a 1×1, centred', one, { x: 0.5, y: 0.5 }],
    ['a 1×1, framed at the top', one, { x: 0.5, y: 0 }],
    ['a 1×1, framed at the bottom', one, { x: 0.5, y: 1 }],
    ['the 2×2, at (0.5, 0.3)', featured, { x: 0.5, y: 0.3 }],
  ] as const)('a box at a known picture position lands where the visible crop puts it: %s', (_what, tile, frame) => {
    const span = { cs: tile.cs, rs: tile.rs };
    // A person in the middle of the picture: 40 % to 50 % across, 45 % to 75 % down.
    const person = box('person', [0.4, 0.45, 0.1, 0.3]);
    const { laid, inTile } = onTile(tile.w, tile.h, span, frame, [person]);
    const crop = cropRect(tile.w, tile.h, frame.x, frame.y);
    expect(crop.cropped).toBe(true);
    const expected: Rect = [
      (0.4 - crop.x) / crop.w * tile.w, (0.45 - crop.y) / crop.h * tile.h, 0.1 / crop.w * tile.w, 0.3 / crop.h * tile.h,
    ];
    const [item] = laid.items;
    const got = inTile(item.rect);
    for (let k = 0; k < 4; k++) expect(got[k]).toBeCloseTo(expected[k], 6);
    expect(item.outside).toBe(false);
  });

  it('keeps a label inside the part the tile shows', () => {
    // At the very top of the picture, partly above the visible part of the centred 2×2 (labels need 480 px shown).
    const { laid, shown, inTile } = onTile(featured.w, featured.h, { cs: 2, rs: 2 }, { x: 0.5, y: 0.5 }, [box('person', [0.3, 0.05, 0.2, 0.4])]);
    expect(shown!.y).toBeGreaterThan(0.05);
    const label = laid.items[0].label;
    expect(label).not.toBeNull();
    const [, top, , height] = inTile(label!.rect);
    expect(top).toBeGreaterThanOrEqual(-1e-6);
    expect(top + height).toBeLessThanOrEqual(featured.h + 1e-6);
  });

  it('does not draw a box wholly outside the visible part, and marks a moving one on that edge', () => {
    // A centred 1×1 shows 12.5 % to 87.5 % of the picture's height: a box in the top 10 % is cut off.
    const { laid } = onTile(one.w, one.h, { cs: 1, rs: 1 }, { x: 0.5, y: 0.5 }, [
      box('walker', [0.3, 0.0, 0.08, 0.1]), box('parked', [0.6, 0.9, 0.1, 0.08], { still: true, parent: 2, classCode: 2, className: 'vehicle' }), box('in', [0.4, 0.4, 0.1, 0.2]),
    ]);
    const by = Object.fromEntries(laid.items.map((item) => [item.box.identity, item]));
    expect(by.walker.outside).toBe(true);
    expect(by.walker.label).toBeNull();
    expect(by.walker.notch?.edge).toBe('top');
    expect(by.parked?.outside ?? true).toBe(true);
    expect(by.in.outside).toBe(false);
    expect(laid.items.filter((item) => !item.outside).map((item) => item.box.identity)).toEqual(['in']);
    expect(countLayout(laid).notches).toBe(1);
    // Framed at the top instead, the walker shows.
    const top = onTile(one.w, one.h, { cs: 1, rs: 1 }, { x: 0.5, y: 0 }, [box('walker', [0.3, 0.0, 0.08, 0.1])]);
    expect(top.laid.items[0].outside).toBe(false);
  });

  it('draws boxes on the larger picture a filled tile covers: the tier follows the whole picture’s width', () => {
    // The 1×1's picture is drawn 477 px wide in Fill (376 px with Whole picture): the medium tier, labels and all.
    const { laid } = onTile(one.w, one.h, { cs: 1, rs: 1 }, { x: 0.5, y: 0.5 }, [box('person', [0.4, 0.4, 0.1, 0.2])]);
    expect(laid.tier).toBe('s');
    const wide = onTile(featured.w, featured.h, { cs: 2, rs: 2 }, { x: 0.5, y: 0.5 }, [box('person', [0.4, 0.4, 0.1, 0.2])]);
    expect(wide.picture.width).toBeCloseTo(featured.w, 6);
    expect(wide.laid.tier).toBe('m');
  });

  it.each([
    ['a 1×1', one.w, one.h, 16 / 9], ['the 2×2', featured.w, featured.h, 16 / 9], ['a tall tile', 203.5, 1180, 16 / 9],
    ['an upright picture alone', 2560, 1340, 9 / 16], ['a 4:3 picture', 700, 300, 4 / 3],
  ] as const)('puts boxes, labels, notches and presses where a canvas of the whole picture has them, on a canvas no larger than the tile: %s', (_what, w, h, aspect) => {
    const boxes: DrawnBox[] = [];
    for (let column = 0; column < 8; column++) {
      for (let row = 0; row < 8; row++) boxes.push(box(`${column}-${row}`, [column / 8 + 0.01, row / 8 + 0.01, 0.07, 0.06], { still: (column + row) % 5 === 0, number: column * 8 + row }));
    }
    for (const frame of [{ x: 0.5, y: 0.5 }, { x: 0, y: 0 }, { x: 1, y: 0.8 }]) {
      const { laid, inTile, whole, inWhole, canvas } = onTile(w, h, { cs: 1, rs: 1 }, frame, boxes, aspect);
      expect(canvas.width).toBeLessThanOrEqual(w + 1e-6);
      expect(canvas.height).toBeLessThanOrEqual(h + 1e-6);
      expect([laid.tier, laid.labels, countLayout(laid)]).toEqual([whole.tier, whole.labels, countLayout(whole)]);
      const same = (got: Rect | undefined, wanted: Rect | undefined) => {
        expect(got === undefined).toBe(wanted === undefined);
        if (got && wanted) inTile(got).forEach((value, k) => expect(value).toBeCloseTo(inWhole(wanted)[k], 6));
      };
      const other = new Map(whole.items.map((item) => [item.box.identity, item]));
      for (const item of laid.items) {
        const was = other.get(item.box.identity)!;
        expect([item.outside, item.label?.text, item.label?.side, item.notch?.edge]).toEqual([was.outside, was.label?.text, was.label?.side, was.notch?.edge]);
        same(item.rect, was.rect);
        same(item.label?.rect, was.label?.rect);
        same(item.stub ?? undefined, was.stub ?? undefined);
        same(item.notch?.rect, was.notch?.rect);
      }
      const [ox, oy] = inTile([0, 0, 0, 0]), [wx, wy] = inWhole([0, 0, 0, 0]);
      for (let x = 7; x < w; x += w / 23) {
        for (let y = 5; y < h; y += h / 19) {
          expect(hitBox(laid, x - ox, y - oy, 6)?.box.identity).toBe(hitBox(whole, x - wx, y - wy, 6)?.box.identity);
        }
      }
    }
  });
});
