import { readFileSync, writeFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { BoxPainter, DEFAULT_BOX_STYLE, layoutBoxes, type BoxFocus, type BoxStyle, type BoxSurface, type HitGeometry, type LabelSide, type Rect } from '../src/lib/sw/box-paint';
import type { CanvasContext } from '../src/lib/sw/decoder';
import type { DrawnBox } from '../src/lib/sw/overlays';
import { EDGE, YARD } from '../src/ui/boxes-lab/scenes';

type Scene = {
  name: string;
  boxes: readonly DrawnBox[];
  geometry: BoxSurface;
  style?: BoxStyle;
  event?: string[];
  focus?: BoxFocus;
  previous?: Record<string, LabelSide | 'stub'>;
  exclude?: Rect[];
  presses?: { x: number; y: number; touch?: boolean; at?: number; against?: HitGeometry }[];
  reset?: boolean;
};

const file = new URL('../../crates/sw-wire/fixtures/box-layout/v1.json', import.meta.url);
const geometry = (width: number, rest: Partial<BoxSurface> = {}): BoxSurface =>
  ({ width, height: 350, ratio: 1, view: null, shown: null, tile: false, ...rest });
const measure = (text: string, size: number) => text.length * size * 0.52;
const nested: DrawnBox[] = [
  { ...YARD[0], identity: 'outer', trackId: 'outer', x: 0.2, y: 0.2, width: 0.6, height: 0.6 },
  { ...YARD[1], identity: 'inner', trackId: 'handover', x: 0.3, y: 0.3, width: 0.1, height: 0.1 },
];
const scenes: Scene[] = [
  ...[319, 320, 479, 480, 1279, 1280].map(width => ({
    name: `width-${width}`, boxes: [...YARD, { ...YARD[0], identity: 'tiny', x: 0.9, width: 0.001, height: 0.002 }],
    geometry: geometry(width),
  })),
  { name: 'zoom-large-at-two-times', boxes: YARD, geometry: geometry(1280, {
    height: 720, ratio: 2, css: { width: 640, height: 360 }, view: { x: 0.2, y: 0.3, w: 0.5, h: 0.5 },
  }) },
  { name: 'framed-edge', boxes: EDGE, geometry: geometry(494, {
    height: 278, tile: true, shown: { x: 127 / 494, y: 0, w: 240 / 494, h: 1 },
  }) },
  { name: 'event-focus-and-stationary', boxes: YARD, geometry: geometry(640), event: ['car', 'p1'],
    focus: { identity: 'parked', selected: true, pts: 87_000_000, zone: 'Yard' },
    style: { ...DEFAULT_BOX_STYLE, stillLabels: 'on', label: 'confidence' }, previous: { p1: 'below' } },
  { name: 'zoomed-phone-focus', boxes: YARD, geometry: geometry(390, {
    height: 220, view: { x: 0.15, y: 0.25, w: 0.5, h: 0.5 },
  }), focus: { identity: 'p1', selected: false, pts: 4_000_000 } },
  { name: 'region-colour', boxes: [{ ...YARD[0], eventRegion: 'object_removed', dashed: true }],
    geometry: geometry(640), style: { ...DEFAULT_BOX_STYLE, label: 'confidence' } },
  { name: 'stationary-hidden', boxes: YARD, geometry: geometry(640), style: { ...DEFAULT_BOX_STYLE, still: 'hidden' } },
  { name: 'above-right-and-stub', boxes: nested, geometry: geometry(640),
    exclude: [[126, 52, 80, 16], [190, 88, 100, 17], [205, 105, 85, 16], [190, 140, 100, 16]] },
  { name: 'nested-hits-and-handover', boxes: nested, geometry: geometry(640), presses: [
    { x: 201, y: 94 }, { x: 201, y: 120 }, { x: 280, y: 115 },
    { x: 121, y: 130 }, { x: 121, y: 130, touch: true },
    { x: 201, y: 120, at: -14 },
    { x: 201, y: 120, against: { width: 640, height: 350, view: { x: 0.1, y: 0, w: 0.9, h: 1 } } },
  ] },
  { name: 'reset', boxes: nested, geometry: geometry(640), reset: true, presses: [{ x: 201, y: 120, at: 4 }] },
];

function expected(scene: Scene) {
  const { geometry: g, style, focus, event, previous, exclude } = scene;
  const options = { style, focus, event: event && new Set(event), previous: previous && new Map(Object.entries(previous)), exclude };
  const layout = layoutBoxes(scene.boxes, g, measure, options);
  const painter = new BoxPainter();
  painter.ratio = g.ratio;
  // Use the real drawing history for presses, including records too old to keep.
  let time = 0;
  painter.now = () => time;
  const noop = () => {};
  const canvas = { canvas: { width: g.width, height: g.height }, measureText: (s: string) => ({ width: measure(s, Number.parseFloat(canvas.font.split(' ')[1])) }),
    font: '', beginPath: noop, moveTo: noop, arcTo: noop, lineTo: noop, closePath: noop, fill: noop, stroke: noop, setLineDash: noop, fillRect: noop, fillText: noop };
  if (scene.presses) {
    for (let i = -15; i <= 3; i++) {
      time = i;
      painter.draw(canvas as unknown as CanvasContext, scene.boxes, g.view, undefined, { pts: 42 });
    }
    if (scene.reset) {
      time = 4;
      painter.forget();
    }
  }
  return {
    ...layout,
    items: layout.items.map(({ box, ...item }) => ({ identity: box.identity, ...item })),
    sides: Object.fromEntries(layout.sides),
    hits: scene.presses?.map(p => painter.hit(p.x / g.width, p.y / g.height, !!p.touch, p.against, p.at)) ?? [],
  };
}

function compare<T>(actual: T, target: T, tolerance: number): void {
  if (typeof actual === 'number' && typeof target === 'number') {
    expect(Math.abs(actual - target)).toBeLessThanOrEqual(tolerance);
  } else if (actual && target && typeof actual === 'object' && typeof target === 'object') {
    expect(Object.keys(actual).sort()).toEqual(Object.keys(target).sort());
    for (const key of Object.keys(actual) as (keyof T)[]) compare(actual[key], target[key], tolerance);
  } else {
    expect(actual).toEqual(target);
  }
}

it('matches version 1 of the shared box layouts and hits', () => {
  if (process.env.SW_UPDATE_BOX_LAYOUT === '1') {
    const input = { version: 1, tolerance: 0.000001, scenes: scenes.map(scene => ({ ...scene, expected: expected(scene) })) };
    const json = JSON.stringify(input, null, 2).replace(/\[\n(\s*-?\d+(?:\.\d+)?(?:e[+-]?\d+)?,?\n)+\s*\]/g,
      array => array.replace(/\s+/g, ' ').replace('[ ', '[').replace(' ]', ']'));
    writeFileSync(file, json + '\n');
  }
  const fixture = JSON.parse(readFileSync(file, 'utf8')) as {
    version: number; tolerance: number; scenes: (Scene & { expected: ReturnType<typeof expected> })[];
  };
  expect(fixture.version).toBe(1);
  for (const scene of fixture.scenes) {
    // JSON represents the input without undefined optionals.
    const calculated = JSON.parse(JSON.stringify(expected(scene))) as ReturnType<typeof expected>;
    compare(calculated, scene.expected, fixture.tolerance);
  }
});
