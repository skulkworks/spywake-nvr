import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { prepareCoverage } from '../src/ui/timeline/coverage';
import { paintTrack, type PaintContext } from '../src/ui/timeline/track-paint';
import { hoverRedrawDue } from '../src/ui/timeline/track-redraw';
import { buildTrackScene } from '../src/ui/timeline/track-scene';
import { readTrackTokens } from '../src/ui/timeline/track-tokens';
import { HOUR_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

// The hover hairline: in the scene, painted across the well, and redrawn by the track's rule.
const css = readFileSync(new URL('../src/ui/tokens.css', import.meta.url), 'utf8');
const rootBody = css.slice(css.indexOf('{', css.indexOf(':root')) + 1, css.indexOf('}', css.indexOf(':root')));
const root = new Map([...rootBody.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
const tokens = readTrackTokens((n) => root.get(n) ?? '');

const us = (iso: string) => Date.parse(iso) * 1_000;
const NOW = us('2026-12-13T14:30:00Z');
const loadedDays = new Set(['2026-12-13']);
const prepared = prepareCoverage({
  items: [{ stream: 'main', earliest_us: us('2026-12-13T06:00:00Z'), runs: [{ start_us: us('2026-12-13T06:00:00Z'), end_us: NOW, recorded_us: NOW - us('2026-12-13T06:00:00Z') }] }],
  nowUs: NOW,
  loadedDays,
  timeZone: 'UTC',
});

function scene(hoverX?: number | null, widthPx = 1000) {
  const view = createTimelineView({ playheadUs: us('2026-12-13T12:00:00Z'), spanUs: HOUR_US, widthPx });
  return buildTrackScene({ view, prepared, loadedDays, timeZone: 'UTC', live: false, sizes: tokens.sizes, hoverX });
}

function fills(s: ReturnType<typeof scene>, dpr: number) {
  const ops: Array<{ args: number[]; fillStyle: string }> = [];
  let fillStyle = '';
  const noop = () => {};
  const ctx = {
    get fillStyle() { return fillStyle; },
    set fillStyle(v: string) { fillStyle = v; },
    strokeStyle: '', lineWidth: 1, font: '', textAlign: 'start', textBaseline: 'alphabetic',
    setTransform: noop, clearRect: noop, rect: noop, beginPath: noop, closePath: noop, moveTo: noop, lineTo: noop,
    arc: noop, arcTo: noop, fill: noop, stroke: noop, clip: noop, save: noop, restore: noop, fillText: noop,
    fillRect: (...args: number[]) => ops.push({ args, fillStyle }),
    measureText: (t: string) => ({ width: t.length * 6 }),
  };
  paintTrack({ ctx: ctx as unknown as PaintContext, width: Math.round(1000 * dpr), height: Math.round(84 * dpr), dpr }, s, tokens, 0);
  return ops.filter((o) => o.fillStyle === tokens.colours.hoverLine);
}

describe('the hover hairline in the scene', () => {
  it.each([
    { hoverX: undefined, want: null },
    { hoverX: null, want: null },
    { hoverX: 0, want: { x: 0 } },
    { hoverX: 412.5, want: { x: 412.5 } },
    { hoverX: 1000, want: { x: 1000 } },
    { hoverX: -1, want: null },
    { hoverX: 1001, want: null },
  ])('hoverX $hoverX gives $want', ({ hoverX, want }) => {
    expect(scene(hoverX).hover).toEqual(want);
  });
});

describe('painting the hover hairline', () => {
  it.each([1, 2, 3])('fills one CSS pixel at the pointer, across the well, at %ix', (dpr) => {
    const ops = fills(scene(400.25), dpr);
    expect(ops).toHaveLength(1);
    const [x, y, w, h] = ops[0].args;
    const top = Math.round(tokens.sizes.head * dpr);
    expect([y, h]).toEqual([top, Math.round((tokens.sizes.head + tokens.sizes.well) * dpr) - top]);
    expect(w).toBe(Math.max(1, Math.round(dpr)));
    expect(Math.abs(x + w / 2 - 400.25 * dpr)).toBeLessThanOrEqual(0.5);
  });

  it.each([
    [0, 1],
    [0, 2],
    [1000, 1],
    [1000, 2],
    [1000, 3],
    [999.7, 1],
    [0.3, 3],
  ])('keeps the line inside the canvas for a hover at %s px at %ix', (hx, dpr) => {
    const ops = fills(scene(hx), dpr);
    expect(ops).toHaveLength(1);
    const [x, , w] = ops[0].args;
    expect(x).toBeGreaterThanOrEqual(0);
    expect(x + w).toBeLessThanOrEqual(Math.round(1000 * dpr));
    expect(Math.abs(x + w / 2 - hx * dpr)).toBeLessThanOrEqual(w);
  });

  it('paints nothing in the hover colour without a hover', () => {
    expect(fills(scene(null), 2)).toEqual([]);
  });

  it('reads its colour and width from the tokens', () => {
    expect(tokens.colours.hoverLine).toBe('rgba(255, 255, 255, 0.45)');
    expect(tokens.sizes.hoverLineWidth).toBe(1);
  });
});

describe('hoverRedrawDue', () => {
  it.each([
    { drawn: null, next: null, dpr: 1, due: false },
    { drawn: null, next: 10, dpr: 1, due: true },
    { drawn: 10, next: null, dpr: 1, due: true },
    { drawn: 10, next: 10.49, dpr: 1, due: false },
    { drawn: 10, next: 10.5, dpr: 1, due: true },
    { drawn: 10, next: 10.25, dpr: 2, due: true },
    { drawn: 10, next: 10.2, dpr: 2, due: false },
    { drawn: 10, next: 9.8, dpr: 3, due: true },
  ])('drawn $drawn, next $next at $dpr x: $due', ({ drawn, next, dpr, due }) => {
    expect(hoverRedrawDue(drawn, next, dpr)).toBe(due);
  });
});
