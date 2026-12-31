import { expect, it, vi } from 'vitest';
import { paint } from '../src/lib/sw/decoder';

it('draws a 4K picture into the unchanged tile-sized backing store', () => {
  const context = { canvas: { width: 780, height: 440 }, drawImage: vi.fn() };
  const frame = { displayWidth: 3840, displayHeight: 2160 } as VideoFrame;
  paint(context as unknown as OffscreenCanvasRenderingContext2D, frame);
  expect(context.canvas).toEqual({ width: 780, height: 440 });
  expect(context.drawImage).toHaveBeenCalledWith(frame, 0, 0, 780, 440);
});

it('draws only the part of the picture a zoom shows into the whole canvas, as the whole picture scaled and moved (WebKit ignores a VideoFrame source rectangle)', () => {
  const context = { canvas: { width: 780, height: 440 }, drawImage: vi.fn() };
  const frame = { displayWidth: 3840, displayHeight: 2160 } as VideoFrame;
  paint(context as unknown as OffscreenCanvasRenderingContext2D, frame, { x: 0.25, y: 0.5, w: 0.25, h: 0.25 });
  expect(context.canvas).toEqual({ width: 780, height: 440 });
  // The view's part (x 0.25, y 0.5, a quarter each way) lands on the whole canvas: the picture drawn 4× the canvas,
  // moved left by a quarter of that and up by a half.
  expect(context.drawImage).toHaveBeenCalledWith(frame, -780, -880, 3120, 1760);
  expect(context.drawImage.mock.calls[0]).toHaveLength(5);
});
