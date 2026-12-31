import { describe, expect, it } from 'vitest';
import type { Health } from '../src/lib/sw/api';
import { chooseStream } from '../src/lib/sw/stream-choice';
import { samePlace } from '../src/lib/sw/decoder';
import { ASPECT, FILL_MIN_SHOWN, cropRect, spanCrops } from '../src/ui/grid';
import { drawnSize, leastShownIn, outgrown, partBox, partCovers, pictureAspect, pictureBox, shownPart, tileCropped, tilePlace, type PictureBox } from '../src/ui/tile-picture';

const round = (box: PictureBox) => [box.left, box.top, box.width, box.height].map((value) => Math.round(value * 100) / 100);
/** The part of the picture that shows through a tile of `w × h`, as fractions of the whole picture. */
const visible = (box: PictureBox, w: number, h: number) => ({ x: -box.left / box.width, y: -box.top / box.height, w: w / box.width, h: h / box.height });

describe('where a tile’s picture goes', () => {
  // The design's owner layout at 1440 × 900: cells of 300 × 169, so a 1×2 is 300 × 340, a 2×1 602 × 169 and a 2×2 602 × 340.
  it.each([
    // [what, w, h, span, frame, picture aspect, [left, top, width, height] in CSS px]
    ['1×1: the whole tile', 300, 169, [1, 1], null, ASPECT, [0, 0, 300, 169]],
    ['2×2, a hair off 16:9 for its gap: the whole tile', 602, 340, [2, 2], null, ASPECT, [0, 0, 602, 340]],
    ['3×3 of 160 px cells (484 × 274): the whole tile', 484, 274, [3, 3], null, ASPECT, [0, 0, 484, 274]],
    ['2×2 with a saved frame: still the whole tile', 602, 340, [2, 2], { x: 0, y: 0 }, ASPECT, [0, 0, 602, 340]],
    ['1×2 centred: half the width shows, the middle half', 300, 340, [1, 2], null, ASPECT, [-152.22, 0, 604.44, 340]],
    ['1×2 at (0, 0.5): the left side', 300, 340, [1, 2], { x: 0, y: 0.5 }, ASPECT, [0, 0, 604.44, 340]],
    ['1×2 at (1, 0.5): the right side', 300, 340, [1, 2], { x: 1, y: 0.5 }, ASPECT, [-304.44, 0, 604.44, 340]],
    ['1×2 at (0.35, 0.5), as in the design', 300, 340, [1, 2], { x: 0.35, y: 0.5 }, ASPECT, [-106.56, 0, 604.44, 340]],
    ['2×1 centred: half the height shows', 602, 169, [2, 1], null, ASPECT, [0, -84.81, 602, 338.63]],
    ['2×1 at (0.5, 0): the top', 602, 169, [2, 1], { x: 0.5, y: 0 }, ASPECT, [0, 0, 602, 338.63]],
    ['2×1 at (0.5, 1): the bottom', 602, 169, [2, 1], { x: 0.5, y: 1 }, ASPECT, [0, -169.62, 602, 338.63]],
    ['3×2 centred', 904, 340, [3, 2], null, ASPECT, [0, -84.25, 904, 508.5]],
    ['2×3 centred', 602, 511, [2, 3], null, ASPECT, [-153.22, 0, 908.44, 511]],
    ['1×2 of a 4:3 picture, centred: covers by its own proportions', 300, 340, [1, 2], null, 4 / 3, [-76.67, 0, 453.33, 340]],
    ['1×1 of a 4:3 picture: fitted inside, never cropped', 400, 225, [1, 1], null, 4 / 3, [50, 0, 300, 225]],
    ['1×1 of a picture 1.4 % off the tile: filled, not fitted to a hairline', 300, 169, [1, 1], null, 1.75, [0, 0, 300, 169]],
    ['1×1 of a 21:9 picture: fitted inside, never cropped', 320, 180, [1, 1], null, 21 / 9, [0, 21.43, 320, 137.14]],
    ['no size yet', 0, 0, [1, 1], null, ASPECT, [0, 0, 0, 0]],
  ] as const)('%s', (_what, w, h, [cs, rs], frame, aspect, expected) => {
    expect(round(pictureBox(w, h, { cs, rs }, frame, aspect))).toEqual(expected);
  });

  it('shows exactly the part the model gives, for every framed span, size and position', () => {
    const sizes: [number, number, number, number][] = [
      [1, 2, 300, 340], [2, 1, 602, 169], [3, 2, 904, 340], [2, 3, 602, 511], [1, 2, 160, 182], [2, 1, 1436, 403],
    ];
    for (const [cs, rs, w, h] of sizes) {
      expect(spanCrops({ cs, rs })).toBe(true);
      for (const x of [0, 0.25, 0.5, 0.75, 1]) for (const y of [0, 0.5, 1]) {
        const shown = visible(pictureBox(w, h, { cs, rs }, { x, y }), w, h);
        const model = cropRect(w, h, x, y);
        for (const key of ['x', 'y', 'w', 'h'] as const) expect(shown[key]).toBeCloseTo(model[key], 9);
        // The canvas covers the tile: nothing of the tile is left uncovered.
        const box = pictureBox(w, h, { cs, rs }, { x, y });
        expect(box.left).toBeLessThanOrEqual(1e-9);
        expect(box.top).toBeLessThanOrEqual(1e-9);
        expect(box.left + box.width).toBeGreaterThanOrEqual(w - 1e-9);
        expect(box.top + box.height).toBeGreaterThanOrEqual(h - 1e-9);
        // And keeps the picture's proportions.
        expect(box.width / box.height).toBeCloseTo(ASPECT, 9);
      }
    }
  });

  it('never crops a span the owner does not frame, whatever frame position is passed', () => {
    for (const [cs, rs, w, h] of [[1, 1, 300, 169], [2, 2, 602, 340], [3, 3, 904, 511], [1, 1, 160, 90]] as const) {
      expect(spanCrops({ cs, rs })).toBe(false);
      expect(pictureBox(w, h, { cs, rs }, { x: 0, y: 1 })).toEqual({ left: 0, top: 0, width: w, height: h });
    }
  });
});

