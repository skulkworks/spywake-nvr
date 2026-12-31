import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { cropRect, layout, spanCrops, type Span } from '../src/ui/grid';

interface RefGridfit {
  cropView(w: number, h: number, fx?: number, fy?: number): string;
}

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ref = require(path.resolve(__dirname, 'reference/gridfit.cjs')) as RefGridfit;

const EPS = 1e-6;

function parseViewBox(vb: string): [number, number, number, number] {
  const parts = vb.split(' ').map(Number);
  if (parts.length !== 4) throw new Error(`unexpected viewBox: ${vb}`);
  return [parts[0], parts[1], parts[2], parts[3]];
}

describe('spanCrops', () => {
  it('returns true for 1×2, 2×1, 3×2, 2×3 and false for 1×1, 2×2, 3×3 at 16:9', () => {
    const cases: readonly (readonly [Span, boolean])[] = [
      [{ cs: 1, rs: 1 }, false],
      [{ cs: 2, rs: 2 }, false],
      [{ cs: 3, rs: 3 }, false],
      [{ cs: 1, rs: 2 }, true],
      [{ cs: 2, rs: 1 }, true],
      [{ cs: 3, rs: 2 }, true],
      [{ cs: 2, rs: 3 }, true],
    ];
    for (const [span, expected] of cases) {
      expect(spanCrops(span), `${span.cs}×${span.rs}`).toBe(expected);
      expect(spanCrops(span, 16 / 9), `${span.cs}×${span.rs} explicit 16:9`).toBe(expected);
    }
  });

  it('respects non-16:9 picture proportions', () => {
    // A 4:3 camera in a 16:9 cell grid crops even in a 1×1 tile.
    expect(spanCrops({ cs: 1, rs: 1 }, 4 / 3)).toBe(true);
    // An 8:9 portrait camera matches a 1×2 tile of 16:9 cells without cropping.
    expect(spanCrops({ cs: 1, rs: 2 }, 8 / 9)).toBe(false);
    expect(spanCrops({ cs: 1, rs: 1 }, 8 / 9)).toBe(true);
  });
});

