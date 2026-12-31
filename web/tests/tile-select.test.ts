import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import type { GesturePointer } from '../src/ui/picture-gestures';
import { forgetZoom, keepZoom, keptZoom, UNZOOMED, viewOf, zoomShown } from '../src/ui/picture-zoom';
import { pictureBox, shownPart } from '../src/ui/tile-picture';
import { TileSelect, type TilePicture } from '../src/ui/tile-select';

// What this was made for: a drag on a tile of the web's grid did not open the camera zoomed to the part
// dragged over, as the Mac app's does; the selection was white, not orange; and the zoom moved there in jerks.

const source = (name: string) => readFileSync(join(import.meta.dirname, '../src/ui', name), 'utf8');
const mouse = (x: number, y: number, extra: Partial<GesturePointer> = {}): GesturePointer =>
  ({ id: 1, x, y, kind: 'mouse', button: 0, modifier: false, ...extra });
const tile = (w: number, h: number, frame: { x: number; y: number } | null = null, aspect = 16 / 9, minShown = 0): TilePicture => {
  const picture = pictureBox(w, h, { cs: 1, rs: 1 }, frame, aspect, minShown);
  return { picture, part: shownPart(picture, w, h) };
};
const WHOLE = tile(320, 180);
const click = { detail: 1 };

describe('a mouse drag over a grid tile', () => {
  it('selects that part of the picture, and its click opens nothing', () => {
    const select = new TileSelect();
    expect(select.down(mouse(80, 45))).toBe(true);
    expect(select.move(mouse(240, 135), WHOLE)).toEqual({ left: 80, top: 45, width: 160, height: 90 });
    expect(select.up(mouse(240, 135), WHOLE)).toEqual({ x0: 0.25, y0: 0.25, x1: 0.75, y1: 0.75 });
    expect(select.swallows(click)).toBe(true);
    expect(select.swallows({ detail: 0 })).toBe(false);
  });

  it('counts in the whole picture on a tile in Fill, framed off its centre too', () => {
    // A 16:9 picture covering a square tile is 320 px wide on 180, framed at its right: 140 px are cut off at the left.
    const filled = tile(180, 180, { x: 1, y: 0.5 });
    const select = new TileSelect();
    select.down(mouse(20, 0));
    // Past the tile's edge, it stops there.
    const part = select.up(mouse(400, 90), filled)!;
    expect(part.x0).toBeCloseTo(160 / 320, 9);
    expect(part.x1).toBeCloseTo(1, 9);
    expect(part.y0).toBeCloseTo(0, 9);
    expect(part.y1).toBeCloseTo(0.5, 9);
  });

  it('selects nothing within 12 px, where the press is still a click', () => {
    const select = new TileSelect();
    select.down(mouse(80, 45));
    expect(select.move(mouse(88, 53), WHOLE)).toBeNull();
    expect(select.up(mouse(88, 53), WHOLE)).toBeNull();
    expect(select.swallows(click)).toBe(false);
  });

  it('selects nothing after Esc or from the black beside the picture, and opens nothing', () => {
    const select = new TileSelect();
    expect(select.escape()).toBe(false);
    select.down(mouse(80, 45));
    expect(select.escape()).toBe(true);
    expect(select.move(mouse(240, 135), WHOLE)).toBeNull();
    expect(select.up(mouse(240, 135), WHOLE)).toBeNull();
    expect(select.swallows(click)).toBe(true);
    // A 4:3 picture whole in a 16:9 tile: 40 px of black at each side.
    const fitted = tile(320, 180, null, 4 / 3, 1);
    select.down(mouse(10, 45));
    expect(select.up(mouse(240, 135), fitted)).toBeNull();
    expect(select.swallows(click)).toBe(true);
    // The next press starts afresh.
    select.down(mouse(80, 45));
    select.up(mouse(80, 45), WHOLE);
    expect(select.swallows(click)).toBe(false);
  });

  it('is for the mouse’s main button alone, and not while arranging', () => {
    const select = new TileSelect();
    expect(select.down(mouse(80, 45, { kind: 'touch' }))).toBe(false);
    expect(select.down(mouse(80, 45, { button: 2 }))).toBe(false);
    expect(select.down(mouse(80, 45, { secondary: true }))).toBe(false);
    expect(select.up(mouse(240, 135), WHOLE)).toBeNull();
    const text = source('GridTile.svelte');
    expect(text).toContain('if (arrange || !href || !select.down(');
    expect(text).toContain('if (arrange || !href) untrack(dropSelection)');
    // The browser's own drag of a link would take the pointer away.
    expect(text).toContain('draggable="false"');
  });
});

describe('the camera screen', () => {
  it('opens on the part selected on the tile, within its own fit and largest level', () => {
    const part = { x0: 0.5, y0: 0.25, x1: 0.75, y1: 0.5 };
    keepZoom('a', part);
    expect(zoomShown(keptZoom('a'), 16)).toEqual({ level: 4, x: 0.5, y: 0.25 });
    // Fill crops half of the picture's height: what shows is wholly inside the area, around the same centre.
    const view = viewOf(zoomShown(keptZoom('a'), 16, { w: 1, h: 0.5 }), { x: 0, y: 0.25, w: 1, h: 0.5 })!;
    expect(view.h).toBeCloseTo(0.25, 9);
    expect(view.x + view.w / 2).toBeCloseTo(0.625, 9);
    expect(view.y + view.h / 2).toBeCloseTo(0.375, 9);
    expect(zoomShown(keptZoom('a'), 2).level).toBe(2);
    forgetZoom();
    expect(zoomShown(keptZoom('a'), 16)).toBe(UNZOOMED);
    expect(source('CameraScreen.svelte')).toMatch(/zoomAsked = \$state\.raw<[^>]+>\(keptZoom\(cameraId\)\);[\s\S]*const zoom = \$derived\(zoomShown\(zoomAsked, MAX_LEVEL, part, /);
  });

  it('zooms at once, never over several frames', () => {
    const setZoom = /function setZoom\([\s\S]*?\n {2}\}\n/.exec(source('CameraScreen.svelte'))![0];
    expect(setZoom).toContain('zoomAsked = clampZoom(next, MAX_LEVEL, part);');
    expect(setZoom).not.toMatch(/requestAnimationFrame|setTimeout|after\(/);
    // Nothing else writes the zoom.
    expect(source('CameraScreen.svelte').match(/\bzoomAsked = /g)).toHaveLength(2);
  });
});

it('draws the selection in the accent colour on the tile and the camera screen, never in white', () => {
  const tokens = source('tokens.css');
  expect(tokens).toMatch(/--sw-zoom-select-line: var\(--sw-accent\);/);
  expect(tokens).toMatch(/--sw-zoom-select-fill: color-mix\(in srgb, var\(--sw-accent\) 20%, transparent\);/);
  const rule = /\.zoom-selection \{[\s\S]*?\n\}/.exec(source('base.css'))![0];
  expect(rule).toContain('var(--sw-zoom-select-line)');
  expect(rule).toContain('background: var(--sw-zoom-select-fill)');
  expect(rule).not.toMatch(/255|white|#fff/i);
  for (const name of ['GridTile.svelte', 'CameraScreen.svelte']) {
    expect(source(name)).toContain('class="zoom-selection"');
    expect(source(name)).not.toMatch(/\.zoom-selection \{/);
  }
});