describe('the size a stream is chosen by', () => {
  const sub = { width: 640, height: 360 };
  const choose = (display: { width: number; height: number }, offered = sub) =>
    chooseStream({ display, sub: offered, subAvailable: true, mainAvailable: true, pressure: false }).profile;

  it.each([
    // [what, w, h, span, device pixel ratio, drawn size, stream over a 640 × 360 sub]
    ['an unframed 1×1 of 300 × 169 at 1×', 300, 169, [1, 1], 1, [300, 169], 'sub'],
    ['the same tile at 2×', 300, 169, [1, 1], 2, [600, 338], 'sub'],
    ['the same tile at 3×', 300, 169, [1, 1], 3, [900, 507], 'main'],
    ['a Fit all tile of 717 × 403 at 1×', 717, 403, [1, 1], 1, [717, 403], 'main'],
    ['a Fit all tile of 358 × 201 at 1×', 358, 201, [1, 1], 1, [358, 201], 'sub'],
    ['a framed 1×2 of 300 × 340 at 1×: the whole picture covering it, not the 300 px that show', 300, 340, [1, 2], 1, [604, 340], 'sub'],
    ['the same 1×2 at 2×', 300, 340, [1, 2], 2, [1209, 680], 'main'],
    ['a framed 1×2 of 182 × 207 at 2×: 364 px show, the whole picture is 736 wide', 182, 207, [1, 2], 2, [736, 414], 'main'],
    ['a framed 2×1 of 602 × 169 at 1×', 602, 169, [2, 1], 1, [602, 339], 'sub'],
    ['the design’s 2×2 at 2×', 602, 340, [2, 2], 2, [1204, 680], 'main'],
  ] as const)('%s', (_what, w, h, [cs, rs], ratio, [dw, dh], stream) => {
    const size = drawnSize(pictureBox(w, h, { cs, rs }), ratio);
    expect(size).toEqual({ width: dw, height: dh });
    expect(choose(size)).toBe(stream);
  });

  it('follows the design’s example: the 2×2 at 2× takes main over a 704 × 480 sub and sub over a 1280 × 720 one', () => {
    const size = drawnSize(pictureBox(602, 340, { cs: 2, rs: 2 }), 2);
    expect(choose(size, { width: 704, height: 480 })).toBe('main');
    expect(choose(size, { width: 1280, height: 720 })).toBe('sub');
  });

  it('is nothing while the tile has no size, as the pipeline treats a canvas with none', () => {
    expect(drawnSize({ width: 0, height: 0 }, 2)).toEqual({ width: 0, height: 0 });
    expect(drawnSize({ width: 0.2, height: 0.2 }, 1)).toEqual({ width: 1, height: 1 });
  });
});

