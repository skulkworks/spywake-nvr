import { expect, it } from 'vitest';
import { PAINT_LOG, PAINT_ENTRIES } from '../src/lib/sw/paint-log';
import type { Paint } from '../src/lib/sw/playback';

// The specs' paint log is bounded by box entries (a paint is one, and one more per box), on the
// worker and on the page, and says how many paints it let go, so a spec fails rather than passing on part of it.
const paint = (ptsUs: number, boxes: number): Paint => ({ ptsUs, boxes: new Array(boxes).fill({ id: 'box', faint: false }) });

it('keeps the newest paints of an engine up to its box entries, and counts the ones it let go', () => {
  const owner = {};
  PAINT_LOG.logPaint(owner, paint(0, 10));
  PAINT_LOG.logPaint(owner, paint(1, 10));
  expect(PAINT_LOG.takePaints(owner)).toEqual({ paints: [paint(0, 10), paint(1, 10)], dropped: 0 });
  // 11 + 11 + (PAINT_ENTRIES - 20) entries is two more than kept: the oldest paint goes.
  PAINT_LOG.logPaint(owner, paint(2, 10));
  PAINT_LOG.logPaint(owner, paint(3, 10));
  PAINT_LOG.logPaint(owner, paint(4, PAINT_ENTRIES - 21));
  const { paints, dropped } = PAINT_LOG.takePaints(owner);
  expect([paints.map(({ ptsUs }) => ptsUs), dropped]).toEqual([[3, 4], 1]);
  expect(PAINT_LOG.takePaints(owner)).toEqual({ paints: [], dropped: 0 });
});

it('keeps the newest paints on the page up to its box entries, adding the worker’s count to its own', () => {
  const kept = PAINT_LOG.kept();
  PAINT_LOG.keep(kept, [paint(0, 10), paint(1, 10)], 0);
  expect(kept).toMatchObject({ paints: [paint(0, 10), paint(1, 10)], entries: 22, dropped: 0 });
  PAINT_LOG.keep(kept, [paint(2, PAINT_ENTRIES - 22)], 3);
  expect([kept.paints.map(({ ptsUs }) => ptsUs), kept.entries, kept.dropped]).toEqual([[1, 2], PAINT_ENTRIES - 10, 4]);
});
