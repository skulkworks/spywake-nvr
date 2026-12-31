import { describe, expect, it } from 'vitest';
import { parseLayout, serializeLayout, type SavedLayout } from '../src/ui/grid';
import { forgetRefused, refusedLayout, rememberRefused } from '../src/ui/arrange-mode';
import {
  changesPlacement,
  columnsChoices,
  columnsForFitAll,
  draggedFrame,
  drawnLayout,
  dropOver,
  finishWorking,
  framed,
  frameOf,
  layoutChanged,
  moveTo,
  neighbour,
  pickerColumns,
  resetWorking,
  resultLine,
  shownOrder,
  sizeCells,
  sizeWords,
  spanOf,
  startWorking,
  withCols,
  withFrame,
  withShownOrder,
  withSpan,
  type TileBox,
} from '../src/ui/grid-arrange';
import { arrange } from '../src/ui/grid-screen';

const ids = (count: number) => Array.from({ length: count }, (_, index) => `cam-${index + 1}`);
const OWNER: SavedLayout = parseLayout(JSON.stringify({
  v: 1, cols: 3, order: ids(10), spans: { 'cam-1': [2, 2], 'cam-2': [1, 2] }, frames: { 'cam-2': [0.35, 0.5] },
}))!;

describe('the working copy', () => {
  it('starts from Fit all in the catalog order when nothing is saved', () => {
    const working = startWorking(null, ids(3));
    expect(working.cols).toBe(0);
    expect(working.order).toEqual(ids(3));
    expect(working.spans.size).toBe(0);
    expect(finishWorking(working, ids(3))).toBeNull();
  });

  it('starts from the saved layout, with cameras it does not know yet after it', () => {
    const working = startWorking(OWNER, ids(11));
    expect(working.cols).toBe(3);
    expect(working.order).toEqual(ids(11));
    expect(spanOf(working, 'cam-1')).toEqual({ cs: 2, rs: 2 });
    expect(spanOf(working, 'cam-5')).toEqual({ cs: 1, rs: 1 });
    expect(frameOf(working, 'cam-2')).toEqual({ x: 0.35, y: 0.5 });
    expect(frameOf(working, 'cam-1')).toEqual({ x: 0.5, y: 0.5 });
  });

  it('Done with nothing changed stores what was there, so nothing is written', () => {
    const working = startWorking(OWNER, ids(10));
    expect(serializeLayout(finishWorking(working, ids(10))!)).toBe(serializeLayout(OWNER));
    expect(serializeLayout(finishWorking(withCols(working, 4), ids(10))!)).not.toBe(serializeLayout(OWNER));
  });

  it('keeps a frame whatever the span, since in Fill any tile can be cropped', () => {
    let working = startWorking(OWNER, ids(10));
    working = withSpan(working, 'cam-2', { cs: 2, rs: 2 });
    expect(frameOf(working, 'cam-2')).toEqual({ x: 0.35, y: 0.5 });
    const back = withSpan(working, 'cam-2', { cs: 1, rs: 2 });
    expect(parseLayout(serializeLayout(finishWorking(back, ids(10))!))!.frames['cam-2']).toEqual([0.35, 0.5]);
    expect(parseLayout(serializeLayout(finishWorking(working, ids(10))!))!.frames['cam-2']).toEqual([0.35, 0.5]);
  });

  it('a 1×1 span and a centred frame are removed, not kept as values', () => {
    let working = startWorking(OWNER, ids(10));
    working = withSpan(working, 'cam-1', { cs: 1, rs: 1 });
    working = withFrame(working, 'cam-2', { x: 0.5, y: 0.5 });
    expect(working.spans.has('cam-1')).toBe(false);
    expect(working.frames.has('cam-2')).toBe(false);
  });

  it('Reset is Fit all in the catalog order with nothing else', () => {
    const working = resetWorking(['b', 'a']);
    expect(working).toEqual({ cols: 0, order: ['b', 'a'], spans: new Map(), frames: new Map() });
  });

  it('Fit all keeps the order and spans for a later column count, and draws none of them', () => {
    const working = withCols(startWorking(OWNER, ids(10)), 0);
    expect(drawnLayout(working)).toBeNull();
    expect(finishWorking(working, ids(10))).toBeNull();
    const again = withCols(working, 3);
    expect(spanOf(again, 'cam-1')).toEqual({ cs: 2, rs: 2 });
    expect(withCols(working, 9).cols).toBe(6);
  });

  it('draws the working copy as the grid draws a saved layout', () => {
    const working = withSpan(startWorking(OWNER, ids(10)), 'cam-3', { cs: 2, rs: 1 });
    const drawn = arrange(ids(10), drawnLayout(working), 1436, 852);
    expect(drawn.kind).toBe('layout');
    expect(drawn.tiles.find((tile) => tile.id === 'cam-3')).toMatchObject({ cs: 2, rs: 1 });
  });
});