describe('cropRect', () => {
  it('computes visible rectangle for a 1×2 tile at frame positions 0, 0.5, and 1', () => {
    // Ideal 1×2 tile of 16:9 cells: 160 × 180 -> shows half the picture width.
    const left = cropRect(160, 180, 0, 0.5);
    expect(left).toEqual({ x: 0, y: 0, w: 0.5, h: 1, cropped: true });

    const center = cropRect(160, 180, 0.5, 0.5);
    expect(center).toEqual({ x: 0.25, y: 0, w: 0.5, h: 1, cropped: true });

    const right = cropRect(160, 180, 1, 0.5);
    expect(right).toEqual({ x: 0.5, y: 0, w: 0.5, h: 1, cropped: true });

    // Default frame position is centred (0.5, 0.5).
    expect(cropRect(160, 180)).toEqual(center);
  });

  it('computes visible rectangle for a 2×1 tile at frame positions 0, 0.5, and 1', () => {
    // Ideal 2×1 tile of 16:9 cells: 320 × 90 -> shows half the picture height.
    const top = cropRect(320, 90, 0.5, 0);
    expect(top).toEqual({ x: 0, y: 0, w: 1, h: 0.5, cropped: true });

    const center = cropRect(320, 90, 0.5, 0.5);
    expect(center).toEqual({ x: 0, y: 0.25, w: 1, h: 0.5, cropped: true });

    const bottom = cropRect(320, 90, 0.5, 1);
    expect(bottom).toEqual({ x: 0, y: 0.5, w: 1, h: 0.5, cropped: true });

    expect(cropRect(320, 90)).toEqual(center);
  });

  it('returns the full uncropped picture when tile and picture proportions match', () => {
    expect(cropRect(320, 180)).toEqual({ x: 0, y: 0, w: 1, h: 1, cropped: false });
    expect(cropRect(602, 340, 0.2, 0.8)).toEqual({ x: 0, y: 0, w: 1, h: 1, cropped: false });
  });

  it('matches gridfit.js cropView when scaled to 1600×900 across tile shapes and frames', () => {
    // Include real tiles from the owner's layout plus 2×1, 3×2, 2×3, 1×1, 2×2 tiles.
    const owner = layout(
      [{ cs: 2, rs: 2 }, { cs: 1, rs: 2 }, { cs: 2, rs: 1 }, { cs: 3, rs: 2 }, { cs: 2, rs: 3 }, { cs: 1, rs: 1 }],
      3,
      1436,
      852,
    );
    const tileDims: readonly (readonly [number, number])[] = [
      ...owner.tiles.map((t) => [t.w, t.h] as const),
      [160, 180],
      [320, 90],
      [300, 340],
      [602, 169],
      [400, 400],
      [900, 200],
    ];
    const positions = [0, 0.2, 0.35, 0.5, 0.75, 1];

    for (const [w, h] of tileDims) {
      for (const fx of positions) {
        for (const fy of positions) {
          const rect = cropRect(w, h, fx, fy);
          const [vx, vy, vw, vh] = parseViewBox(ref.cropView(w, h, fx, fy));
          // cropView formats to 1 decimal place (max rounding diff 0.05).
          expect(Math.abs(rect.x * 1600 - vx)).toBeLessThanOrEqual(0.05 + EPS);
          expect(Math.abs(rect.y * 900 - vy)).toBeLessThanOrEqual(0.05 + EPS);
          expect(Math.abs(rect.w * 1600 - vw)).toBeLessThanOrEqual(0.05 + EPS);
          expect(Math.abs(rect.h * 900 - vh)).toBeLessThanOrEqual(0.05 + EPS);
          expect(rect.cropped).toBe(ref.cropView(w, h, fx, fy) !== '0 0 1600 900');

          // Fractions always stay within [0, 1].
          expect(rect.x).toBeGreaterThanOrEqual(0);
          expect(rect.y).toBeGreaterThanOrEqual(0);
          expect(rect.w).toBeGreaterThan(0);
          expect(rect.h).toBeGreaterThan(0);
          expect(rect.x + rect.w).toBeLessThanOrEqual(1 + EPS);
          expect(rect.y + rect.h).toBeLessThanOrEqual(1 + EPS);
        }
      }
    }
  });

  it('handles pictures that are not 16:9 (4:3, 9:16, 21:9)', () => {
    // 4:3 picture in a 16:9 tile: tile is wider than picture -> crops vertically to 75%.
    const top43 = cropRect(320, 180, 0.5, 0, 4 / 3);
    expect(top43.cropped).toBe(true);
    expect(top43.x).toBe(0);
    expect(top43.w).toBe(1);
    expect(Math.abs(top43.y - 0)).toBeLessThanOrEqual(EPS);
    expect(Math.abs(top43.h - 0.75)).toBeLessThanOrEqual(EPS);

    const mid43 = cropRect(320, 180, 0.5, 0.5, 4 / 3);
    expect(Math.abs(mid43.y - 0.125)).toBeLessThanOrEqual(EPS);
    expect(Math.abs(mid43.h - 0.75)).toBeLessThanOrEqual(EPS);

    const bot43 = cropRect(320, 180, 0.5, 1, 4 / 3);
    expect(Math.abs(bot43.y - 0.25)).toBeLessThanOrEqual(EPS);
    expect(Math.abs(bot43.h - 0.75)).toBeLessThanOrEqual(EPS);

    // 4:3 picture in a 4:3 tile: no crop.
    expect(cropRect(400, 300, 0.2, 0.8, 4 / 3)).toEqual({
      x: 0,
      y: 0,
      w: 1,
      h: 1,
      cropped: false,
    });

    // 4:3 picture in a taller 1×2 tile (8:9): tile is narrower -> crops horizontally to (8/9)/(4/3) = 2/3.
    const tall43 = cropRect(160, 180, 1, 0.5, 4 / 3);
    expect(tall43.cropped).toBe(true);
    expect(Math.abs(tall43.w - 2 / 3)).toBeLessThanOrEqual(EPS);
    expect(Math.abs(tall43.x - 1 / 3)).toBeLessThanOrEqual(EPS);
    expect(tall43.y).toBe(0);
    expect(tall43.h).toBe(1);

    // 21:9 ultrawide picture in a 16:9 tile: crops horizontally to 16/21.
    const ultra = cropRect(320, 180, 0.5, 0.5, 21 / 9);
    expect(ultra.cropped).toBe(true);
    expect(Math.abs(ultra.w - 16 / 21)).toBeLessThanOrEqual(EPS);
    expect(Math.abs(ultra.x - (1 - 16 / 21) / 2)).toBeLessThanOrEqual(EPS);
    expect(ultra.y).toBe(0);
    expect(ultra.h).toBe(1);
  });

  it('clamps out-of-range or non-finite frame positions safely', () => {
    expect(cropRect(160, 180, -2, 0.5)).toEqual({ x: 0, y: 0, w: 0.5, h: 1, cropped: true });
    expect(cropRect(160, 180, 5, 0.5)).toEqual({ x: 0.5, y: 0, w: 0.5, h: 1, cropped: true });
    expect(cropRect(160, 180, NaN, Infinity)).toEqual({ x: 0.25, y: 0, w: 0.5, h: 1, cropped: true });
  });
});
