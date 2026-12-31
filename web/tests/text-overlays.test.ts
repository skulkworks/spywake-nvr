import { expect, test, vi } from 'vitest';
import fixture from '../../crates/sw-wire/fixtures/text-overlays-v1.json';
import type { Profile, TextAnchor, TextOverlay } from '../src/lib/sw/api';
import type { Rect } from '../src/lib/sw/box-paint';
import type { CanvasContext } from '../src/lib/sw/decoder';
import { cameraTextConfig, expandText, parsePattern } from '../src/lib/sw/text-overlay-format';
import { layoutText, paintText, textFor } from '../src/lib/sw/text-overlays';

const config = cameraTextConfig(fixture.name, undefined, null, fixture.zone);
const measure = () => ({ width: (text: string) => [...text].length * fixture.geometry.advance, font: 'test' });
const row = (anchor: TextAnchor, template = 'A'): TextOverlay => ({ anchor, template, margin_pct: 2, enabled: true });
const bounds = fixture.geometry.picture as Rect;

test.each(fixture.expanded)('expands $template at $iso', ({ template, iso, runs, ...frame }) => {
  expect(expandText(template, config, {
    ...frame, stream: frame.stream as Profile, pts: iso ? Date.parse(iso) * 1000 : undefined,
  })).toEqual(runs);
});

test('rejects unsupported, incomplete and unquoted patterns', () => {
  for (const invalid of ['HH:mm:ss.SSS', 'YYYY-MM-dd', 'HH:mm {xx}', "HH:mm 'local", 'MM\nHH', 'y'.repeat(65)]) {
    expect(parsePattern(invalid), invalid).toBeNull();
  }
});

test.each(Object.entries(fixture.geometry.positions))('anchors %s clear of fixed control bands', (anchor, [x, y]) => {
  const [line] = layoutText({ ...config, style: { ...config.style, edge: 'none' }, rows: [row(anchor as TextAnchor)] },
    {}, bounds, measure, fixture.geometry.insets);
  expect(line.rect[0]).toBeCloseTo(x, 2);
  expect(line.rect[1]).toBeCloseTo(y, 2);
});

test.each(fixture.geometry.stacks)('lays out $name', ({ picture, insets, rows, lines, style }) => {
  const result = layoutText({ ...config, rows: rows as TextOverlay[], style: { ...config.style, ...(style as Partial<typeof config.style>) } },
    {}, picture as Rect, measure, insets);
  expect(result.map(({ runs }) => runs.map(({ text }) => text).join(''))).toEqual(lines.map(({ text }) => text));
  for (const [i, { rect }] of result.entries()) {
    rect.forEach((value, j) => expect(value).toBeCloseTo(lines[i].rect[j], 2));
  }
});

test('reuses measured advances and text rectangles when expanded text is unchanged', () => {
  const measureText = vi.fn((text: string) => ({ width: [...text].length * 10 }));
  const fillText = vi.fn();
  const context = { canvas: { width: 480, height: 240 }, save() {}, restore() {}, scale() {}, measureText, fillText } as unknown as CanvasContext;
  const painter = { ratio: 1, shown: null };
  const text = { ...config, rows: [row('top_left', '{time}{rec}')] };
  const first = textFor(context, painter, text, { pts: 1_000_000, recorded: true });
  paintText(context, first, 1);
  expect(measureText).toHaveBeenCalled();
  const paint = fillText.mock.calls.slice();
  measureText.mockClear();
  fillText.mockClear();

  const second = textFor(context, painter, text, { pts: 1_050_000, recorded: true });
  paintText(context, second, 1);
  expect(measureText).not.toHaveBeenCalled();
  expect(second).toBe(first);
  expect(fillText.mock.calls).toEqual(paint);

  const moved = textFor(context, painter, text, { pts: 1_050_000, recorded: true }, { top: 30, bottom: 0, left: 0, right: 0 });
  expect(moved).not.toBe(first);
});
