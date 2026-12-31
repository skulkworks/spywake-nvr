// An open camera's picture has the camera's proportions, whichever stream it comes from. Many sub streams hold the main
// stream's view squeezed narrower.
import { readFileSync } from 'node:fs';
import { afterEach, expect, it, vi } from 'vitest';
import type { Health } from '../src/lib/sw/api';
import type { DrawnBox } from '../src/lib/sw/overlays';
import { capturePicture, savedPart, savedSize } from '../src/lib/sw/snapshot';
import { mainAspect, screenAspect } from '../src/ui/camera-screen';
import { wordTop } from '../src/ui/enhance';
import { paintStill, type StillBitmap } from '../src/ui/stills';

type Four = [number, number, number, number];
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/picture-proportions.json', import.meta.url), 'utf8')) as {
  saved: { picture: [number, number]; main: [number, number] | null; saved: [number, number] }[];
  parts: { why: string; picture: [number, number]; whole: [number, number]; part: Four; enhanced: [number, number] | null; shows: Four; saved: [number, number] }[];
};
afterEach(() => { vi.unstubAllGlobals(); });
const health = { streams: { main: { probe: { width: 3840, height: 2160 } } } } as unknown as Health;

/** Where a still of `width × height` is drawn on a 1600 × 900 canvas: its left, top, width and height. */
function drawn(width: number, height: number, view: Parameters<typeof paintStill>[2] = null) {
  const drawImage = vi.fn();
  const canvas = { clientWidth: 1600, clientHeight: 900, width: 0, height: 0, getContext: () => ({ drawImage, fillRect: () => {} }) } as unknown as HTMLCanvasElement;
  paintStill(canvas, { width, height, close: () => {} } as StillBitmap, view, 1, undefined, {}, undefined, mainAspect(health));
  return drawImage.mock.calls[0].slice(5).map((side: number) => Math.round(side * 1000) / 1000);
}

it('a still is as wide as the video on either stream (28 December 2026: an open camera’s picture jumped in width)', () => {
  for (const [width, height] of [[3840, 2160], [640, 480], [704, 480], [640, 360]]) {
    expect(screenAspect(health, { width, height })).toBe(16 / 9);
    expect(drawn(width, height), `${width} × ${height}`).toEqual([0, 0, 1600, 900]);
    expect(drawn(width, height, { x: 0.25, y: 0.25, w: 0.5, h: 0.5 }), `${width} × ${height}, zoomed`).toEqual([0, 0, 1600, 900]);
  }
});

it.each(shared.saved)('a picture of $picture from a camera of $main is saved at $saved', ({ picture, main, saved }) => {
  expect(savedSize(...picture, main ? main[0] / main[1] : undefined)).toEqual({ width: saved[0], height: saved[1] });
});

const part = ([x, y, w, h]: Four) => ({ x, y, w, h });
const size = ([width, height]: [number, number]) => ({ width, height });

it.each(shared.parts)('a zoomed snapshot is the part on the screen (30 December 2026): $why', ({ picture, whole, part: view, enhanced, shows, saved }) => {
  const got = savedPart({ ...part(view), ...(enhanced && { size: size(enhanced) }) }, ...picture, size(whole))!;
  expect([got.width, got.height]).toEqual(saved);
  [got.x, got.y, got.w, got.h].forEach((each, at) => expect(each).toBeCloseTo(shows[at], 9));
});

it('a zoomed snapshot is drawn from the camera’s own picture, its boxes where they are in it', () => {
  const drawImage = vi.fn(), points: [number, number][] = [];
  vi.stubGlobal('OffscreenCanvas', class {
    constructor(readonly width: number, readonly height: number) {}
    getContext() {
      return { canvas: this, drawImage, setLineDash() {}, beginPath() {}, closePath() {}, stroke() {}, fill() {}, fillRect() {}, fillText() {}, lineTo() {},
        moveTo: (x: number, y: number) => { points.push([x, y]); }, arcTo: (x: number, y: number) => { points.push([x, y]); }, measureText: () => ({ width: 20 }) };
    }
  });
  const frame = { displayWidth: 3840, displayHeight: 2160 } as VideoFrame;
  // Its middle is the middle of the part, and it is half as wide and as high.
  const walker = { identity: 'w', trackId: 'w', x: 0.5625, y: 0.5625, width: 0.125, height: 0.125, classCode: 1, parent: 1, className: 'person', confidence: 1,
    status: 'measured', dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0 } as DrawnBox;
  const made = capturePicture(frame, [walker], undefined, {}, undefined, { x: 0.5, y: 0.5, w: 0.25, h: 0.25 })!;
  expect([made.width, made.height]).toEqual([1920, 1080]);
  expect(drawImage).toHaveBeenLastCalledWith(frame, -3840, -2160, 7680, 4320);
  for (const [x, y] of [[480, 270], [1440, 810]]) expect(points.some((at) => Math.abs(at[0] - x) < 4 && Math.abs(at[1] - y) < 4), `${x}, ${y}`).toBe(true);
  // Not zoomed: all of it, at its own size.
  capturePicture(frame);
  expect(drawImage).toHaveBeenLastCalledWith(frame, 0, 0, 3840, 2160);
});

it('“Enhanced” stands above the camera’s text in its corner of a saved picture', () => {
  const plate = { x: 10, y: 170, width: 80, height: 20, pad: 10 };
  expect(wordTop(plate, [[100, 170, 80, 20], [5, 5, 80, 20]])).toBe(170);
  expect(wordTop(plate, [[5, 145, 60, 20], [5, 169, 90, 26]])).toBe(115);
});