describe('a camera’s picture proportions', () => {
  const health = (width?: number | null, height?: number | null) => ({
    streams: { main: { probe: { width, height } }, sub: { probe: { width: 640, height: 480 } } },
  }) as unknown as Health;

  it.each([
    ['no health yet: 16:9', undefined, ASPECT],
    ['a 3840 × 2160 main', health(3840, 2160), 16 / 9],
    ['a 2560 × 1920 main, whatever the sub', health(2560, 1920), 4 / 3],
    ['a main not probed yet', health(null, null), ASPECT],
    ['a main probed with no height', health(1920, 0), ASPECT],
  ] as const)('%s', (_what, value, expected) => {
    expect(pictureAspect(value)).toBeCloseTo(expected, 9);
  });
});

describe('Fill: where a tile’s picture goes', () => {
  it('shows all of a picture whole, two thirds at least on a phone held upright, and has no limit elsewhere', () => {
    expect([leastShownIn('whole', false), leastShownIn('whole', true), leastShownIn('fill', true), leastShownIn('fill', false)]).toEqual([1, 1, 2 / 3, 0]);
  });

  it.each([
    // [what, w, h, span, frame, aspect, [left, top, width, height]]
    ['a 1×1 within 3 % of 16:9: still covered, never stretched', 300, 166, [1, 1], null, ASPECT, [0, -1.37, 300, 168.75]],
    ['a strip of a tile: whatever is left of the height', 1436, 282, [1, 1], { x: 0.5, y: 1 }, ASPECT, [0, -525.75, 1436, 807.75]],
    ['an upright picture in a wide tile: covers', 640, 360, [1, 1], null, 9 / 16, [0, -388.89, 640, 1137.78]],
    ['a 1×2 that was stretched wide goes by its own proportions, not its span', 1436, 425, [1, 2], null, ASPECT, [0, -191.37, 1436, 807.75]],
  ] as const)('%s', (_what, w, h, [cs, rs], frame, aspect, expected) => {
    expect(round(pictureBox(w, h, { cs, rs }, frame, aspect, 0))).toEqual(expected);
  });

  it('covers the tile and never distorts the picture, whatever the proportions', () => {
    for (const aspect of [16 / 9, 4 / 3, 21 / 9, 9 / 16, 1]) for (const [w, h] of [[477, 201], [386, 163], [300, 340], [160, 90], [1436, 300]]) {
      const box = pictureBox(w, h, { cs: 1, rs: 1 }, null, aspect, 0);
      expect(box.width / box.height).toBeCloseTo(aspect, 9);
      expect(box.left <= 1e-9 && box.top <= 1e-9 && box.left + box.width >= w - 1e-6 && box.top + box.height >= h - 1e-6).toBe(true);
      expect(Math.min(box.width - w, box.height - h)).toBeCloseTo(0, 6);
    }
  });
});