describe('a camera that is not shown now keeps its saved place', () => {
  // cam-3 is hidden: it is in the saved layout but not in the catalog the grid shows.
  const saved = parseLayout(JSON.stringify({
    v: 1, cols: 3, order: ids(5), spans: { 'cam-3': [2, 1] }, frames: { 'cam-3': [0.2, 0.8] },
  }))!;
  const shown = ['cam-1', 'cam-2', 'cam-4', 'cam-5'];

  it('is not in the order drawn', () => {
    expect(shownOrder(startWorking(saved, shown), shown)).toEqual(shown);
  });

  it('keeps its place, span and frame through a move and Done', () => {
    const working = startWorking(saved, shown);
    const moved = withShownOrder(working, shown, dropOver(shown, 'cam-5', 'cam-1'));
    expect(shownOrder(moved, shown)).toEqual(['cam-5', 'cam-1', 'cam-2', 'cam-4']);
    const done = parseLayout(serializeLayout(finishWorking(moved, shown)!))!;
    expect(done.order).toEqual(['cam-5', 'cam-1', 'cam-3', 'cam-2', 'cam-4']);
    expect(done.spans['cam-3']).toEqual([2, 1]);
    expect(done.frames['cam-3']).toEqual([0.2, 0.8]);
  });

  it('is kept when the catalog is empty for a moment at Done', () => {
    const done = finishWorking(startWorking(saved, shown), []);
    expect(done!.order).toEqual(ids(5));
  });

  it('a camera added while arranging goes at the end', () => {
    const working = startWorking(saved, shown);
    expect(shownOrder(working, [...shown, 'cam-9'])).toEqual([...shown, 'cam-9']);
    expect(finishWorking(working, [...shown, 'cam-9'])!.order).toEqual([...ids(5), 'cam-9']);
  });

  it('an ID such as __proto__ is kept like any other', () => {
    const odd = startWorking(null, ['__proto__', 'b']);
    const working = withSpan(withCols(odd, 2), '__proto__', { cs: 2, rs: 1 });
    const done = parseLayout(serializeLayout(finishWorking(working, ['__proto__', 'b'])!))!;
    expect(Object.hasOwn(done.spans, '__proto__')).toBe(true);
    expect(done.spans['__proto__']).toEqual([2, 1]);
  });
});

describe('moving a camera', () => {
  it.each([
    ['later, onto a later camera', ['a', 'b', 'c', 'd'], 'a', 'c', ['b', 'c', 'a', 'd']],
    ['earlier, onto an earlier camera', ['a', 'b', 'c', 'd'], 'd', 'b', ['a', 'd', 'b', 'c']],
    ['onto itself', ['a', 'b', 'c'], 'b', 'b', ['a', 'b', 'c']],
    ['onto one not in the order', ['a', 'b', 'c'], 'a', 'z', ['a', 'b', 'c']],
  ] as const)('%s', (_, order, dragged, over, expected) => {
    expect(dropOver(order, dragged, over)).toEqual(expected);
  });

  it('moves to an index, clamped', () => {
    expect(moveTo(['a', 'b', 'c'], 'a', 9)).toEqual(['b', 'c', 'a']);
    expect(moveTo(['a', 'b', 'c'], 'c', -1)).toEqual(['c', 'a', 'b']);
    expect(moveTo(['a', 'b', 'c'], 'z', 0)).toEqual(['a', 'b', 'c']);
  });
});

