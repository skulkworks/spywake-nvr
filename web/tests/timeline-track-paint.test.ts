import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { prepareCoverage, type StreamCoverageInput } from '../src/ui/timeline/coverage';
import type { TimelineEvent } from '../src/ui/timeline/events';
import {
  paintTrack,
  paintTrackOverlay,
  paintTrackPulseStrip,
  paintTrackStatic,
  type PaintContext,
} from '../src/ui/timeline/track-paint';
import {
  PULSE_MAX_ALPHA,
  PULSE_MIN_ALPHA,
  PULSE_STEADY_ALPHA,
  pulseAlphaAt,
  pulseRedrawDue,
} from '../src/ui/timeline/track-redraw';
import { buildTrackScene, sceneWithHover, type TrackScene } from '../src/ui/timeline/track-scene';
import { readTrackTokens } from '../src/ui/timeline/track-tokens';
import { HOUR_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const css = readFileSync(new URL('../src/ui/tokens.css', import.meta.url), 'utf8');
const rootBody = css.slice(css.indexOf('{', css.indexOf(':root')) + 1, css.indexOf('}', css.indexOf(':root')));
const rootTokens = new Map([...rootBody.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
const tokens = readTrackTokens((n) => rootTokens.get(n) ?? '');
const touchBody = css.slice(css.indexOf('{', css.indexOf('[data-pointer="touch"]')) + 1, css.indexOf('}', css.indexOf('[data-pointer="touch"]')));
const touchTokens = new Map([...rootTokens, ...[...touchBody.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()] as const)]);
const touch = readTrackTokens((n) => touchTokens.get(n) ?? '');

type Op = { op: string; args: number[]; fillStyle: string; strokeStyle: string; lineWidth: number; font: string; textAlign: string; text?: string };

/** A stand-in 2D context that records what is drawn and with which colour. `restore` puts back what `save` kept, as a canvas does. */
function recorder() {
  const ops: Op[] = [];
  const state = { fillStyle: '', strokeStyle: '', lineWidth: 1, font: '', textAlign: 'start', textBaseline: 'alphabetic' };
  const kept: (typeof state)[] = [];
  const log = (op: string, args: number[], text?: string) =>
    ops.push({ op, args, fillStyle: state.fillStyle, strokeStyle: state.strokeStyle, lineWidth: state.lineWidth, font: state.font, textAlign: state.textAlign, text });
  const ctx = {
    get fillStyle() { return state.fillStyle; },
    set fillStyle(v: string) { state.fillStyle = v; },
    get strokeStyle() { return state.strokeStyle; },
    set strokeStyle(v: string) { state.strokeStyle = v; },
    get lineWidth() { return state.lineWidth; },
    set lineWidth(v: number) { state.lineWidth = v; },
    get font() { return state.font; },
    set font(v: string) { state.font = v; },
    get textAlign() { return state.textAlign; },
    set textAlign(v: string) { state.textAlign = v; },
    get textBaseline() { return state.textBaseline; },
    set textBaseline(v: string) { state.textBaseline = v; },
    setTransform: (...a: number[]) => log('setTransform', a),
    clearRect: (...a: number[]) => log('clearRect', a),
    fillRect: (...a: number[]) => log('fillRect', a),
    rect: (...a: number[]) => log('rect', a),
    beginPath: () => log('beginPath', []),
    closePath: () => log('closePath', []),
    moveTo: (...a: number[]) => log('moveTo', a),
    lineTo: (...a: number[]) => log('lineTo', a),
    arc: (...a: number[]) => log('arc', a),
    arcTo: (...a: number[]) => log('arcTo', a),
    fill: () => log('fill', []),
    stroke: () => log('stroke', []),
    clip: () => log('clip', []),
    save: () => { kept.push({ ...state }); log('save', []); },
    restore: () => { Object.assign(state, kept.pop()); log('restore', []); },
    fillText: (text: string, x: number, y: number) => log('fillText', [x, y], text),
    // Text measures 0.6 of the font's pixel size a character, as wide in device pixels as the font is set.
    measureText: (text: string) => ({ width: text.length * 0.6 * Number(/([\d.]+)px/.exec(state.font)?.[1] ?? 10) }),
  };
  return { ctx: ctx as unknown as PaintContext, ops };
}

const UTC = 'UTC';
const us = (iso: string): number => Date.parse(iso) * 1_000;
const run = (a: string, b: string) => ({ start_us: us(a), end_us: us(b), recorded_us: us(b) - us(a) });
const NOW = us('2026-12-13T14:30:00Z');
const items: StreamCoverageInput[] = [
  {
    stream: 'main',
    earliest_us: us('2026-12-13T06:00:00Z'),
    runs: [run('2026-12-13T06:00:00Z', '2026-12-13T08:00:00Z'), run('2026-12-13T10:14:00Z', '2026-12-13T14:30:00Z')],
  },
  { stream: 'sub', earliest_us: us('2026-12-13T06:00:00Z'), runs: [run('2026-12-13T09:00:00Z', '2026-12-13T09:30:00Z')] },
];

function sceneFor(widthPx: number, playheadUs = us('2026-12-13T09:00:00Z'), spanUs = 8 * HOUR_US, loaded = ['2026-12-13']): TrackScene {
  const loadedDays = new Set(loaded);
  const view = createTimelineView({ playheadUs, spanUs, widthPx });
  const prepared = prepareCoverage({ items, nowUs: NOW, loadedDays, timeZone: UTC });
  return buildTrackScene({ view, prepared, loadedDays, timeZone: UTC, live: false, sizes: tokens.sizes });
}

function paint(widthPx: number, dpr: number, scene = sceneFor(widthPx)) {
  const r = recorder();
  const width = Math.round(widthPx * dpr);
  const height = Math.round(tokens.sizes.hit * dpr);
  paintTrack({ ctx: r.ctx, width, height, dpr }, scene, tokens, 0);
  return { ...r, width, height, scene };
}

describe('paintTrack', () => {
  it.each([1, 1.5, 2, 3])('puts every filled rectangle on whole device pixels at %s×', (dpr) => {
    const { ops } = paint(1000, dpr);
    const rects = ops.filter((o) => o.op === 'rect' || o.op === 'fillRect');
    expect(rects.length).toBeGreaterThan(20);
    for (const r of rects) for (const v of r.args) expect(Number.isInteger(v), `${r.op} ${r.args}`).toBe(true);
  });

  it('clears the whole backing store with the transform at identity first', () => {
    const { ops, width, height } = paint(1000, 2);
    expect(ops[0]).toMatchObject({ op: 'setTransform', args: [1, 0, 0, 1, 0, 0] });
    expect(ops[1]).toMatchObject({ op: 'clearRect', args: [0, 0, width, height] });
  });

  it.each([
    { dpr: 1, hair: 1 },
    { dpr: 2, hair: 1 },
    { dpr: 3, hair: 2 },
  ])('draws ticks one hairline wide ($hair device px at $dpr×), at the x the model gives', ({ dpr, hair }) => {
    const { ops, scene } = paint(1000, dpr);
    const bottom = Math.round((16 + tokens.sizes.well) * dpr);
    // The gap baseline shares the tick colour; ticks are the ones under the well.
    const tickRects = ops.filter((o) => o.op === 'rect' && o.fillStyle === tokens.colours.tick && o.args[1] >= bottom);
    const plain = scene.ticks.filter((t) => !t.midnight);
    expect(tickRects).toHaveLength(plain.length);
    tickRects.forEach((r, i) => {
      expect(r.args[2]).toBe(hair);
      expect(Math.abs(r.args[0] + hair / 2 - plain[i].x * dpr)).toBeLessThanOrEqual(0.5);
      expect(r.args[3]).toBe(Math.round(tokens.sizes.tick * dpr));
    });
  });

  it.each([1, 2, 3])('draws the playhead %s× as wide as its token, white when not live', (dpr) => {
    const { ops, scene } = paint(1000, dpr);
    const line = ops.find((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.playhead);
    expect(line?.args[2]).toBe(tokens.sizes.playheadWidth * dpr);
    expect(Math.abs(line!.args[0] + line!.args[2] / 2 - scene.playhead!.x * dpr)).toBeLessThanOrEqual(0.5);
    const knob = ops.find((o) => o.op === 'arc');
    expect(knob?.args[2]).toBe((tokens.sizes.knob / 2) * dpr);
    expect(knob?.args[0]).toBe(line!.args[0] + line!.args[2] / 2);
  });

  it.each([
    { pointer: 'mouse', dpr: 1 },
    { pointer: 'mouse', dpr: 2 },
    { pointer: 'mouse', dpr: 3 },
    { pointer: 'touch', dpr: 1 },
    { pointer: 'touch', dpr: 2 },
    { pointer: 'touch', dpr: 3 },
  ])('keeps the $pointer knob and its ring inside the canvas at $dpr×, half a CSS pixel or more below its top', ({ pointer, dpr }) => {
    const t = pointer === 'touch' ? touch : tokens;
    expect(t.sizes.knob).toBe(pointer === 'touch' ? 16 : 12);
    const r = recorder();
    const s = sceneFor(1000);
    paintTrack({ ctx: r.ctx, width: 1000 * dpr, height: Math.round(t.sizes.hit * dpr), dpr }, { ...s, wellTop: t.sizes.head }, t, 0);
    const arcs = r.ops.filter((o) => o.op === 'arc');
    const fill = arcs[0];
    const ringIndex = r.ops.findIndex((o) => o.op === 'stroke' && o.strokeStyle === t.colours.playheadRing);
    const ring = r.ops.slice(0, ringIndex).filter((o) => o.op === 'arc').at(-1)!;
    const stroke = r.ops[ringIndex];
    // The knob is its token wide, ring and all.
    expect(fill.args[2]).toBe((t.sizes.knob / 2) * dpr);
    expect(ring.args[2] + stroke.lineWidth / 2).toBe(fill.args[2]);
    // Its top is at least half a CSS pixel below the canvas's top, on a whole device pixel.
    const top = ring.args[1] - ring.args[2] - stroke.lineWidth / 2;
    expect(top).toBeGreaterThanOrEqual(0.5 * dpr);
    expect(Number.isInteger(top)).toBe(true);
    expect(fill.args[1] - fill.args[2]).toBe(top);
    // And it still sits in the head, over the well's top edge at most by its ring.
    expect(fill.args[1] + fill.args[2]).toBeLessThanOrEqual((t.sizes.head + 1) * dpr);
  });

  describe('well labels', () => {
    // The stand-in measures 0.6 of the font size a character: "Loading yesterday…" in 10.5 px type is 113.4 px.
    const label = 'Loading yesterday…';
    const textPx = (text: string) => text.length * 0.6 * tokens.sizes.wellLabelSize;
    const withLoading = (x2: number): TrackScene => ({
      ...sceneFor(1000),
      loading: [{ x1: -50, x2, label, labelX: x2 / 2 }],
    });
    const written = (ops: Op[]) => ops.filter((o) => o.op === 'fillText' && o.text === label);

    it.each([1, 2, 3])('leaves out the label of a loading stretch 92 px wide at the left edge at %s×', (dpr) => {
      expect(textPx(label)).toBeGreaterThan(92);
      expect(written(paint(1000, dpr, withLoading(92)).ops)).toEqual([]);
    });

    it.each([1, 2, 3])('writes the label of the same stretch 160 px wide inside its bounds and the well at %s×', (dpr) => {
      const { ops } = paint(1000, dpr, withLoading(160));
      const [text] = written(ops);
      expect(text).toBeDefined();
      const half = (textPx(label) * dpr) / 2;
      expect(text.args[0]).toBe(80 * dpr);
      expect(text.args[0] - half).toBeGreaterThanOrEqual(tokens.sizes.wellLabelPad * dpr);
      expect(text.args[0] + half).toBeLessThanOrEqual((160 - tokens.sizes.wellLabelPad) * dpr);
      const top = (tokens.sizes.head) * dpr;
      expect(text.args[1]).toBeGreaterThan(top);
      expect(text.args[1]).toBeLessThan((tokens.sizes.head + tokens.sizes.well) * dpr);
      // Written while the well's clip is in force: after the well's clip and before its restore, ahead of the rim.
      const at = ops.indexOf(text);
      const rim = ops.findIndex((o) => o.op === 'stroke' && o.strokeStyle === tokens.colours.wellRim);
      const firstClip = ops.findIndex((o) => o.op === 'clip');
      const wellRestore = ops.slice(0, rim).map((o) => o.op).lastIndexOf('restore');
      expect(firstClip).toBeLessThan(at);
      expect(at).toBeLessThan(wellRestore);
    });

    it('leaves out a gap label that is wider than the visible part of its gap, and writes one that fits', () => {
      const base = sceneFor(1000);
      const gap = (x1: number, x2: number, text: string) => ({ x1, x2, label: text, labelX: (Math.max(x1, 0) + x2) / 2, dashOriginX: x1 });
      // 21 characters, 132.3 px: wider than the 125 px gap; 18 characters, 113.4 px and the padding, fit.
      const scene = { ...base, gaps: [gap(300, 425, 'No recording · 2h 14m'), gap(600, 725, 'No recording · 15m')] };
      const texts = paint(1000, 1, scene).ops.filter((o) => o.op === 'fillText' && o.text?.startsWith('No recording'));
      expect(texts.map((o) => o.text)).toEqual(['No recording · 15m']);
    });
  });

  it('draws the playhead green while live', () => {
    const s = sceneFor(1000);
    const { ops } = paint(1000, 1, { ...s, playhead: { x: s.playhead!.x, live: true } });
    expect(ops.find((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.live)).toBeTruthy();
    expect(ops.find((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.playhead)).toBeUndefined();
  });

  it('fills footage, sub-only and gap baseline in their token colours, inside the well', () => {
    const { ops } = paint(1000, 2);
    const top = 16 * 2;
    const bottom = (16 + tokens.sizes.well) * 2;
    const by = (colour: string) => ops.filter((o) => o.op === 'rect' && o.fillStyle === colour);
    for (const colour of [tokens.colours.coverage, tokens.colours.coverageSub]) {
      expect(by(colour).length).toBeGreaterThan(0);
      for (const r of by(colour)) expect([r.args[1], r.args[3]]).toEqual([top, bottom - top]);
    }
    for (const colour of [tokens.colours.coverageEdge, tokens.colours.coverageSubEdge]) {
      for (const r of by(colour)) expect([r.args[1], r.args[3]]).toEqual([bottom - 6, 6]);
    }
    const dashes = by(tokens.colours.gapLine).filter((o) => o.args[1] < bottom);
    expect(dashes.length).toBeGreaterThan(10);
    for (const d of dashes) expect(d.args[3]).toBe(1);
  });

  it('writes the gap label and leaves out a tick label that would run off an end', () => {
    const { ops, scene } = paint(1000, 1);
    const texts = ops.filter((o) => o.op === 'fillText').map((o) => o.text);
    // 08:00 to 10:14 without main footage, split by sub-only footage 09:00 to 09:30.
    expect(texts).toContain('No recording · 1h');
    // The 44 min gap is 92 px wide at 8 h over 1000 px: too narrow for its label.
    expect(texts.filter((t) => t?.includes('44m'))).toEqual([]);
    const narrow = paint(1000, 1, { ...scene, ticks: [{ x: 3, label: '06:00', midnight: false }, { x: 500, label: '10:00', midnight: false }] });
    expect(narrow.ops.filter((o) => o.op === 'fillText' && o.text?.includes(':')).map((o) => o.text)).toEqual(['10:00']);
  });

  it.each([1, 2, 3])('draws every tick label centred on its tick and inside the track at %s×', (dpr) => {
    const { ops, scene, width } = paint(1000, dpr);
    // Where the text's left edge falls for the alignment in force when it is drawn, as a canvas places it.
    const labels = ops.filter((o) => o.op === 'fillText' && o.args[1] > (scene.wellTop + scene.wellHeight) * dpr).map((o) => {
      const w = o.text!.length * 0.6 * tokens.sizes.tickLabelSize * dpr;
      const left = o.textAlign === 'center' ? o.args[0] - w / 2 : o.textAlign === 'right' || o.textAlign === 'end' ? o.args[0] - w : o.args[0];
      return { text: o.text, left, right: left + w };
    });
    expect(labels.length).toBeGreaterThan(5);
    for (const label of labels) {
      const tick = scene.ticks.find((t) => t.label === label.text)!;
      expect((label.left + label.right) / 2, label.text).toBeCloseTo(tick.x * dpr, 6);
      expect(label.left).toBeGreaterThanOrEqual(0);
      expect(label.right).toBeLessThanOrEqual(width);
    }
  });

  it('hatches a loading day with the hatch colour, moved by the phase', () => {
    const scene = sceneFor(1000, us('2026-12-13T07:00:00Z'), 2 * HOUR_US, []);
    expect(scene.loading.length).toBe(1);
    const lines = (phase: number) => {
      const r = recorder();
      paintTrack({ ctx: r.ctx, width: 1000, height: 84, dpr: 1 }, scene, tokens, phase);
      // Hatch lines start on the well's bottom edge; the well's own outline starts on its top.
      return r.ops.filter((o) => o.op === 'moveTo' && o.args[1] === 16 + tokens.sizes.well).map((o) => o.args[0]);
    };
    const still = lines(0);
    const moved = lines(3);
    expect(still.length).toBeGreaterThan(5);
    expect(moved.map((x, i) => x - still[i])).toEqual(moved.map(() => 3));
  });
});

describe('the knob while a gesture presses the track', () => {
  const states = ['rest', 'pressed', 'snapped'] as const;
  const cases = (['mouse', 'touch'] as const).flatMap((pointer) =>
    [1, 2, 3].flatMap((dpr) => states.map((knob) => ({ pointer, dpr, knob }))),
  );

  it.each(cases)('draws the $pointer knob $knob at $dpr× its token wide, ring inside, top inside the canvas', ({ pointer, dpr, knob }) => {
    const t = pointer === 'touch' ? touch : tokens;
    const want = { rest: t.sizes.knob, pressed: t.sizes.knobPressed, snapped: t.sizes.knobSnapped }[knob];
    const r = recorder();
    const s = sceneFor(1000);
    paintTrack(
      { ctx: r.ctx, width: 1000 * dpr, height: Math.round(t.sizes.hit * dpr), dpr },
      { ...s, wellTop: t.sizes.head, playhead: { ...s.playhead!, knob } },
      t,
      0,
    );
    const arcs = r.ops.filter((o) => o.op === 'arc');
    const fill = arcs[0];
    const ringIndex = r.ops.findIndex((o) => o.op === 'stroke' && o.strokeStyle === t.colours.playheadRing);
    const ring = r.ops.slice(0, ringIndex).filter((o) => o.op === 'arc').at(-1)!;
    const stroke = r.ops[ringIndex];
    expect(fill.args[2]).toBe((want / 2) * dpr);
    expect(ring.args[2] + stroke.lineWidth / 2).toBe(fill.args[2]);
    const top = fill.args[1] - fill.args[2];
    expect(top).toBeGreaterThanOrEqual(0.5 * dpr);
    expect(Number.isInteger(top)).toBe(true);
  });

  it('grows the knob pressed, and again snapped', () => {
    const radius = (knob: (typeof states)[number]) => {
      const r = recorder();
      const s = sceneFor(1000);
      paintTrack({ ctx: r.ctx, width: 1000, height: 84, dpr: 1 }, { ...s, playhead: { ...s.playhead!, knob } }, tokens, 0);
      return r.ops.find((o) => o.op === 'arc')!.args[2];
    };
    expect(states.map(radius)).toEqual([6, 7, 8]);
  });
});

describe('painting marks, stripes, cluster pills, motion ticks, selected bracket and active pulse', () => {
  const ev = (
    id: string,
    startIso: string,
    durationSec: number,
    classes: TimelineEvent['classes'],
    active = false,
  ): TimelineEvent => ({
    id,
    startUs: us(startIso),
    endUs: us(startIso) + durationSec * SEC_US,
    classes,
    active,
  });

  function eventScene(
    widthPx: number,
    events: readonly TimelineEvent[],
    opts: { pointer?: 'mouse' | 'touch'; selectedEventId?: string | null; spanUs?: number; playheadIso?: string } = {},
  ): TrackScene {
    const pointer = opts.pointer ?? 'mouse';
    const t = pointer === 'touch' ? touch : tokens;
    const loadedDays = new Set(['2026-12-13']);
    const view = createTimelineView({
      playheadUs: us(opts.playheadIso ?? '2026-12-13T12:00:00Z'),
      spanUs: opts.spanUs ?? 2 * HOUR_US,
      widthPx,
    });
    const prepared = prepareCoverage({ items, nowUs: NOW, loadedDays, timeZone: UTC });
    return buildTrackScene({
      view,
      prepared,
      loadedDays,
      timeZone: UTC,
      live: false,
      events,
      pointer,
      selectedEventId: opts.selectedEventId ?? null,
      sizes: t.sizes,
    });
  }

  it.each([1, 1.5, 2, 3])('places every mark, stripe, pill, motion tick, bracket and pulse on whole device pixels at %s×', (dpr) => {
    const events: TimelineEvent[] = [
      ev('two-cls', '2026-12-13T13:15:00Z', 90, ['animal', 'person']),
      ev('c1', '2026-12-13T13:30:00Z', 15, ['person']),
      ev('c2', '2026-12-13T13:30:25Z', 15, ['vehicle']),
      ev('c3', '2026-12-13T13:30:50Z', 15, ['animal']),
      ev('mot', '2026-12-13T13:50:00Z', 30, ['motion']),
      ev('active', '2026-12-13T14:20:00Z', 20, ['vehicle'], true),
    ];
    const s = eventScene(1000, events, { selectedEventId: 'two-cls', playheadIso: '2026-12-13T14:30:00Z' });
    const { ops } = paint(1000, dpr, s);
    const rects = ops.filter((o) => o.op === 'rect' || o.op === 'fillRect');
    expect(rects.length).toBeGreaterThanOrEqual(20);
    for (const r of rects) {
      for (const v of r.args) expect(Number.isInteger(v), `${r.op} ${r.args}`).toBe(true);
    }
  });

  it('paints a two-class mark with primary fill, clipped secondary bottom stripe, and orange bracket under the playhead', () => {
    const events = [ev('sel', '2026-12-13T11:30:00Z', 120, ['vehicle', 'person'])];
    const s = eventScene(1000, events, { selectedEventId: 'sel' });
    const { ops } = paint(1000, 2, s);

    // Primary fill is person (orange), secondary bottom stripe is vehicle (blue), both before playhead
    const personFillIdx = ops.findIndex((o) => o.op === 'fill' && o.fillStyle === tokens.colours.person);
    const vehicleStripeIdx = ops.findIndex((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.vehicle);
    const bracketRects = ops.filter((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.accent && o.args[1] < 16 * 2);
    const playheadIdx = ops.findIndex((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.playhead);

    expect(personFillIdx).toBeGreaterThan(0);
    expect(vehicleStripeIdx).toBeGreaterThan(personFillIdx);
    expect(ops[vehicleStripeIdx].args[3]).toBe(tokens.sizes.markStripe * 2);
    expect(bracketRects).toHaveLength(3); // top bar + left leg + right leg in the 16 px head
    expect(ops.indexOf(bracketRects[0])).toBeLessThan(playheadIdx);
  });

  it('paints a cluster pill with class segments in PRIMARY_CLASS_ORDER and its count in dark ink', () => {
    const events = [
      ev('c1', '2026-12-13T11:00:00Z', 15, ['person']),
      ev('c2', '2026-12-13T11:00:25Z', 15, ['vehicle']),
      ev('c3', '2026-12-13T11:00:50Z', 15, ['animal']),
    ];
    const s = eventScene(1000, events);
    const { ops } = paint(1000, 2, s);

    const segRects = ops.filter(
      (o) =>
        o.op === 'fillRect' &&
        (o.fillStyle === tokens.colours.person ||
          o.fillStyle === tokens.colours.vehicle ||
          o.fillStyle === tokens.colours.animal),
    );
    expect(segRects.map((r) => r.fillStyle)).toEqual([
      tokens.colours.person,
      tokens.colours.vehicle,
      tokens.colours.animal,
    ]);
    // Adjacent segments meet with no gap
    expect(segRects[0].args[0] + segRects[0].args[2]).toBe(segRects[1].args[0]);
    expect(segRects[1].args[0] + segRects[1].args[2]).toBe(segRects[2].args[0]);

    const countText = ops.find((o) => o.op === 'fillText' && o.text === '3');
    expect(countText).toBeDefined();
    expect(countText!.fillStyle).toBe(tokens.colours.clusterInk);
  });

  // No round ends: the colours and the number are enough.
  it('gives a group with a number the same corners as a single event', () => {
    const { ops } = paint(1000, 2, eventScene(1000, [0, 25, 50].map((s, i) => ev(`c${i}`, `2026-12-13T11:00:${String(s).padStart(2, '0')}Z`, 15, ['person']))));
    const first = ops.findIndex((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.person);
    const corners = ops.slice(0, first).filter((o) => o.op === 'arcTo').slice(-4).map((o) => o.args[4]);
    expect(corners).toEqual(Array(4).fill(tokens.sizes.markRadius * 2));
  });

  it('paints plain motion ticks along the bottom of the well, under event marks', () => {
    const events = [
      ev('mot', '2026-12-13T11:00:00Z', 60, ['motion']),
      ev('per', '2026-12-13T11:00:00Z', 60, ['person']),
    ];
    const s = eventScene(1000, events);
    const { ops } = paint(1000, 1, s);

    const motionIdx = ops.findIndex((o) => o.op === 'rect' && o.fillStyle === tokens.colours.motion);
    const markIdx = ops.findIndex((o) => o.op === 'fill' && o.fillStyle === tokens.colours.person);
    expect(motionIdx).toBeGreaterThan(0);
    expect(motionIdx).toBeLessThan(markIdx);
    // Motion tick sits 3 px tall above the 3 px coverage edge + 1 px gap -> y = 16 + 36 - 7 = 45
    expect(ops[motionIdx].args[1]).toBe(45);
    expect(ops[motionIdx].args[3]).toBe(3);
  });

  it('paints camera-reported events in their own token colour', () => {
    const events = [ev('cam', '2026-12-13T11:00:00Z', 60, ['camera'])];
    const s = eventScene(1000, events);
    const { ops } = paint(1000, 1, s);
    expect(tokens.colours.camera).not.toBe(tokens.colours.person);
    expect(tokens.colours.camera).not.toBe(tokens.colours.vehicle);
    expect(tokens.colours.camera).not.toBe(tokens.colours.animal);
    expect(tokens.colours.camera).not.toBe(tokens.colours.unknown);
    expect(tokens.colours.camera).not.toBe(tokens.colours.motion);
    expect(ops.some((o) => o.op === 'fill' && o.fillStyle === tokens.colours.camera)).toBe(true);
  });

  it('paintTrackPulseStrip restores only a narrow strip from base and skips coverage, gaps and ticks', () => {
    const events = [
      ev('closed', '2026-12-13T13:30:00Z', 60, ['person']),
      ev('active', '2026-12-13T14:20:00Z', 10, ['vehicle'], true),
    ];
    const s = eventScene(1000, events, { playheadIso: '2026-12-13T14:30:00Z' });

    // Static pass has no pulse and no playhead
    const stat = recorder();
    paintTrackStatic({ ctx: stat.ctx, width: 2000, height: 168, dpr: 2 }, s, tokens, 0);
    expect(stat.ops.some((o) => o.op === 'fillRect' && o.fillStyle.startsWith('rgba(255, 255, 255,'))).toBe(false);
    expect(stat.ops.some((o) => o.op === 'arc')).toBe(false);

    // Strip pass blits only a narrow vertical strip and paints the pulse rect (no coverage, no ticks)
    const strip = recorder();
    const blits: number[][] = [];
    const stripCtx = Object.assign(strip.ctx, {
      drawImage: (_src: CanvasImageSource, ...args: number[]) => {
        blits.push(args);
      },
    });
    paintTrackPulseStrip(
      { ctx: stripCtx as unknown as Parameters<typeof paintTrackPulseStrip>[0]['ctx'], width: 2000, height: 168, dpr: 2 },
      {} as CanvasImageSource,
      s,
      tokens,
      0.85,
    );
    expect(blits).toHaveLength(1);
    // Strip width is pulseW (4 dev px) + 2 px margin = 6 dev px (out of 2000 dev px canvas!)
    expect(blits[0][2]).toBeLessThanOrEqual(8);
    expect(strip.ops.filter((o) => o.op === 'fillText')).toHaveLength(0);
    const pulseRect = strip.ops.find((o) => o.op === 'fillRect' && o.fillStyle === 'rgba(255, 255, 255, 0.850)');
    expect(pulseRect).toBeDefined();
    expect(pulseRect!.args[2]).toBe(tokens.sizes.markPulseWidth * 2);
  });

  it('leaves the hover hairline and well rim out of paintTrackStatic so paintTrackOverlay draws each once', () => {
    const events = [ev('active', '2026-12-13T14:20:00Z', 10, ['vehicle'], true)];
    const s = sceneWithHover(eventScene(1000, events, { playheadIso: '2026-12-13T14:30:00Z' }), 300);

    const stat = recorder();
    paintTrackStatic({ ctx: stat.ctx, width: 2000, height: 168, dpr: 2 }, s, tokens, 0);
    expect(stat.ops.filter((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.hoverLine)).toHaveLength(0);
    expect(stat.ops.filter((o) => o.op === 'stroke' && o.strokeStyle === tokens.colours.wellRim)).toHaveLength(0);

    const over = recorder();
    paintTrackOverlay({ ctx: over.ctx, width: 2000, height: 168, dpr: 2 }, s, tokens, 0.85);
    expect(over.ops.filter((o) => o.op === 'fillRect' && o.fillStyle === tokens.colours.hoverLine)).toHaveLength(1);
    expect(over.ops.filter((o) => o.op === 'stroke' && o.strokeStyle === tokens.colours.wellRim)).toHaveLength(1);
  });

  it('paints unknown-class object marks with the --sw-unknown token colour', () => {
    const events = [ev('unk', '2026-12-13T11:30:00Z', 60, ['unknown'])];
    const s = eventScene(1000, events);
    const { ops } = paint(1000, 1, s);
    expect(ops.some((o) => o.op === 'fill' && o.fillStyle === tokens.colours.unknown)).toBe(true);
  });

  it('draws local midnight lines over event marks inside the well', () => {
    const events = [ev('cross', '2026-12-13T11:30:00Z', 120, ['person'])];
    const base = eventScene(1000, events);
    const withMidnight: TrackScene = { ...base, midnights: [500] };
    const { ops } = paint(1000, 1, withMidnight);
    const markIdx = ops.findIndex((o) => o.op === 'fill' && o.fillStyle === tokens.colours.person);
    const midnightIdx = ops.findIndex((o) => o.op === 'rect' && o.fillStyle === tokens.colours.midnightLine);
    expect(markIdx).toBeGreaterThan(0);
    expect(midnightIdx).toBeGreaterThan(markIdx);
  });

  it('pulseAlphaAt oscillates between min and max with periodMs and stays steady under reduced motion (0 ms)', () => {
    expect(pulseAlphaAt(0, 0)).toBe(PULSE_STEADY_ALPHA);
    expect(pulseAlphaAt(500, 0)).toBe(PULSE_STEADY_ALPHA);
    expect(pulseAlphaAt(350, 1400)).toBeCloseTo(PULSE_MAX_ALPHA, 5);
    expect(pulseAlphaAt(1050, 1400)).toBeCloseTo(PULSE_MIN_ALPHA, 5);
    expect(pulseRedrawDue(null, PULSE_STEADY_ALPHA)).toBe(true);
    expect(pulseRedrawDue(PULSE_STEADY_ALPHA, PULSE_STEADY_ALPHA)).toBe(false);
    expect(pulseRedrawDue(PULSE_MIN_ALPHA, PULSE_MAX_ALPHA)).toBe(true);
  });
});