describe('Fill on a phone held upright: where a tile’s picture goes', () => {
  const MAX = 8 / 3;
  it.each([
    // [what, w, h, span, frame, aspect, [left, top, width, height]]
    ['a 1×1 of 477 × 212 (the 6-camera layout at 1440 × 900): covers, the middle shown', 477.33, 211.5, [1, 1], null, ASPECT, [0, -28.5, 477.33, 268.5]],
    ['the same at (0.5, 0): the top', 477.33, 211.5, [1, 1], { x: 0.5, y: 0 }, ASPECT, [0, 0, 477.33, 268.5]],
    ['the same at (0.5, 1): the bottom', 477.33, 211.5, [1, 1], { x: 0.5, y: 1 }, ASPECT, [0, -57, 477.33, 268.5]],
    ['a 1×1 at the limit: two thirds of the height shows', 474, 474 / MAX, [1, 1], null, ASPECT, [0, -44.44, 474, 266.63]],
    ['a 1×1 within 3 % of 16:9: the whole tile, as with Whole picture', 300, 166, [1, 1], null, ASPECT, [0, 0, 300, 166]],
    ['a 4:3 picture in a 16:9 tile: covers, a quarter of its height cropped', 400, 225, [1, 1], null, 4 / 3, [0, -37.5, 400, 300]],
    ['a 4:3 picture at the limit: two thirds of its height, black beside it', 474, 200, [1, 1], null, 4 / 3, [37, -50, 400, 300]],
    ['a 21:9 picture in a 16:9 tile: covers, cropped at the sides', 320, 180, [1, 1], null, 21 / 9, [-50, 0, 420, 180]],
    ['a framed 1×2 keeps its own crop', 477.33, 425, [1, 2], null, ASPECT, [-139.11, 0, 755.56, 425]],
  ] as const)('%s', (_what, w, h, [cs, rs], frame, aspect, expected) => {
    expect(round(pictureBox(w, h, { cs, rs }, frame, aspect, FILL_MIN_SHOWN))).toEqual(expected);
  });

  it('never crops more than a third of a picture, whatever its proportions or the tile’s', () => {
    for (const aspect of [16 / 9, 4 / 3, 21 / 9, 9 / 16, 1]) {
      for (const [w, h] of [[477, 201], [386, 163], [1717, 724], [300, 340], [160, 90], [1436, 300]]) {
        const box = pictureBox(w, h, { cs: 1, rs: 1 }, null, aspect, FILL_MIN_SHOWN);
        const shown = visible(box, w, h);
        expect(Math.min(shown.w, 1)).toBeGreaterThanOrEqual(FILL_MIN_SHOWN - 1e-9);
        expect(Math.min(shown.h, 1)).toBeGreaterThanOrEqual(FILL_MIN_SHOWN - 1e-9);
        // Within 3 % of the tile's proportions the picture fills the tile exactly, as with Whole picture.
        const stretched = box.left === 0 && box.top === 0 && box.width === w && box.height === h;
        if (!stretched) expect(box.width / box.height).toBeCloseTo(aspect, 9);
      }
    }
  });

  it('shows the part cropRect gives for a 16:9 picture, for every frame position', () => {
    for (const [w, h] of [[477.33, 211.5], [386, 162.86], [1436, 606], [717, 302.5]]) {
      for (const x of [0, 0.5, 1]) for (const y of [0, 0.3, 0.5, 1]) {
        const shown = visible(pictureBox(w, h, { cs: 1, rs: 1 }, { x, y }, ASPECT, FILL_MIN_SHOWN), w, h);
        const model = cropRect(w, h, x, y);
        for (const key of ['x', 'y', 'w', 'h'] as const) expect(shown[key]).toBeCloseTo(model[key], 9);
      }
    }
  });

});

describe('what goes by where a tile’s picture is', () => {
  it('marks a tile cropped (framed in Arrange) only when part of its picture is hidden', () => {
    expect(tileCropped(477.33, 211.5, { cs: 1, rs: 1 }, ASPECT, 0)).toBe(true);
    expect(tileCropped(477.33, 211.5, { cs: 1, rs: 1 }, ASPECT, 1)).toBe(false);
    expect(tileCropped(477.33, 268.5, { cs: 1, rs: 1 }, ASPECT, 0)).toBe(false);
    expect(tileCropped(300, 340, { cs: 1, rs: 2 }, ASPECT, 1)).toBe(true);
    expect(tileCropped(640, 360, { cs: 2, rs: 2 }, ASPECT, 0)).toBe(false);
    expect(tileCropped(957, 425, { cs: 2, rs: 2 }, ASPECT, 0)).toBe(true);
  });

  it('chooses the stream by the picture’s drawn size after filling', () => {
    // The 6-camera layout's 1×1 at 1440 × 900: 376 × 212 whole, 477 × 212 filled; at 2× against an 800 × 450 sub.
    const sub = { width: 800, height: 450 };
    const choose = (display: { width: number; height: number }) =>
      chooseStream({ display, sub, subAvailable: true, mainAvailable: true, pressure: false }).profile;
    const whole = drawnSize(pictureBox(376.1, 211.5, { cs: 1, rs: 1 }, null, ASPECT, 1), 2);
    const fill = drawnSize(pictureBox(477.33, 211.5, { cs: 1, rs: 1 }, null, ASPECT, 0), 2);
    expect(whole).toEqual({ width: 752, height: 423 });
    expect(fill).toEqual({ width: 955, height: 537 });
    expect(choose(whole)).toBe('sub');
    expect(choose(fill)).toBe('main');
  });
});