describe('the bar', () => {
  it('offers Fit all and 1 to 6, disabling the counts a window cannot show', () => {
    // 1436 px shows 6 columns at 160 px; 640 px shows 3 ((640 + 2) ÷ 162).
    expect(columnsChoices(0, 1436, false).map((c) => [c.label, c.disabled])).toEqual([
      ['Fit all', false], ['1', false], ['2', false], ['3', false], ['4', false], ['5', false], ['6', false],
    ]);
    const narrow = columnsChoices(0, 640, false);
    expect(narrow.filter((c) => c.disabled).map((c) => c.label)).toEqual(['4', '5', '6']);
    expect(narrow.find((c) => c.label === '4')!.title).toBe('This window fits 3 columns');
  });

  it('leaves them out on a phone, but keeps the count chosen', () => {
    expect(columnsChoices(0, 386, true).map((c) => c.label)).toEqual(['Fit all', '1', '2']);
    expect(columnsChoices(3, 386, true).map((c) => [c.label, c.disabled])).toEqual([['Fit all', false], ['1', false], ['2', false], ['3', false]]);
  });

  it.each([
    ['the owner layout on a desktop', OWNER, 10, 1436, 852, '5 rows · fits the window', false],
    ['the owner layout on a phone', OWNER, 10, 386, 742, 'This window fits 2 of 3 columns, so larger tiles are reduced · 7 rows · fits the window', true],
    ['one column of ten on a desktop', { ...OWNER, cols: 1, spans: {}, frames: {} }, 10, 1436, 852, '10 rows · scrolls, tiles would be too small', true],
    ['one camera', { ...OWNER, cols: 2, order: ['cam-1'], spans: {}, frames: {} }, 1, 1436, 852, '1 row · fits the window', false],
  ] as const)('says what the result is: %s', (_, saved, count, W, H, text, warn) => {
    expect(resultLine(startWorking(saved as SavedLayout, ids(count)), ids(count), { width: W, height: H })).toEqual({ text, warn });
  });

  it('says what Fit all does, and when there is nothing to arrange', () => {
    expect(resultLine(resetWorking(ids(10)), ids(10), { width: 1436, height: 852 })).toEqual({ text: 'Every camera fits · rows of 3, 3, 4', warn: false });
    expect(resultLine(resetWorking(ids(16)), ids(16), { width: 840, height: 340 })).toEqual({ text: 'Scrolls: tiles would be too small', warn: true });
    expect(resultLine(resetWorking([]), [], { width: 1436, height: 852 })).toEqual({ text: 'No cameras to arrange', warn: false });
  });

  it('says when a layout scrolls so that enough of each picture shows, plainly, and what Fit all becomes in Fill', () => {
    const desktop = { width: 1436, height: 852 };
    const upright = { width: 386, height: 742, phoneUpright: true };
    const column = startWorking({ v: 1, cols: 1, order: ids(6), spans: {}, frames: {} } as SavedLayout, ids(6));
    expect(resultLine(startWorking(OWNER, ids(10)), ids(10), desktop, 'fill')).toEqual({ text: '5 rows · fits the window', warn: false });
    expect(resultLine(startWorking(OWNER, ids(10)), ids(10), desktop, 'whole')).toEqual({ text: '5 rows · fits the window', warn: false });
    // Scrolling for the pictures' sake is what the setting asks for.
    expect(resultLine(column, ids(6), desktop, 'fill'))
      .toEqual({ text: '6 rows · scrolls, so each picture keeps at least half of its height', warn: false });
    expect(resultLine(column, ids(6), upright, 'fill'))
      .toEqual({ text: '6 rows · scrolls, so each picture keeps two thirds of its height', warn: false });
    expect(resultLine(column, ids(6), { width: 696, height: 476 }, 'fill')).toEqual({ text: '6 rows · scrolls, tiles would be too small', warn: true });
    expect(resultLine(resetWorking(ids(6)), ids(6), desktop, 'fill')).toEqual({ text: 'Every camera fits · rows of 2, 2, 2', warn: false });
    expect(resultLine(resetWorking(ids(16)), ids(16), { width: 386, height: 500 }, 'fill')).toEqual({ text: 'Scrolls: tiles would be too small', warn: true });
  });

  it('says on a phone held upright when Fit all scrolls rather than crop more than a third', () => {
    expect(resultLine(resetWorking(ids(13)), ids(13), { width: 386, height: 742, phoneUpright: true, aspects: Array(13).fill(4 / 3) }, 'fill'))
      .toEqual({ text: 'Scrolls, so each picture keeps two thirds of itself', warn: false });
  });

  it('goes by the pictures’ proportions, as the grid drawn does', () => {
    const square = { width: 1436, height: 852, aspects: [4 / 3, 4 / 3] };
    expect(resultLine(resetWorking(ids(2)), ids(2), square, 'fill').text).toBe('Every camera fits · rows of 2');
    expect(resultLine(resetWorking(ids(2)), ids(2), { width: 1436, height: 852 }, 'fill').text).toBe('Every camera fits · rows of 1, 1');
  });
});

