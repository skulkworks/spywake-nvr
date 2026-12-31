import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { forgetZoom, keepZoom, keptZoom, zoomShown, zoomToPoint, type BoxPoint, type Zoom } from '../src/ui/picture-zoom';
import { pictureBox, shownPart } from '../src/ui/tile-picture';
import { ScrollOn, TileWheel, type TileUnder, type TileWheelEvent } from '../src/ui/tile-wheel';

// ⌘ with the scroll wheel zoomed an open camera and did nothing on the grid.

/** Where a point of the picture is in the box: `pictureAt` the other way round. */
const boxAt = (zoom: Zoom, point: BoxPoint) => ({ x: (point.x - zoom.x) * zoom.level, y: (point.y - zoom.y) * zoom.level });
const source = (name: string) => readFileSync(join(import.meta.dirname, '../src/ui', name), 'utf8');
/** A tile of 320 × 180 at 100, 50 in the window. */
const tile = (aspect = 16 / 9, minShown = 0): TileUnder => {
  const picture = pictureBox(320, 180, { cs: 1, rs: 1 }, null, aspect, minShown);
  return { left: 100, top: 50, picture, part: shownPart(picture, 320, 180) };
};
const at = (t: number, dy: number, extra: Partial<TileWheelEvent> = {}): TileWheelEvent => ({ x: 340, y: 95, dy, mode: 0, zoomKey: true, t, ...extra });

describe('⌘ scroll over a grid tile', () => {
  it('opens its camera zoomed in on the point under the pointer, once a scroll', () => {
    const wheel = new TileWheel();
    // Not on the tiniest movement.
    expect(wheel.wheel(at(0, -1), tile())).toBeNull();
    expect(wheel.wheel(at(16, -1), tile())).toBeNull();
    expect(wheel.wheel(at(32, -1), tile())).toEqual({ level: 1.5, point: { x: 0.75, y: 0.25 }, x: 340, y: 95 });
    expect(wheel.wheel(at(48, -50), tile())).toBeNull();
    // One slow notch of a mouse, as Chrome sends it, is a scroll of its own.
    expect(wheel.wheel(at(1000, -4), tile())?.level).toBe(1.5);
  });

  it('takes the picture’s nearest edge over the black beside it', () => {
    // A 4:3 picture whole in the tile: 40 px of black at each side.
    expect(new TileWheel().wheel(at(0, -100, { x: 110 }), tile(4 / 3, 1))?.point).toEqual({ x: 0, y: 0.25 });
  });

  it('does nothing scrolled down, scrolled plainly, or where a click opens no camera (arranging, a menu open)', () => {
    const wheel = new TileWheel();
    expect(wheel.wheel(at(0, 100), tile())).toBeNull();
    expect(wheel.wheel(at(1000, -100, { zoomKey: false }), tile())).toBeNull();
    // ⌘ pressed while that scroll's momentum still comes.
    expect(wheel.wheel(at(1100, -100), tile())).toBeNull();
    expect(wheel.wheel(at(1200, -100), tile())).toBeNull();
    expect(wheel.wheel(at(2000, -100), null)).toBeNull();
    const grid = source('GridScreen.svelte');
    expect(grid).toContain("zoomKey && !working && event.target instanceof Element ? event.target.closest<HTMLElement>('a.tile[href]') : null");
    expect(grid).toContain('element && !layerOpen()');
    expect(grid).toContain("addEventListener('wheel', onWheel, { passive: false })");
  });
});

describe('the camera it opens', () => {
  it('has that point as near the pointer as the edges allow, and brings it there as the scroll goes on', () => {
    const point = { x: 0.9, y: 0.5 }, pointer = { x: 0.3, y: 0.5 };
    keepZoom('a', { level: 1.5, point, x: 340, y: 95 });
    const opened = zoomShown(keptZoom('a'), 16, undefined, pointer);
    expect(opened.level).toBe(1.5);
    // The picture's right edge is reached first.
    expect(boxAt(opened, point).x).toBeCloseTo(0.85, 9);
    expect(boxAt(opened, point).y).toBeCloseTo(0.5, 9);
    expect(boxAt(zoomToPoint(8, point, pointer, 16), point).x).toBeCloseTo(0.3, 9);
    forgetZoom();
  });

  it('takes the rest of that scroll, until the key is let go, the pointer moves or it pauses', () => {
    const from = { level: 1.5, point: { x: 0.5, y: 0.5 }, x: 340, y: 95 };
    const rest = new ScrollOn(from, 0);
    expect(rest.takes(at(16, -5))).toBe(true);
    expect(rest.takes(at(600, 5, { x: 344 }))).toBe(true);
    expect(rest.takes(at(616, -5, { zoomKey: false }))).toBe(false);
    expect(rest.takes(at(632, -5))).toBe(false);
    expect(new ScrollOn(from, 0).takes(at(16, -5, { x: 400 }))).toBe(false);
    expect(new ScrollOn(from, 0).takes(at(1500, -5))).toBe(false);
    expect(source('CameraScreen.svelte')).toContain("addEventListener('wheel', onRest, { capture: true, passive: false })");
  });
});