describe('the canvas of a cropped tile', () => {
  it('holds the part in view alone: never larger than the tile, at the whole picture’s scale', () => {
    for (const [w, h] of [[2560, 1340], [203.5, 1180], [700, 90], [160, 900], [389, 219]]) {
      for (const aspect of [9 / 16, 4 / 3, 16 / 9, 32 / 9]) {
        for (const frame of [null, { x: 0, y: 1 }, { x: 0.3, y: 0.7 }]) {
          for (const least of [0, FILL_MIN_SHOWN, 1]) {
            const picture = pictureBox(w, h, { cs: 1, rs: 1 }, frame, aspect, least);
            const part = shownPart(picture, w, h);
            const canvas = partBox(picture, part);
            expect(canvas.width).toBeLessThanOrEqual(w + 0.5);
            expect(canvas.height).toBeLessThanOrEqual(h + 0.5);
            expect(canvas.width / (part?.w ?? 1)).toBeCloseTo(picture.width, 6);
            expect(canvas.height / (part?.h ?? 1)).toBeCloseTo(picture.height, 6);
            if (least === 0) {
              expect(canvas.width).toBeCloseTo(w, 0);
              expect(canvas.height).toBeCloseTo(h, 0);
            }
          }
        }
      }
    }
  });

  it('knows whether a canvas already holds the part a tile now shows', () => {
    const held = { x: 0.2, y: 0, w: 0.5, h: 1 };
    expect(partCovers(null, held)).toBe(true);
    expect(partCovers(held, null)).toBe(false);
    expect(partCovers(held, held)).toBe(true);
    expect(partCovers(held, { x: 0.3, y: 0.1, w: 0.4, h: 0.5 })).toBe(true);
    expect(partCovers(held, { x: 0.1, y: 0, w: 0.5, h: 1 })).toBe(false);
  });

  it('is one value with its size, its part and the whole picture’s size, a half pixel rounded one way however it was worked out', () => {
    const picture = pictureBox(203.5, 1180, { cs: 1, rs: 1 }, null, ASPECT, 0);
    const place = tilePlace(picture, shownPart(picture, 203.5, 1180), 1);
    expect(place.size).toMatchObject({ width: 204, height: 1180, ratio: 1 });
    expect(place.picture).toEqual(drawnSize(picture, 1));
    expect(place.size.width / place.view!.w / place.picture.width).toBeCloseTo(1, 2);
    expect(tilePlace(picture, null, 2)).toMatchObject({ view: null, size: drawnSize(picture, 2), picture: drawnSize(picture, 2) });
  });

  it('is outgrown by a picture clearly larger either way, not by a small step or a smaller tile', () => {
    const at = (w: number, h: number, ratio = 1) => { const picture = pictureBox(w, h, { cs: 1, rs: 1 }, null, ASPECT, 0); return tilePlace(picture, shownPart(picture, w, h), ratio); };
    const held = at(480, 270);
    expect(outgrown(held, at(480, 270))).toBe(false);
    expect(outgrown(held, at(580, 326))).toBe(false);
    expect(outgrown(held, at(240, 135))).toBe(false);
    expect(outgrown(held, at(640, 360))).toBe(true);
    expect(outgrown(held, at(480, 270, 2))).toBe(true);
    // Taller at the same width: the camera's own proportions came in after it was drawn as 16:9.
    const wide = { size: { width: 400, height: 225 }, view: null, picture: { width: 400, height: 225 } };
    expect(outgrown(wide, { ...wide, picture: { width: 400, height: 711 } })).toBe(true);
    expect(samePlace(held, at(480, 270))).toBe(true);
    expect(samePlace(held, at(481, 270))).toBe(false);
    expect(samePlace(held, at(480, 270, 2))).toBe(false);
    expect(samePlace(held, { ...held, marks: false })).toBe(true);
    expect(samePlace(held, { ...held, marks: true })).toBe(false);
  });
});