describe('the size picker', () => {
  it('offers every allowed size in three columns, with the reason for the two it never offers', () => {
    const cells = sizeCells(3);
    expect(cells.map((c) => `${c.cs}×${c.rs}`)).toEqual(['1×1', '2×1', '3×1', '1×2', '2×2', '3×2', '1×3', '2×3', '3×3']);
    expect(cells.filter((c) => !c.available).map((c) => [`${c.cs}×${c.rs}`, c.reason])).toEqual([
      ['3×1', 'Would show under half the picture'], ['1×3', 'Would show under half the picture'],
    ]);
  });

  it('says a size needs more columns than the window shows', () => {
    const two = sizeCells(2);
    expect(two.find((c) => c.cs === 3 && c.rs === 2)!.reason).toBe('Needs 3 columns');
    expect(two.find((c) => c.cs === 2 && c.rs === 2)!.available).toBe(true);
    const one = sizeCells(1);
    expect(one.find((c) => c.cs === 1 && c.rs === 2)!.reason).toBe('Needs 2 columns');
    expect(one.filter((c) => c.available).map((c) => `${c.cs}×${c.rs}`)).toEqual(['1×1']);
  });

  it('words each size by its span alone, promising nothing about the crop', () => {
    expect(sizeWords({ cs: 1, rs: 1 })).toBe('one cell');
    expect(sizeWords({ cs: 2, rs: 2 })).toBe('square');
    expect(sizeWords({ cs: 3, rs: 3 })).toBe('square');
    expect(sizeWords({ cs: 1, rs: 2 })).toBe('tall');
    expect(sizeWords({ cs: 3, rs: 2 })).toBe('wide');
  });

  it('in Fit all offers the columns picking a size switches to: the longest row, at least 2, no more than the window shows', () => {
    expect(columnsForFitAll(10, { width: 1436, height: 852 })).toBe(4);
    expect(columnsForFitAll(3, { width: 1436, height: 852 })).toBe(2);
    expect(columnsForFitAll(16, { width: 840, height: 340 })).toBe(5);
    expect(columnsForFitAll(10, { width: 386, height: 742 })).toBe(2);
    expect(pickerColumns(resetWorking(ids(10)), 10, { width: 1436, height: 852 })).toBe(4);
    expect(pickerColumns(startWorking(OWNER, ids(10)), 10, { width: 386, height: 742 })).toBe(2);
  });
});

describe('framing', () => {
  // Tiles of the design's owner layout at 1440 × 900 with Whole picture: cells of 300 × 169.
  const tile = (cs: number, rs: number, cw = 300.09, ch = 168.8) => ({ cs, rs, w: cs * cw + (cs - 1) * 2, h: rs * ch + (rs - 1) * 2 });

  it('with Whole picture, only the spans that change the picture’s proportions are framed', () => {
    expect([[1, 1], [2, 2], [3, 3], [1, 2], [2, 1], [3, 2], [2, 3]].map(([cs, rs]) => framed(tile(cs, rs))))
      .toEqual([false, false, false, true, true, true, true]);
  });

  it('in Fill, every tile whose picture is cropped is framed, 1×1 included', () => {
    // The same layout filled: cells of 477 × 201, at the crop limit.
    expect([[1, 1], [2, 2], [3, 3], [1, 2], [2, 1]].map(([cs, rs]) => framed(tile(cs, rs, 477.33, 201.4), 16 / 9, 0)))
      .toEqual([true, true, true, true, true]);
    // A Fill tile that happens to be 16:9 is not.
    expect(framed(tile(1, 1, 477.33, 268.5), 16 / 9, 0)).toBe(false);
    // Nor one of any span whose picture fills it exactly: a 2×1 of 719 × 404, and an upright picture in a 1×2 of 9:16.
    expect(framed({ cs: 2, rs: 1, w: 719, h: 404 }, 16 / 9, 0)).toBe(false);
    expect(framed({ cs: 1, rs: 2, w: 450, h: 800 }, 9 / 16, 0)).toBe(false);
  });

  it('dragging a filled 1×1’s picture moves the part shown up and down', () => {
    // A 477 × 201 cell covered by a 477 × 268.5 picture: 67 px to spare down.
    const moved = draggedFrame({ x: 0.5, y: 0.5 }, 40, -33.5, 477.33, 201.4, { cs: 1, rs: 1 }, 16 / 9, 0);
    expect(moved.x).toBe(0.5);
    expect(moved.y).toBeCloseTo(1, 2);
    expect(draggedFrame({ x: 0.5, y: 0.5 }, 0, 9999, 477.33, 201.4, { cs: 1, rs: 1 }, 16 / 9, 0).y).toBe(0);
    // With Whole picture the same tile shows all of its picture: nothing moves.
    expect(draggedFrame({ x: 0.5, y: 0.5 }, 0, -33.5, 477.33, 201.4, { cs: 1, rs: 1 }, 16 / 9, 1)).toEqual({ x: 0.5, y: 0.5 });
  });

  it('dragging a tall tile’s picture moves the part shown the other way, clamped at the edges', () => {
    // A 1×2 of 300 × 169 cells is 300 × 340; the picture covers it at 604.4 × 340, 304.4 px to spare across.
    const start = { x: 0.5, y: 0.5 };
    const left = draggedFrame(start, 152.2, 0, 300, 340, { cs: 1, rs: 2 }, 16 / 9);
    expect(left.x).toBeCloseTo(0, 3);
    expect(left.y).toBe(0.5);
    const right = draggedFrame(start, -76.1, 40, 300, 340, { cs: 1, rs: 2 }, 16 / 9);
    expect(right.x).toBeCloseTo(0.75, 3);
    expect(right.y).toBe(0.5);
    expect(draggedFrame(start, -9999, 0, 300, 340, { cs: 1, rs: 2 }, 16 / 9).x).toBe(1);
  });

  it('dragging a wide tile’s picture moves the part shown up and down', () => {
    // A 2×1 of 300 × 169 cells is 602 × 169; the picture covers it at 602 × 338.6.
    const moved = draggedFrame({ x: 0.5, y: 0.5 }, 30, -84.8, 602, 168.75, { cs: 2, rs: 1 }, 16 / 9);
    expect(moved.x).toBe(0.5);
    expect(moved.y).toBeCloseTo(1, 2);
  });
});

describe('arrow keys between tiles', () => {
  // The owner layout at 1440 × 900: a 2×2, a 1×2 beside it, then rows of three.
  const tiles: TileBox[] = [
    { id: 'a', x: 0, y: 0, w: 602, h: 340 },
    { id: 'b', x: 604, y: 0, w: 300, h: 340 },
    { id: 'c', x: 0, y: 342, w: 300, h: 169 },
    { id: 'd', x: 302, y: 342, w: 300, h: 169 },
    { id: 'e', x: 604, y: 342, w: 300, h: 169 },
    { id: 'f', x: 0, y: 513, w: 300, h: 169 },
  ];

  it.each([
    ['a', 'ArrowRight', 'b'], ['b', 'ArrowLeft', 'a'], ['a', 'ArrowLeft', null], ['f', 'ArrowRight', null],
    ['a', 'ArrowDown', 'c'], ['b', 'ArrowDown', 'e'], ['e', 'ArrowUp', 'b'], ['c', 'ArrowUp', 'a'], ['d', 'ArrowDown', 'f'],
    ['a', 'ArrowUp', null], ['missing', 'ArrowDown', 'a'],
  ] as const)('from %s, %s goes to %s', (from, key, to) => {
    expect(neighbour(tiles, from, key)).toBe(to);
  });
});

describe('whether Done has anything to store', () => {
  it('a layout only brought up to date with the catalog is unchanged', () => {
    // Saved with five cameras; six are shown now. Done with nothing touched writes nothing.
    const five = parseLayout(JSON.stringify({ v: 1, cols: 3, order: ids(5), spans: { 'cam-1': [2, 2] }, frames: {} }))!;
    const draft = startWorking(five, ids(6));
    expect(finishWorking(draft, ids(6))!.order).toEqual(ids(6));
    expect(layoutChanged(finishWorking(draft, ids(6)), five, ids(6))).toBe(false);
    expect(layoutChanged(finishWorking(withCols(draft, 4), ids(6)), five, ids(6))).toBe(true);
  });

  it('Fit all against Fit all is unchanged, and against a layout is a change', () => {
    expect(layoutChanged(null, null, ids(3))).toBe(false);
    expect(layoutChanged(null, OWNER, ids(10))).toBe(true);
    expect(layoutChanged(OWNER, null, ids(10))).toBe(true);
  });

  it('a camera with no tile is not a change on its own', () => {
    const saved = parseLayout(JSON.stringify({ v: 1, cols: 2, order: ['a', 'hidden', 'b'], spans: { hidden: [1, 2] }, frames: {} }))!;
    const draft = startWorking(saved, ['a', 'b']);
    expect(layoutChanged(finishWorking(draft, ['a', 'b']), saved, ['a', 'b'])).toBe(false);
  });
});

describe('a drop is a move only when it changes placement', () => {
  // The owner layout: a 2×2 and a 1×2 are placed first whatever their order.
  const draft = startWorking(OWNER, ids(10));

  it('a 1×1 dropped on the 2×2 changes nothing on screen', () => {
    const next = dropOver(ids(10), 'cam-3', 'cam-1');
    expect(next.slice(0, 3)).toEqual(['cam-3', 'cam-1', 'cam-2']);
    expect(changesPlacement(draft, ids(10), next, 1436)).toBe(false);
  });

  it('two 1×1 tiles swapping places is a move', () => {
    expect(changesPlacement(draft, ids(10), dropOver(ids(10), 'cam-3', 'cam-4'), 1436)).toBe(true);
  });

  it('the 2×2 dropped after the 1×2 is a move', () => {
    expect(changesPlacement(draft, ids(10), dropOver(ids(10), 'cam-1', 'cam-2'), 1436)).toBe(true);
  });

  it('every new order in Fit all is a move', () => {
    expect(changesPlacement(resetWorking(ids(3)), ids(3), ['cam-2', 'cam-1', 'cam-3'], 1436)).toBe(true);
  });
});

describe('a refused save is kept for the page load', () => {
  it('is remembered per key until a later store succeeds', () => {
    expect(refusedLayout('k')).toBeUndefined();
    rememberRefused('k', '{"v":1}');
    rememberRefused('fit', null);
    expect(refusedLayout('k')).toBe('{"v":1}');
    expect(refusedLayout('fit')).toBeNull();
    expect(refusedLayout('other')).toBeUndefined();
    forgetRefused('k');
    forgetRefused('fit');
    expect(refusedLayout('k')).toBeUndefined();
  });
});
