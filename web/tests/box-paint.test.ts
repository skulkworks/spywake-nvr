import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import textFixture from '../../crates/sw-wire/fixtures/text-overlays-v1.json';
import { BOX, BOX_COLOUR } from '../src/lib/sw/box-paint';

const MISS: HitAnswer = { kind: 'miss' };
const UNANSWERED: HitAnswer = { kind: 'unanswered' };
/** The identity of the box a hit answer names, or null. */
const named = (answer: HitAnswer) => (answer.kind === 'box' ? answer.hit.identity : null);

describe('the tokens', () => {
  const css = readFileSync(new URL('../src/ui/tokens.css', import.meta.url), 'utf8');
  const token = (name: string) => {
    const match = css.match(new RegExp(`${name}:\\s*([^;]+);`));
    expect(match, name).not.toBeNull();
    return match![1].trim();
  };
  const px = (name: string) => Number(token(name).replace(/px$/, ''));
  it('agree with tokens.css', () => {
    expect([px('--sw-box-tier-s'), px('--sw-box-tier-m'), px('--sw-box-tier-l')]).toEqual([BOX.tierS, BOX.tierM, BOX.tierL]);
    expect([px('--sw-box-stroke-s'), px('--sw-box-stroke-m'), px('--sw-box-stroke-l')]).toEqual([BOX.stroke.s, BOX.stroke.m, BOX.stroke.l]);
    expect([px('--sw-box-min-s'), px('--sw-box-min-m'), px('--sw-box-min-l')]).toEqual([BOX.min.s, BOX.min.m, BOX.min.l]);
    expect([px('--sw-box-label-h-m'), px('--sw-box-label-h-l')]).toEqual([BOX.labelH.m, BOX.labelH.l]);
    expect([px('--sw-box-label-size-m'), px('--sw-box-label-size-l')]).toEqual([BOX.labelSize.m, BOX.labelSize.l]);
    expect([px('--sw-box-label-pad'), px('--sw-box-radius'), px('--sw-box-dash'), px('--sw-box-gap'), px('--sw-box-notch')])
      .toEqual([BOX.labelPad, BOX.radius, BOX.dash, BOX.gap, BOX.notch]);
    expect([px('--sw-box-still-alpha'), px('--sw-box-hover-fill')]).toEqual([BOX.stillAlpha, BOX.hoverFill]);
    const rgb = (hex: string) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
    expect([...rgb(token('--sw-person')), 1]).toEqual([...BOX_COLOUR.person]);
    expect([...rgb(token('--sw-vehicle')), 1]).toEqual([...BOX_COLOUR.vehicle]);
    expect([...rgb(token('--sw-animal')), 1]).toEqual([...BOX_COLOUR.animal]);
    expect([...rgb(token('--sw-left-object')), 1]).toEqual([...BOX_COLOUR.leftObject]);
    expect([...rgb(token('--sw-box-label-ink')), 1]).toEqual([...BOX_COLOUR.ink]);
    const rgba = (value: string) => value.replace(/^rgba\(|\)$/g, '').split(',').map(Number);
    expect(rgba(token('--sw-box-unknown'))).toEqual([...BOX_COLOUR.unknown]);
    expect(rgba(token('--sw-box-halo'))).toEqual([...BOX_COLOUR.halo]);
  });
});

import type { CanvasContext } from '../src/lib/sw/decoder';
import type { DrawnBox } from '../src/lib/sw/overlays';
import {
  boxTier, BoxPainter, classColour, DEFAULT_BOX_STYLE, KEPT_DRAWINGS, type HitAnswer, countLayout, HIT_PAD, hitBox, labelTier, labelWord, layoutBoxes, notchFor, paintLayout, probeBoxes, probePoints,
  sameGeometry, snapEdge, type BoxSurface, type DrawnBoxPlace, type LabelSide, type Measure, type Rect,
} from '../src/lib/sw/box-paint';
import { pictureBox, shownPart } from '../src/ui/tile-picture';

const box = (identity: string, x: number, y: number, width: number, height: number, extra: Partial<DrawnBox> = {}): DrawnBox => ({
  identity, trackId: identity, x, y, width, height, classCode: 1, parent: 1, className: 'person', confidence: 0.91, status: 'measured',
  dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0, ...extra,
});
const STILL_LABELS_ON = { ...DEFAULT_BOX_STYLE, stillLabels: 'on' } as const;
const vehicle = { classCode: 2, parent: 2, className: 'vehicle' } as const;
/** A canvas `w × h` CSS px at 1×, showing the whole picture, all of it in view. */
const surface = (w: number, h: number, extra: Partial<BoxSurface> = {}): BoxSurface => ({ width: w, height: h, ratio: 1, view: null, shown: null, tile: false, ...extra });
/** Text 0.6 em a letter: PERSON at 10.5 px is 37.8 px, its tab 37.8 + 3.78 tracking + 12 padding = 53.58 px. */
const measure: Measure = (text, size) => text.length * size * 0.6;
const tab = (text: string, size = 10.5) => measure(text, size) + size * 0.06 * text.length + 12;
/** A box placed at CSS px `[x, y, w, h]` on a canvas `cw × ch`. */
const at = (identity: string, [x, y, w, h]: Rect, cw: number, ch: number, extra: Partial<DrawnBox> = {}) => box(identity, x / cw, y / ch, w / cw, h / ch, extra);
const close = (rect: Rect | null | undefined) => rect?.map((v) => Math.round(v * 100) / 100);

describe('tiers from the drawn width', () => {
  it('chooses the tier by the width the whole picture is drawn at, in CSS px', () => {
    const table: [number, string | null][] = [[0, null], [200, null], [319.9, null], [320, 's'], [479, 's'], [480, 'm'], [1279, 'm'], [1280, 'l'], [3840, 'l']];
    for (const [width, tier] of table) expect(boxTier(width), `${width} px`).toBe(tier);
    expect(boxTier(Number.NaN)).toBeNull();
  });

  it('measures the canvas in CSS px, so a 2× screen draws the same tier, and zoomed the level times the box', () => {
    const tierOf = (extra: Partial<BoxSurface>, w = 640, h = 360) => layoutBoxes([box('a', 0.4, 0.4, 0.1, 0.2)], surface(w, h, extra), measure).tier;
    expect(tierOf({})).toBe('m');
    expect(tierOf({ ratio: 2 }, 1280, 720)).toBe('m');
    expect(tierOf({ ratio: 2 }, 2880, 1620)).toBe('l');
    // A 390 px phone picture: small; zoomed 2×, medium; 4×, large.
    expect(tierOf({}, 390, 219)).toBe('s');
    expect(tierOf({ view: { x: 0.25, y: 0.25, w: 0.5, h: 0.5 } }, 390, 219)).toBe('m');
    expect(tierOf({ view: { x: 0.375, y: 0.375, w: 0.25, h: 0.25 } }, 390, 219)).toBe('l');
    expect(tierOf({}, 300, 169)).toBeNull();
  });

  it('takes the tier and the 480 px label rule from the measured CSS width, not the backing store rounded to pixels', () => {
    // [measured CSS width, device pixel ratio, tier, labels]: the backing store is the width times the ratio, rounded.
    const table: [number, number, string | null, string | null][] = [
      [319.9, 1, null, null], [320, 1, 's', null], [319.9, 1.5, null, null], [320, 1.5, 's', null],
      [479.9, 1, 's', null], [480, 1, 'm', 'm'], [479.9, 1.33, 's', null], [480, 1.33, 'm', 'm'], [480, 1.25, 'm', 'm'],
      [1279.9, 1, 'm', 'm'], [1280, 1, 'l', 'l'], [1279.9, 1.33, 'm', 'm'], [1280, 1.33, 'l', 'l'], [1280, 1.1, 'l', 'l'],
    ];
    for (const [css, ratio, tier, labels] of table) {
      const width = Math.round(css * ratio), height = Math.round(css * 9 / 16 * ratio);
      const layout = layoutBoxes([box('a', 0.4, 0.4, 0.1, 0.2)], surface(width, height, { ratio, css: { width: css, height: css * 9 / 16 } }), measure);
      expect([layout.tier, layout.labels], `${css} px at ${ratio}× (${width} pixels)`).toEqual([tier, labels]);
    }
    // A framed tile: the part that shows is measured too (480 CSS px of a 960 px picture at 1.33×).
    const framed = layoutBoxes([box('a', 0.6, 0.4, 0.1, 0.2)], surface(1277, 718, { ratio: 1.33, css: { width: 960, height: 540 }, shown: { x: 0.5, y: 0, w: 0.5, h: 1 }, tile: true }), measure);
    expect([framed.tier, framed.labels]).toEqual(['m', 'm']);
  });
});

describe('the visible-width rule for labels', () => {
  it('labels from the medium tier, only where the part that shows is 480 px or wider', () => {
    const table: [Parameters<typeof labelTier>, string | null][] = [
      [[null, 2000], null], [['s', 2000], null], [['m', 479], null], [['m', 480], 'm'], [['l', 1920], 'l'], [['l', 390], null],
    ];
    for (const [args, labels] of table) expect(labelTier(...args), JSON.stringify(args)).toBe(labels);
  });

  it('gives a zoomed phone a thicker line and no label, and a framed tile boxes without labels', () => {
    const phone = layoutBoxes([box('a', 0.4, 0.4, 0.1, 0.2)], surface(390, 219, { view: { x: 0.25, y: 0.25, w: 0.5, h: 0.5 } }), measure);
    expect(phone).toMatchObject({ tier: 'm', labels: null });
    expect(phone.items[0]).toMatchObject({ line: 2, label: null, stub: null });
    // A 1×2 framed tile, 240 × 278 px, draws the picture 494 px wide through it.
    const framed = layoutBoxes([box('a', 0.45, 0.4, 0.1, 0.2)], surface(494, 278, { shown: { x: 0.25, y: 0, w: 240 / 494, h: 1 }, tile: true }), measure);
    expect(framed).toMatchObject({ tier: 'm', labels: null });
    expect(framed.items[0].label).toBeNull();
    // A 2×2 featured tile at 640 px: labels.
    expect(layoutBoxes([box('a', 0.45, 0.4, 0.1, 0.2)], surface(640, 360, { tile: true }), measure).items[0].label?.text).toBe('PERSON');
  });
});

describe('colours and words', () => {
  it('colours by the top-level class, and anything else off-white', () => {
    expect(classColour(1)).toEqual([255, 116, 0, 1]);
    expect(classColour(2)).toEqual([79, 134, 198, 1]);
    expect(classColour(3)).toEqual([63, 169, 164, 1]);
    for (const parent of [0, 4, 99, -1]) expect(classColour(parent)).toEqual([242, 241, 238, 0.8]);
  });

  it('names the class, a species, a class from /info.classes, or OBJECT', () => {
    expect(labelWord({ className: 'person' })).toBe('PERSON');
    expect(labelWord({ className: 'deer' })).toBe('DEER');
    expect(labelWord({ className: 'package' })).toBe('PACKAGE');
    expect(labelWord({ className: 'licence_plate' })).toBe('LICENCE PLATE');
    expect(labelWord({ className: 'unknown' })).toBe('OBJECT');
    expect(labelWord({ className: null })).toBe('OBJECT');
  });

  it('gives a species its parent’s colour and its own word, and a class with no parent off-white', () => {
    const layout = layoutBoxes([
      box('deer', 0.1, 0.4, 0.1, 0.2, { classCode: 30, parent: 3, className: 'deer' }),
      box('parcel', 0.5, 0.4, 0.1, 0.2, { classCode: 80, parent: 0, className: 'package' }),
    ], surface(640, 360), measure);
    const byId = Object.fromEntries(layout.items.map((item) => [item.box.identity, item]));
    expect(byId.deer).toMatchObject({ colour: [63, 169, 164, 1], label: { text: 'DEER' } });
    expect(byId.parcel).toMatchObject({ colour: [242, 241, 238, 0.8], label: { text: 'PACKAGE' } });
  });

  it('numbers labelled objects only when two or more of one class are on screen, and adds the confidence when chosen', () => {
    const texts = (boxes: DrawnBox[], options: Parameters<typeof layoutBoxes>[3] = {}) =>
      layoutBoxes(boxes, surface(640, 360), measure, options).items.map((item) => item.label?.text ?? null).sort();
    const one = box('p1', 0.1, 0.4, 0.1, 0.2, { number: 1 });
    const two = box('p2', 0.5, 0.4, 0.1, 0.2, { number: 3 });
    expect(texts([one, two])).toEqual(['PERSON 1', 'PERSON 3']);
    expect(texts([one, box('car', 0.5, 0.4, 0.1, 0.2, vehicle)])).toEqual(['PERSON', 'VEHICLE']);
    // A faint (still) person is labelled like any other, so both are numbered.
    expect(texts([one, { ...two, still: true }], { style: STILL_LABELS_ON })).toEqual(['PERSON 1', 'PERSON 3']);
    expect(texts([one, { ...two, still: true }], { style: { ...STILL_LABELS_ON, still: 'shown' } })).toEqual(['PERSON 1', 'PERSON 3']);
    // Off screen (a zoom): not counted.
    expect(layoutBoxes([one, two], surface(640, 360, { view: { x: 0, y: 0, w: 0.4, h: 1 } }), measure).items.map((item) => item.label?.text ?? null))
      .toEqual(['PERSON', null]);
    // Only labels drawn count: a person that gets a stub does not make the other one a number. Two labels drawn and a
    // third stubbed keep their own numbers (the track's, never renumbered).
    const top = at('p5', [10, 0, 40, 12], 640, 360, { number: 5 });
    const under = at('p2', [10, 40, 12, 12], 640, 360, { number: 2 });
    const laid = (boxes: DrawnBox[]) => Object.fromEntries(layoutBoxes(boxes, surface(640, 360), measure).items.map((item) => [item.box.identity, item.label?.text ?? (item.stub ? 'stub' : null)]));
    expect(laid([top, under])).toEqual({ p2: 'PERSON', p5: 'stub' });
    expect(laid([top, under, { ...two, identity: 'p3', trackId: 'p3' }])).toEqual({ p2: 'PERSON 2', p3: 'PERSON 3', p5: 'stub' });
    expect(texts([one], { style: { ...DEFAULT_BOX_STYLE, label: 'confidence' } })).toEqual(['PERSON 91%']);
  });
});

describe('sizes, order and lines', () => {
  it('never draws a box smaller than the tier’s minimum, centred on the object', () => {
    const tiny = box('far', 0.5, 0.5, 0.001, 0.002);
    for (const [w, h, minimum] of [[400, 225, 8], [640, 360, 12], [1440, 810, 14]]) {
      const [x, y, bw, bh] = layoutBoxes([tiny], surface(w, h), measure).items[0].rect;
      expect([bw, bh]).toEqual([minimum, minimum]);
      expect(x + bw / 2).toBeCloseTo(w * 0.5005, 6);
      expect(y + bh / 2).toBeCloseTo(h * 0.501, 6);
    }
  });

  it('draws larger boxes first and smaller ones on top, ties in identity order', () => {
    const layout = layoutBoxes([
      box('deer', 0.3, 0.5, 0.05, 0.1, { classCode: 3, parent: 3, className: 'deer' }),
      box('car', 0.2, 0.4, 0.4, 0.3, { ...vehicle, still: true }),
      box('b', 0.6, 0.4, 0.1, 0.2), box('a', 0.8, 0.4, 0.1, 0.2),
    ], surface(640, 360), measure);
    expect(layout.items.map((item) => item.box.identity)).toEqual(['car', 'a', 'b', 'deer']);
  });

  it('draws still objects faint (45 %, 1 px thinner, its label as faint), shown, or not at all, as the owner chooses', () => {
    const boxes = [box('car', 0.2, 0.4, 0.4, 0.3, { ...vehicle, still: true, opacity: 0.8 }), box('walker', 0.7, 0.4, 0.1, 0.2)];
    const faint = layoutBoxes(boxes, surface(640, 360), measure, { style: STILL_LABELS_ON }).items[0];
    expect(faint).toMatchObject({ faint: true, line: 1, label: { text: 'VEHICLE', side: 'above' }, stub: null });
    expect(faint.alpha).toBeCloseTo(0.36, 9);
    expect(faint.label!.alpha).toBeCloseTo(0.36, 9);
    expect(layoutBoxes(boxes, surface(1440, 810), measure).items[0].line).toBe(1.5);
    expect(layoutBoxes(boxes, surface(400, 225), measure).items[0].line).toBe(1);
    const shown = layoutBoxes(boxes, surface(640, 360), measure, { style: { ...STILL_LABELS_ON, still: 'shown' } }).items[0];
    expect(shown).toMatchObject({ faint: false, line: 2, alpha: 0.8, label: { text: 'VEHICLE', alpha: 0.8 } });
    expect(layoutBoxes(boxes, surface(640, 360), measure, { style: { ...DEFAULT_BOX_STYLE, still: 'hidden' } }).items.map((item) => item.box.identity))
      .toEqual(['walker']);
  });

  it('keeps parked boxes quiet by default and gives focused boxes their full label', () => {
    const parked = box('parked', 0.2, 0.4, 0.4, 0.3, { ...vehicle, still: true });
    const moving = box('moving', 0.7, 0.4, 0.1, 0.2);
    const layout = (options?: Parameters<typeof layoutBoxes>[3]) => layoutBoxes([parked, moving], surface(640, 360), measure, options);
    expect(layout().items[0]).toMatchObject({ faint: true, label: null, stub: null });
    for (const selected of [false, true]) {
      expect(layout({ focus: { identity: 'parked', selected } }).items[0].label).toMatchObject({ text: 'VEHICLE', alpha: 1 });
    }
    const on = layout({ style: STILL_LABELS_ON });
    expect(on.items[0].label).toMatchObject({ text: 'VEHICLE', alpha: BOX.stillAlpha });
    expect([layout(), on].map(({ items }) => items[1].label?.text)).toEqual(['PERSON', 'PERSON']);
  });

  it('labels a faint box wherever labels are drawn, at its opacity, and takes part in placement like any other', () => {
    const car = box('car', 0.2, 0.4, 0.4, 0.3, { ...vehicle, still: true });
    const walker = box('walker', 0.7, 0.4, 0.1, 0.2);
    const labelled = (layout: ReturnType<typeof layoutBoxes>) => Object.fromEntries(layout.items.map((item) => [item.box.identity, item.label && { text: item.label.text, alpha: item.label.alpha }]));
    // Medium and large tiers: labelled, its tab and ink at 45 %.
    for (const [w, h] of [[640, 360], [1440, 810]]) {
      expect(labelled(layoutBoxes([car, walker], surface(w, h), measure, { style: STILL_LABELS_ON })), `${w} px`).toEqual({ car: { text: 'VEHICLE', alpha: BOX.stillAlpha }, walker: { text: 'PERSON', alpha: 1 } });
    }
    // Where the tier gives no labels (the small tier, a framed tile under 480 px showing, a zoomed phone), none.
    expect(labelled(layoutBoxes([car, walker], surface(400, 225), measure))).toEqual({ car: null, walker: null });
    expect(labelled(layoutBoxes([car, walker], surface(390, 219, { view: { x: 0, y: 0, w: 0.5, h: 0.5 } }), measure))).toEqual({ car: null, walker: null });
    expect(countLayout(layoutBoxes([car, walker], surface(640, 360), measure, { style: STILL_LABELS_ON }))).toMatchObject({ drawn: 2, faint: 1, labels: 2 });
    // It takes its place among the others: a still car under a walker's label goes elsewhere rather than over it.
    const near = at('parked', [100, 40, 120, 60], 640, 360, { ...vehicle, still: true });
    const person = at('person', [100, 30, 30, 60], 640, 360);
    const sides = Object.fromEntries(layoutBoxes([near, person], surface(640, 360), measure, { style: STILL_LABELS_ON }).items.map((item) => [item.box.identity, item.label?.side]));
    expect(sides).toEqual({ person: 'above', parked: 'above-right' });
    // Under the pointer it is drawn as before (faint, filled) and its full label at full strength, also at the small tier.
    const focused = layoutBoxes([car], surface(400, 225), measure, { focus: { identity: 'car', selected: false } }).items[0];
    expect(focused).toMatchObject({ faint: true, focused: true, label: { text: 'VEHICLE', alpha: 1 } });
    expect(focused.alpha).toBeCloseTo(BOX.stillAlpha, 9);
  });

  it('draws the events player’s event in full and every other track faint and unlabelled, unless under the pointer', () => {
    const walker = box('walker', 0.6, 0.4, 0.1, 0.2, { trackId: 'walker-2' });
    const passer = box('passer', 0.1, 0.4, 0.1, 0.2);
    const parked = box('parked', 0.2, 0.6, 0.3, 0.2, { ...vehicle, still: true });
    const laid = (event: Set<string> | null, focus: string | null = null) => Object.fromEntries(layoutBoxes([walker, passer, parked], surface(640, 360), measure,
      { event, style: STILL_LABELS_ON, focus: focus ? { identity: focus, selected: false } : null }).items.map((item) => [item.box.identity, { faint: item.faint, line: item.line, label: item.label?.text ?? null }]));
    // By the ID the track has at the picture (after a handover) or its first one.
    for (const event of [new Set(['walker-2']), new Set(['walker'])]) {
      expect(laid(event)).toEqual({
        walker: { faint: false, line: 2, label: 'PERSON' },
        passer: { faint: true, line: 1, label: null },
        parked: { faint: true, line: 1, label: null },
      });
    }
    // The event's own still track keeps its faint label; none given: every box as usual.
    expect(laid(new Set(['walker', 'parked'])).parked).toEqual({ faint: true, line: 1, label: 'VEHICLE' });
    expect(laid(null)).toEqual({ walker: { faint: false, line: 2, label: 'PERSON 1' }, passer: { faint: false, line: 2, label: 'PERSON 1' }, parked: { faint: true, line: 1, label: 'VEHICLE' } });
    expect(laid(new Set(['walker']), 'passer').passer).toEqual({ faint: true, line: 1, label: 'PERSON 1' });
    const painter = new BoxPainter();
    painter.event = new Set(['walker']);
    expect(painter.draw(recorder().context, [walker, passer, parked])).toMatchObject({ drawn: 3, faint: 2, labels: 1 });
  });

  it('draws a faint label’s tab, ink and stub at the faint box’s opacity', () => {
    const { context, ops } = recorder();
    const places: DrawnBoxPlace[] = [];
    new BoxPainter().draw(context, [at('car', [100, 150, 160, 90], 640, 360, { ...vehicle, still: true })], null, places, { style: STILL_LABELS_ON });
    expect(ops.filter((op) => op.op === 'fill' || op.op === 'text')).toMatchObject([
      { op: 'fill', alpha: BOX.stillAlpha, style: 'rgba(79, 134, 198, 1)' }, { op: 'text', alpha: BOX.stillAlpha, text: 'VEHICLE', style: 'rgba(26, 15, 6, 1)' },
    ]);
    expect(places[0].label).toMatchObject({ text: 'VEHICLE', alpha: BOX.stillAlpha });
    // With no room for a label, the stub is as faint.
    const stub = recorder();
    const crowded = [at('car', [0, 0, 640, 360], 640, 360, { ...vehicle, still: true }), at('p', [0, 0, 640, 10], 640, 360)];
    new BoxPainter().draw(stub.context, crowded, null, undefined, { style: STILL_LABELS_ON });
    expect(layoutBoxes(crowded, surface(640, 360), measure).items[0].stub).toBeNull();
    expect(stub.ops.find((op) => op.op === 'rect')).toMatchObject({ alpha: BOX.stillAlpha });
  });

  it('draws nothing in a tile when the owner chooses no boxes in the grid, and nothing under 320 px', () => {
    const boxes = [box('walker', 0.5, 0.4, 0.1, 0.2)];
    const never = { ...DEFAULT_BOX_STYLE, tiles: 'never' } as const;
    expect(layoutBoxes(boxes, surface(640, 360, { tile: true }), measure, { style: never }).items).toEqual([]);
    expect(layoutBoxes(boxes, surface(640, 360), measure, { style: never }).items).toHaveLength(1);
    expect(layoutBoxes(boxes, surface(318, 179, { tile: true }), measure).items).toEqual([]);
    expect(countLayout(layoutBoxes(boxes, surface(400, 225, { tile: true }), measure))).toMatchObject({ drawn: 1, labels: 0, tier: 's' });
  });

  it('labels a box under the pointer at the small tier, and fills it; a selected box’s line is 1 px thicker', () => {
    const walker = box('walker', 0.5, 0.4, 0.1, 0.2, { firstUs: 1_000_000 });
    const focused = layoutBoxes([walker], surface(400, 225), measure, { focus: { identity: 'walker', selected: false, pts: 9_500_000, zone: 'walkway' } });
    expect(focused.labels).toBeNull();
    expect(focused.items[0]).toMatchObject({ focused: true, selected: false, line: 1.5, label: { text: 'PERSON · 0:08 · walkway', size: 10.5 } });
    expect(layoutBoxes([walker], surface(400, 225), measure).items[0].label).toBeNull();
    expect(layoutBoxes([walker], surface(640, 360), measure, { focus: { identity: 'walker', selected: true } }).items[0]).toMatchObject({ line: 3, selected: true });
  });
});

describe('label placement', () => {
  const W = 640, H = 360, LH = 16;
  const place = (boxes: DrawnBox[], previous?: Map<string, LabelSide>, extra: Partial<BoxSurface> = {}) => {
    const layout = layoutBoxes(boxes, surface(W, H, extra), measure, { previous });
    return Object.fromEntries(layout.items.map((item) => [item.box.identity, { side: item.label?.side ?? null, rect: close(item.label?.rect), stub: close(item.stub) }]));
  };
  const person = tab('PERSON');

  it('goes above at the left, then above at the right, inside at the top left, below, and a stub when none fits', () => {
    const table: { name: string; boxes: DrawnBox[]; expected: Record<string, { side: LabelSide | null; rect?: number[]; stub?: number[] }> }[] = [
      { name: 'above', boxes: [at('a', [100, 100, 60, 80], W, H)], expected: { a: { side: 'above', rect: close([100, 100 - LH, person, LH]) } } },
      { name: 'inside: the top at the picture’s edge, a tall box', boxes: [at('a', [100, 4, 60, 80], W, H)], expected: { a: { side: 'inside', rect: close([100, 4, person, LH]) } } },
      { name: 'below: the top at the edge, a box under 1.6 labels tall', boxes: [at('a', [100, 4, 60, 25], W, H)], expected: { a: { side: 'below', rect: close([100, 29, person, LH]) } } },
      {
        name: 'above at the right: another label in the way, the smaller box first',
        boxes: [at('big', [60, 100, 300, 150], W, H, vehicle), at('small', [100, 100, 30, 60], W, H)],
        expected: { small: { side: 'above', rect: close([100, 84, person, LH]) }, big: { side: 'above-right', rect: close([360 - tab('VEHICLE'), 84, tab('VEHICLE'), LH]) } },
      },
      {
        name: 'a stub: no place fits',
        boxes: [at('c', [10, 0, 40, 12], W, H, { number: 2 }), at('d', [10, 40, 12, 12], W, H)],
        expected: { d: { side: 'above', rect: close([10, 24, tab('PERSON'), LH]) }, c: { side: null, stub: [10, 0, 8, 4] } },
      },
      {
        name: 'inside, at the top left of the part that shows: a box larger than a zoomed view',
        boxes: [at('a', [-40, -100, 500, 700], W, H)], expected: { a: { side: 'inside', rect: close([0, 0, person, LH]) } },
      },
      { name: 'clamped sideways inside the picture', boxes: [at('a', [620, 100, 15, 40], W, H)], expected: { a: { side: 'above', rect: close([W - person, 84, person, LH]) } } },
    ];
    for (const { name, boxes, expected } of table) {
      const result = place(boxes);
      for (const [id, want] of Object.entries(expected)) {
        expect(result[id].side, `${name}: ${id}`).toBe(want.side);
        if (want.rect) expect(result[id].rect, `${name}: ${id}`).toEqual(want.rect);
        if (want.stub) expect(result[id].stub, `${name}: ${id}`).toEqual(want.stub);
      }
    }
  });

  it('keeps last picture’s place while it still fits, and moves at once when it does not', () => {
    expect(place([at('a', [100, 100, 60, 80], W, H)], new Map([['a', 'below']])).a.side).toBe('below');
    expect(place([at('a', [100, 100, 60, 80], W, H)], new Map([['a', 'inside']])).a.side).toBe('inside');
    // Its bottom now at the picture's edge: below no longer fits, so the first that does.
    expect(place([at('a', [100, 280, 60, 80], W, H)], new Map([['a', 'below']])).a.side).toBe('above');
    // Hysteresis is per object: another one's place says nothing.
    expect(place([at('a', [100, 100, 60, 80], W, H)], new Map([['b', 'below']])).a.side).toBe('above');
    const layout = layoutBoxes([at('a', [100, 100, 60, 80], W, H)], surface(W, H), measure, { previous: new Map([['a', 'below']]) });
    expect([...layout.sides]).toEqual([['a', 'below']]);
  });

  it('lets the smallest object choose first, so a small far one keeps its name beside a large near one', () => {
    const result = place([at('near', [100, 100, 200, 200], W, H, vehicle), at('far', [110, 110, 20, 20], W, H, { classCode: 3, parent: 3, className: 'deer' })]);
    expect(result.far).toMatchObject({ side: 'above', rect: close([110, 94, tab('DEER'), LH]) });
    // The near car's label would cover the deer's at its left: at its right instead.
    expect(result.near).toMatchObject({ side: 'above-right', rect: close([300 - tab('VEHICLE'), 84, tab('VEHICLE'), LH]) });
  });

  it('keeps labels inside the part of a framed tile that shows, and labels nothing wholly outside it', () => {
    // A 3×2 framed tile, 960 × 360 px of picture through a 760 px frame from 100 px in.
    const shown = { x: 100 / 960, y: 0, w: 760 / 960, h: 1 };
    const result = Object.fromEntries(layoutBoxes([at('edge', [80, 100, 60, 80], 960, 360), at('out', [10, 100, 40, 80], 960, 360)],
      surface(960, 360, { shown }), measure).items.map((item) => [item.box.identity, item]));
    expect(result.edge.label?.rect[0]).toBeCloseTo(100, 9);
    expect(result.out.label).toBeNull();
    expect(result.out.stub).toBeNull();
  });
});

describe('presses on boxes', () => {
  /** What a press at CSS px `x`, `y` hits on a 640 × 360 canvas, as the box's identity. */
  const press = (boxes: DrawnBox[], x: number, y: number, pad: number = HIT_PAD.mouse, extra: Partial<BoxSurface> = {}) =>
    hitBox(layoutBoxes(boxes, surface(640, 360, extra), measure), x, y, pad)?.box.identity ?? null;
  // A car with a person standing in front of it, and a dog at the person's feet: three overlapping boxes.
  const car = at('car', [100, 100, 300, 150], 640, 360, vehicle);
  const person = at('person', [200, 80, 60, 150], 640, 360);
  const dog = at('dog', [230, 200, 40, 30], 640, 360, { classCode: 3, parent: 3, className: 'dog' });

  it('pads a box by 6 px for a mouse and 10 px for a finger', () => {
    expect(HIT_PAD).toEqual({ mouse: 6, touch: 10 });
    const lone = at('lone', [300, 150, 40, 80], 640, 360);
    expect(press([lone], 320, 190)).toBe('lone');
    expect(press([lone], 345, 190)).toBe('lone');
    expect(press([lone], 347, 190)).toBeNull();
    expect(press([lone], 349, 190, HIT_PAD.touch)).toBe('lone');
    expect(press([lone], 351, 190, HIT_PAD.touch)).toBeNull();
    // Round a corner, by distance.
    expect(press([lone], 344, 234)).toBe('lone');
    expect(press([lone], 345, 235)).toBeNull();
  });

  it('takes a label first, then the smallest box the point is inside, then padding', () => {
    // The person's label sits above it, inside the car: a press on it is the person's.
    const layout = layoutBoxes([car, person, dog], surface(640, 360), measure);
    const label = layout.items.find((item) => item.box.identity === 'person')!.label!;
    expect(label.side).toBe('above');
    expect(hitBox(layout, label.rect[0] + 2, label.rect[1] + 2, HIT_PAD.mouse)?.box.identity).toBe('person');
    // Inside all three: the dog, the smallest; inside the car and the person: the person; the car alone: the car.
    expect(press([car, person, dog], 250, 215)).toBe('dog');
    expect(press([dog, person, car], 250, 215)).toBe('dog');
    expect(press([car, person, dog], 210, 150)).toBe('person');
    expect(press([car, person, dog], 120, 240)).toBe('car');
    // Inside the car but in the person's padding: the car, never the neighbour's padding.
    expect(press([car, person, dog], 196, 150)).toBe('car');
    expect(press([car, person, dog], 196, 150, HIT_PAD.touch)).toBe('car');
    // Outside them all, in two paddings: the nearer box.
    const left = at('left', [100, 100, 40, 80], 640, 360);
    const right = at('right', [150, 100, 40, 80], 640, 360);
    expect(press([left, right], 144, 140)).toBe('left');
    expect(press([left, right], 147, 140)).toBe('right');
    expect(press([left, right], 300, 300)).toBeNull();
  });

  it('takes a still box and its faint label, and no box when none is drawn or the press is not a number', () => {
    const parked = at('parked', [100, 200, 120, 60], 640, 360, { ...vehicle, still: true });
    expect(press([parked], 150, 230)).toBe('parked');
    const labelled = layoutBoxes([parked], surface(640, 360), measure, { style: STILL_LABELS_ON });
    const label = labelled.items[0].label!;
    expect(hitBox(labelled, label.rect[0] + 1, label.rect[1] + 1, HIT_PAD.mouse)?.box.identity).toBe('parked');
    // Hidden by the owner's choice, or under 320 px: nothing drawn, nothing hit.
    expect(hitBox(layoutBoxes([parked], surface(640, 360), measure, { style: { ...DEFAULT_BOX_STYLE, still: 'hidden' } }), 150, 230, 6)).toBeNull();
    expect(press([at('p', [100, 100, 40, 80], 300, 169)], 120, 140, HIT_PAD.mouse, { width: 300, height: 169 })).toBeNull();
    expect(press([parked], Number.NaN, 230)).toBeNull();
  });

  it('places a press through a zoom, and takes none on a box the zoom leaves off the canvas', () => {
    // Zoomed 2× on the top left quarter: the car is drawn from 200 to 800 across and 200 to 500 down, the dog at 460–540
    // across and 400–460 down, below the canvas, so a press where it would be takes nothing of it.
    const zoom = { view: { x: 0, y: 0, w: 0.5, h: 0.5 } };
    expect(press([car, dog], 500, 300, HIT_PAD.mouse, zoom)).toBe('car');
    expect(press([car, dog], 205, 300, HIT_PAD.mouse, zoom)).toBe('car');
    expect(press([car, dog], 190, 300, HIT_PAD.mouse, zoom)).toBeNull();
    expect(press([dog], 500, 430, HIT_PAD.touch, zoom)).toBeNull();
    expect(press([at('off', [500, 300, 40, 40], 640, 360)], 1010, 610, HIT_PAD.touch, zoom)).toBeNull();
  });

  it('answers from the last picture drawn, the press given as fractions of the canvas, at any pixel ratio', () => {
    const painter = new BoxPainter();
    expect(painter.hit(0.5, 0.5, false)).toEqual(MISS);
    painter.ratio = 2;
    painter.draw(recorder(1280, 720).context, [car, person, { ...dog, trackId: 'dog-2' }], null, undefined, { pts: 7 });
    expect(painter.hit(250 / 640, 215 / 360, false)).toEqual({ kind: 'box', hit: { identity: 'dog', trackId: 'dog-2', ptsUs: 7 } });
    expect(named(painter.hit(196 / 640, 150 / 360, true))).toBe('car');
    expect(painter.hit(0.99, 0.99, true)).toEqual(MISS);
    painter.draw(recorder(1280, 720).context, []);
    expect(painter.hit(250 / 640, 215 / 360, false)).toEqual(MISS);
  });

  it('draws no box while its picture is compared with an enhanced one', () => {
    const painter = new BoxPainter();
    painter.hidden = true;
    expect(painter.draw(recorder().context, [car, person]).drawn).toBe(0);
    painter.hidden = false;
    expect(painter.draw(recorder().context, [car, person]).drawn).toBe(2);
  });

  it('takes no press once the canvas was cleared or drawn again without its boxes: a confirmed miss', () => {
    const painter = new BoxPainter();
    painter.draw(recorder(640, 360).context, [car]);
    expect(named(painter.hit(120 / 640, 240 / 360, false))).toBe('car');
    painter.forget();
    expect(painter.hit(120 / 640, 240 / 360, false)).toEqual(MISS);
    // Boxes drawn again: presses again.
    painter.draw(recorder(640, 360).context, [car]);
    expect(named(painter.hit(120 / 640, 240 / 360, false))).toBe('car');
  });

  it('leaves a press made against another size or view than the drawing unanswered: not a miss', () => {
    const painter = new BoxPainter();
    const zoom = { x: 0, y: 0, w: 0.5, h: 0.5 };
    painter.draw(recorder(640, 360).context, [car], zoom);
    // As drawn (within a CSS pixel for whole canvas pixels): the car, drawn 2× from 200 across.
    expect(named(painter.hit(500 / 640, 300 / 360, false, { width: 640, height: 360, view: { ...zoom } }))).toBe('car');
    expect(named(painter.hit(500 / 640, 300 / 360, false, { width: 640.6, height: 359.5, view: zoom }))).toBe('car');
    // Pressed at another size, or through another zoom or none: the drawing is not the one the press was made on.
    expect(painter.hit(500 / 640, 300 / 360, false, { width: 800, height: 450, view: zoom })).toEqual(UNANSWERED);
    expect(painter.hit(500 / 640, 300 / 360, false, { width: 640, height: 360, view: null })).toEqual(UNANSWERED);
    expect(painter.hit(500 / 640, 300 / 360, false, { width: 640, height: 360, view: { ...zoom, x: 0.1 } })).toEqual(UNANSWERED);
    painter.draw(recorder(640, 360).context, [car]);
    expect(painter.hit(120 / 640, 240 / 360, false, { width: 640, height: 360, view: zoom })).toEqual(UNANSWERED);
    expect(named(painter.hit(120 / 640, 240 / 360, false, { width: 640, height: 360, view: null }))).toBe('car');
    expect(sameGeometry({ width: 640, height: 360, view: null }, { width: 641, height: 359, view: null })).toBe(true);
    expect(sameGeometry({ width: 640, height: 360, view: null }, { width: 641.5, height: 360, view: null })).toBe(false);
  });

  it('answers a press from the drawing on screen at its release, not a newer one at the same size', () => {
    let now = 1_000;
    const painter = new BoxPainter();
    painter.now = () => now;
    const point = (x: number, y: number) => [x / 640, y / 360] as const;
    // Box A (the car) drawn at 1000; the press is released at 1010 on it; then, before the worker handles the press,
    // box B (the dog) is drawn where the press was, at the same size and view, at 1020.
    painter.draw(recorder(640, 360).context, [car], null, undefined, { pts: 100 });
    const released = 1_010;
    now = 1_020;
    const b = at('b', [100, 100, 300, 150], 640, 360, { classCode: 3, parent: 3, className: 'dog' });
    painter.draw(recorder(640, 360).context, [b], null, undefined, { pts: 200 });
    const geometry = { width: 640, height: 360, view: null };
    expect(painter.hit(...point(120, 240), false, geometry, released)).toEqual({ kind: 'box', hit: { identity: 'car', trackId: 'car', ptsUs: 100 } });
    // A press released after B was drawn names B; with no time given, the latest drawing.
    expect(named(painter.hit(...point(120, 240), false, geometry, 1_025))).toBe('b');
    expect(named(painter.hit(...point(120, 240), false, geometry))).toBe('b');
    // Released while the canvas was cleared: a miss.
    now = 1_030;
    painter.forget();
    expect(painter.hit(...point(120, 240), false, geometry, 1_031)).toEqual(MISS);
    // Before anything was drawn: a miss (nothing was on screen); once the drawing then on screen is no longer kept, unanswered.
    expect(painter.hit(...point(120, 240), false, geometry, 500)).toEqual(MISS);
    for (let index = 0; index < KEPT_DRAWINGS; index++) {
      now += 10;
      painter.draw(recorder(640, 360).context, [b]);
    }
    expect(painter.hit(...point(120, 240), false, geometry, released)).toEqual(UNANSWERED);
    expect(painter.hit(...point(120, 240), false, geometry, 500)).toEqual(UNANSWERED);
    expect(named(painter.hit(...point(120, 240), false, geometry, now))).toBe('b');
  });
});

describe('framed tiles: mapping and notches', () => {
  it('finds the part of the canvas a framed tile shows, and nothing for a tile that shows all of it', () => {
    expect(shownPart({ left: 0, top: 0, width: 400, height: 225 }, 400, 225)).toBeNull();
    expect(shownPart({ left: 20, top: 0, width: 360, height: 225 }, 400, 225)).toBeNull();
    expect(shownPart({ left: -100, top: 0, width: 494, height: 278 }, 240, 278)).toEqual({ x: 100 / 494, y: 0, w: 240 / 494, h: 1 });
    // The grid's own crop for a 1×2 tile, centred: the shown part is the tile, in the middle of the picture.
    const box = pictureBox(240, 278, { cs: 1, rs: 2 });
    const part = shownPart(box, 240, 278)!;
    expect(part.w * box.width).toBeCloseTo(240, 6);
    expect(part.h).toBeCloseTo(1, 6);
    expect(part.x + part.w / 2).toBeCloseTo(0.5, 6);
    // A 2×1 tile crops top and bottom.
    const wide = pictureBox(500, 140, { cs: 2, rs: 1 });
    expect(shownPart(wide, 500, 140)).toMatchObject({ x: 0, w: 1 });
  });

  it('marks a moving object wholly outside the frame on that edge, centred on it along the edge, and never a still one', () => {
    const shown: Rect = [100, 50, 240, 200];
    expect(notchFor([10, 100, 40, 60], shown)).toEqual({ edge: 'left', rect: [100, 118, 3, 24] });
    expect(notchFor([400, 0, 40, 30], shown)).toEqual({ edge: 'right', rect: [337, 50, 3, 24] });
    expect(notchFor([150, 0, 40, 30], shown)).toEqual({ edge: 'top', rect: [158, 50, 24, 3] });
    expect(notchFor([300, 300, 100, 30], shown)).toEqual({ edge: 'bottom', rect: [316, 247, 24, 3] });
    expect(notchFor([90, 100, 40, 60], shown)).toBeNull();
    const surfaceOf = { shown: { x: 100 / 494, y: 0, w: 240 / 494, h: 1 }, tile: true };
    const layout = layoutBoxes([
      at('walker', [20, 100, 30, 60], 494, 278), at('car', [400, 100, 60, 40], 494, 278, { ...vehicle, still: true }), at('in', [200, 100, 30, 60], 494, 278),
    ], surface(494, 278, surfaceOf), measure);
    const notches = Object.fromEntries(layout.items.map((item) => [item.box.identity, item.notch?.edge ?? null]));
    expect(notches).toEqual({ walker: 'left', car: null, in: null });
    expect(countLayout(layout).notches).toBe(1);
    // A camera view (no framing) has no notches, whatever the zoom leaves out.
    expect(layoutBoxes([at('walker', [20, 100, 30, 60], 494, 278)], surface(494, 278, { view: { x: 0.5, y: 0, w: 0.5, h: 0.5 } }), measure).items[0].notch).toBeNull();
  });
});

describe('a small box at the edge of a crop', () => {
  // A 900 px-wide tile at 64:27 over a 16:9 picture, centred, so the picture is
  // 506.25 px tall and the part that shows starts at y 63.28 px.
  const tileH = 900 / (64 / 27);
  const picture = pictureBox(900, tileH, { cs: 1, rs: 1 }, null, 16 / 9, 0);
  const shown = shownPart(picture, 900, tileH)!;
  const onTile = surface(picture.width, picture.height, { shown, tile: true });

  it('never outlines a detection wholly outside the crop, though its minimum size would reach into it', () => {
    expect(picture.height).toBeCloseTo(506.25, 6);
    expect(shown.y * picture.height).toBeCloseTo(63.28, 2);
    // A detection at y 60.75 to 62.78 px: padded to its minimum it would reach y 67.76 px, inside the crop.
    const above = at('above', [400, 60.75, 40, 62.78 - 60.75], picture.width, picture.height);
    const layout = layoutBoxes([above], onTile, measure);
    expect(layout.items[0].outside).toBe(true);
    expect(layout.items[0].label).toBeNull();
    // It keeps its own rectangle, unpadded, for layout and the sort.
    const own = [400, 60.75, 40, 62.78 - 60.75];
    layout.items[0].rect.forEach((value, i) => expect(value).toBeCloseTo(own[i], 6));
    // Moving, it gets the notch on the top edge instead.
    expect(layout.items[0].notch?.edge).toBe('top');
    expect(countLayout(layout).notches).toBe(1);
    // Still, nothing at all.
    const still = layoutBoxes([at('above', [400, 60.75, 40, 62.78 - 60.75], picture.width, picture.height, { still: true })], onTile, measure);
    expect(still.items[0]).toMatchObject({ outside: true, notch: null, label: null });
    still.items[0].rect.forEach((value, i) => expect(value).toBeCloseTo(own[i], 6));
  });

  it('pads a small detection that is partly inside the crop to its minimum, and gives it no notch', () => {
    const across = layoutBoxes([at('across', [400, 62, 40, 2], picture.width, picture.height)], onTile, measure).items[0];
    expect(across.outside).toBe(false);
    expect(across.notch).toBeNull();
    expect(across.rect[3]).toBeGreaterThan(2);
  });
});

/** A canvas that records what is drawn on it. */
function recorder(width = 640, height = 360) {
  const ops: Record<string, unknown>[] = [];
  const ctx = {
    canvas: { width, height },
    globalAlpha: 1, lineWidth: 1, strokeStyle: '', fillStyle: '', font: '', textBaseline: '', letterSpacing: '0px',
    dash: [] as number[], path: [] as unknown[][],
    setLineDash(dash: number[]) { this.dash = dash; },
    beginPath() { this.path = []; },
    moveTo(x: number, y: number) { this.path.push(['M', x, y]); },
    lineTo(x: number, y: number) { this.path.push(['L', x, y]); },
    arcTo(...args: number[]) { this.path.push(['A', ...args]); },
    closePath() {},
    stroke() { ops.push({ op: 'stroke', alpha: this.globalAlpha, line: this.lineWidth, style: this.strokeStyle, dash: this.dash, start: this.path[0] }); },
    fill() { ops.push({ op: 'fill', alpha: this.globalAlpha, style: this.fillStyle, start: this.path[0] }); },
    fillRect(...rect: number[]) { ops.push({ op: 'rect', alpha: this.globalAlpha, style: this.fillStyle, rect }); },
    fillText(text: string, x: number, y: number) { ops.push({ op: 'text', alpha: this.globalAlpha, style: this.fillStyle, text, x, y, font: this.font, spacing: this.letterSpacing }); },
    measureText(text: string) { return { width: text.length * parseFloat(this.font.split(' ')[1]) * 0.6 }; },
  };
  return { ctx, context: ctx as unknown as CanvasContext, ops };
}

describe('drawing', () => {
  it('puts each line where it covers whole pixels: odd widths on pixel centres, even ones on boundaries', () => {
    expect([snapEdge(100.3, 1), snapEdge(100.3, 1.5), snapEdge(100.7, 3), snapEdge(100.3, 2), snapEdge(100.6, 2.5), snapEdge(100.4, 4), snapEdge(100.6, 5)])
      .toEqual([100.5, 100.5, 100.5, 100, 101, 100, 100.5]);
  });

  it('draws every halo and line, largest first, then labels over them all, and puts the context back', () => {
    const { ctx, context, ops } = recorder();
    const places: DrawnBoxPlace[] = [];
    new BoxPainter().draw(context, [at('walker', [300.3, 100.3, 40, 80], 640, 360), at('car', [100, 150, 160, 90], 640, 360, vehicle)], null, places);
    expect(ops.map((op) => `${op.op}${op.op === 'text' ? `:${op.text}` : ''}`)).toEqual(['stroke', 'stroke', 'stroke', 'stroke', 'fill', 'text:VEHICLE', 'fill', 'text:PERSON']);
    // The halo: black at 55 %, the line plus 1 px each side; then the line in the class colour.
    expect(ops.slice(0, 2)).toMatchObject([
      { line: 4, style: 'rgba(0, 0, 0, 0.55)', start: ['M', 103, 150] }, { line: 2, style: 'rgba(79, 134, 198, 1)', start: ['M', 103, 150] },
    ]);
    // The 2 px line's edges on pixel boundaries.
    expect(places.find((place) => place.identity === 'walker')!.canvas).toEqual([300, 100, 40, 80]);
    expect(ops[7]).toMatchObject({ style: 'rgba(26, 15, 6, 1)', font: expect.stringMatching(/^700 10\.5px /), x: 306, spacing: '0.63px' });
    expect(ctx.letterSpacing).toBe('0px');
    expect(ctx).toMatchObject({ globalAlpha: 1, dash: [] });
  });

  it('dashes an estimated box and its halo, its label ink at 70 %, and draws nothing for no boxes', () => {
    const { ctx, context, ops } = recorder();
    new BoxPainter().draw(context, [at('walker', [300, 100, 40, 80], 640, 360, { dashed: true, status: 'estimated' })]);
    expect(ops.slice(0, 2)).toMatchObject([{ dash: [7, 5] }, { dash: [7, 5] }]);
    expect(ops.at(-1)).toMatchObject({ op: 'text', style: 'rgba(26, 15, 6, 0.7)' });
    expect(ctx.dash).toEqual([]);
    const empty = recorder();
    expect(new BoxPainter().draw(empty.context, [])).toMatchObject({ drawn: 0, tier: 'm' });
    expect(empty.ops).toEqual([]);
  });

  it('draws a faint box at 45 % on a 1 px line along pixel centres, a stub and a notch in the class colour', () => {
    const { context, ops } = recorder(494, 278);
    const places: DrawnBoxPlace[] = [];
    const layout = layoutBoxes([
      at('car', [200.2, 100.2, 60, 40], 494, 278, { ...vehicle, still: true }), at('walker', [10, 100, 20, 40], 494, 278),
    ], surface(494, 278, { shown: { x: 100 / 494, y: 0, w: 240 / 494, h: 1 }, tile: true }), measure);
    paintLayout(context, layout, 1, places);
    const car = places.find((place) => place.identity === 'car')!;
    expect(car).toMatchObject({ line: 1, alpha: 0.45, canvas: [200.5, 100.5, 60, 40], notch: null });
    const walker = places.find((place) => place.identity === 'walker')!;
    expect(walker.notch).toEqual({ edge: 'left', canvas: [100, 108, 3, 24], point: [101, 120] });
    expect(ops.filter((op) => op.op === 'rect')).toEqual([
      { op: 'rect', alpha: 1, style: 'rgba(0, 0, 0, 0.55)', rect: [99, 107, 5, 26] }, { op: 'rect', alpha: 1, style: 'rgba(255, 116, 0, 1)', rect: [100, 108, 3, 24] },
    ]);
  });

  it('draws no line or halo inside a framed tile for a box wholly outside it: a moving one gets only its notch', () => {
    // The tile shows x 100 to 340 of a 494 px picture. The walker ends half a pixel short of its left edge, where its
    // snapped line and halo would reach into the tile; the parked car starts half a pixel past its right edge; the
    // third box overlaps the tile by a pixel and is drawn whole.
    const { context, ops } = recorder(494, 278);
    const places: DrawnBoxPlace[] = [];
    const layout = layoutBoxes([
      at('walker', [60, 100, 39.5, 80], 494, 278), at('parked', [340.5, 120, 40, 30], 494, 278, { ...vehicle, still: true }),
      at('edge', [61, 200, 40, 40], 494, 278, { ...vehicle }),
    ], surface(494, 278, { shown: { x: 100 / 494, y: 0, w: 240 / 494, h: 1 }, tile: true }), measure);
    paintLayout(context, layout, 1, places);
    const strokes = ops.filter((op) => op.op === 'stroke');
    expect(strokes.map((op) => op.start)).toEqual([['M', 64, 200], ['M', 64, 200]]);
    expect(places.map((place) => [place.identity, place.outline, place.notch?.edge ?? null])).toEqual([
      ['walker', false, 'left'], ['edge', true, null], ['parked', false, null],
    ]);
    // Only the walker's notch is drawn inside the tile, its halo a pixel either side.
    expect(ops.filter((op) => op.op === 'rect').map((op) => op.rect)).toEqual([[99, 127, 5, 26], [100, 128, 3, 24]]);
    // The probe looks for no line on a box drawn without one, and reads the line of the one drawn.
    const flat = { canvas: { width: 494, height: 278 }, getImageData: () => ({ data: [90, 90, 90, 255] }) } as unknown as CanvasContext;
    const ink = probeBoxes(flat, places, null, 1, flat).boxes.map((box) => box.ink.length);
    expect([ink[0], ink[1] > 0, ink[2]]).toEqual([0, true, 0]);
  });

  it('spends nothing on boxes a zoom leaves wholly off the canvas: no text measured, no path built or stroked', () => {
    const { context, ops } = recorder(640, 360);
    const measured: string[] = [];
    const counting: Measure = (text, size) => { measured.push(text); return measure(text, size); };
    const places: DrawnBoxPlace[] = [];
    // Zoomed 2× on the left half: the walker shows, the car (at the right) is wholly off the canvas.
    const layout = layoutBoxes([box('walker', 0.1, 0.4, 0.1, 0.2), box('car', 0.7, 0.4, 0.2, 0.2, vehicle)],
      surface(640, 360, { view: { x: 0, y: 0.25, w: 0.5, h: 0.5 } }), counting);
    paintLayout(context, layout, 1, places);
    expect(measured).toEqual(['PERSON']);
    expect(ops.filter((op) => op.op === 'stroke')).toHaveLength(2);
    expect(places.map((place) => [place.identity, place.outline])).toEqual([['car', false], ['walker', true]]);
  });

  it('places boxes through a zoom’s view at 2× and 4×, with lines and labels at screen size and the tier of the drawn width', () => {
    const walker = box('walker', 0.5, 0.5, 0.1, 0.2);
    const draw = (view: BoxSurface['view'], ratio = 1) => {
      const { context, ops } = recorder(1000 * ratio, 500 * ratio);
      const painter = new BoxPainter();
      painter.ratio = ratio;
      const places: DrawnBoxPlace[] = [];
      const counts = painter.draw(context, [walker], view, places);
      return { counts, place: places[0], text: ops.find((op) => op.op === 'text') };
    };
    expect(draw(null)).toMatchObject({ counts: { tier: 'm' }, place: { canvas: [500, 250, 100, 100], line: 2 }, text: { font: expect.stringMatching(/^700 10\.5px/) } });
    expect(draw({ x: 0.25, y: 0.25, w: 0.5, h: 0.5 })).toMatchObject({ counts: { tier: 'l' }, place: { canvas: [500, 250, 200, 200], line: 2.5 }, text: { font: expect.stringMatching(/^700 11px/) } });
    expect(draw({ x: 0.4, y: 0.35, w: 0.25, h: 0.25 })).toMatchObject({ counts: { tier: 'l' }, place: { canvas: [400, 300, 400, 400], line: 2.5 } });
    // At 2× the same in device pixels: everything twice as large, the line too.
    const doubled = draw({ x: 0.4, y: 0.35, w: 0.25, h: 0.25 }, 2);
    expect(doubled).toMatchObject({ place: { line: 5, halo: 2, radius: 6 }, text: { font: expect.stringMatching(/^700 22px/) } });
    // A 5 px line on pixel centres.
    doubled.place.canvas.forEach((v, i) => expect(Math.abs(v - [800, 600, 800, 800][i])).toBeLessThanOrEqual(0.5));
    expect(doubled.place.canvas[0] % 1).toBe(0.5);
    // Wholly outside the view: placed off the canvas, not labelled.
    expect(draw({ x: 0, y: 0, w: 0.25, h: 0.25 })).toMatchObject({ counts: { drawn: 1, labels: 0 } });
  });

  it('needs 2 px more room before a stub goes back to an inside label, so a box at the 1.6-tab edge does not flip', () => {
    // A box cut off at the top: above does not fit, and a smaller box's label (placed first) takes the place below.
    // Inside needs 1.6 tabs (25.6 px) of the box to show; from a stub it needs 27.6 px.
    const painter = new BoxPainter();
    const sideAt = (visible: number) => {
      const { context } = recorder();
      const places: DrawnBoxPlace[] = [];
      painter.draw(context, [at('big', [100, -10, 60, visible + 10], 640, 360), at('small', [100, 46, 20, 20], 640, 360, { ...vehicle })], null, places);
      const big = places.find((place) => place.identity === 'big')!;
      return big.label?.side ?? (big.stub ? 'stub' : null);
    };
    expect([25.7, 25.5, 25.7, 25.5, 25.7].map(sideAt)).toEqual(['inside', 'stub', 'stub', 'stub', 'stub']);
    expect([27.5, 27.7, 25.7, 25.5].map(sideAt)).toEqual(['stub', 'inside', 'inside', 'stub']);
  });

  it('keeps a label’s place from one picture to the next on the same canvas', () => {
    let painter = new BoxPainter();
    const walker = (y: number) => at('walker', [300, y, 40, 80], 640, 360);
    const sideOf = (y: number) => {
      const { context } = recorder();
      const places: DrawnBoxPlace[] = [];
      painter.draw(context, [walker(y)], null, places);
      return places[0].label?.side;
    };
    expect(sideOf(4)).toBe('inside');
    // Room above now, but inside still fits: it stays.
    expect(sideOf(40)).toBe('inside');
    // A new canvas has no last picture: the walker takes the first place that fits.
    painter = new BoxPainter();
    expect(sideOf(40)).toBe('above');
  });
});

describe('the probe', () => {
  /** A picture with an edge every few pixels, so nothing next to a line says what is under it. */
  const picture = (x: number, y: number) => [(x * 37 + y * 11) % 256, (x * 5 + y * 53) % 200, (x * 19 + y * 7) % 256, 255];
  const canvasOf = (pixel: (x: number, y: number) => number[]) => ({
    canvas: { width: 1000, height: 500 }, getImageData: (x: number, y: number) => ({ data: pixel(x, y) }),
  } as unknown as CanvasContext);
  const place: DrawnBoxPlace = {
    identity: 'walker', picture: [0.1, 0.2, 0.3, 0.4], canvas: [100, 100, 300, 200], line: 2, halo: 1, radius: 3, alpha: 1,
    colour: [255, 116, 0, 1], dashed: false, dash: null, label: { text: 'PERSON', side: 'above', canvas: [100, 84, 54, 16], point: [103, 92], alpha: 1 }, stub: null, notch: null, outline: true,
  };
  /** The box drawn by hand: its 2 px line on the pixel boundaries at 100, 400 and 100, 300; its halo a pixel either side. */
  const drawn = (options: { colour?: boolean; halo?: boolean; label?: boolean; alpha?: number; labelAlpha?: number } = {}) => (x: number, y: number) => {
    const { colour = true, halo = true, label = true, alpha = 1, labelAlpha = 1 } = options;
    const [r, g, b] = picture(x, y);
    const near = (edge: number, v: number, reach: number) => v >= edge - reach && v < edge + reach;
    const along = (v: number, from: number, to: number) => v >= from && v < to;
    const onBand = (reach: number) => (near(100, x, reach) || near(400, x, reach)) && along(y, 100 - reach, 300 + reach) ||
      (near(100, y, reach) || near(300, y, reach)) && along(x, 100 - reach, 400 + reach);
    if (label && along(x, 100, 154) && along(y, 84, 100) && y < 98) return [255, 116, 0].map((v, i) => Math.round(v * labelAlpha + [r, g, b][i] * (1 - labelAlpha))).concat(255);
    let out = [r, g, b];
    if (halo && onBand(2)) out = out.map((v) => v * (1 - 0.55 * alpha));
    if (colour && onBand(1)) out = out.map((v, i) => [255, 116, 0][i] * alpha + v * (1 - alpha));
    return [...out.map(Math.round), 255];
  };
  const under = canvasOf(picture);

  it('tells each side’s line, the label tab and their colour exactly against the picture alone', () => {
    const probe = probeBoxes(canvasOf(drawn()), [place], null, 1, under);
    expect(probe.reference).toBe(true);
    expect(probe.boxes[0]).toMatchObject({ ink: [true, true, true, true], labelInk: true, notchInk: null });
    expect(probeBoxes(canvasOf(picture), [place], null, 1, under).boxes[0]).toMatchObject({ ink: [false, false, false, false], labelInk: false });
    // The halo without its colour, or a line in another colour, is not the box.
    expect(probeBoxes(canvasOf(drawn({ colour: false })), [place], null, 1, under).boxes[0].ink).toEqual([false, false, false, false]);
    expect(probeBoxes(canvasOf(drawn()), [{ ...place, colour: [79, 134, 198, 1] }], null, 1, under).boxes[0]).toMatchObject({ ink: [false, false, false, false], labelInk: false });
  });

  it('tells a faint label’s tab at its own opacity, not at full strength', () => {
    const faint = { ...place, label: { ...place.label!, alpha: BOX.stillAlpha } };
    expect(probeBoxes(canvasOf(drawn({ labelAlpha: BOX.stillAlpha })), [faint], null, 1, under).boxes[0].labelInk).toBe(true);
    expect(probeBoxes(canvasOf(drawn()), [faint], null, 1, under).boxes[0].labelInk).toBe(false);
    expect(probeBoxes(canvasOf(drawn({ labelAlpha: BOX.stillAlpha })), [place], null, 1, under).boxes[0].labelInk).toBe(false);
  });

  it('reads only the pixels under each line and just past its halo either side, inside the canvas', () => {
    const read: number[][] = [];
    const canvas = { canvas: { width: 1000, height: 500 }, getImageData(x: number, y: number) { read.push([x, y]); return { data: drawn()(x, y) }; } } as unknown as CanvasContext;
    probeBoxes(canvas, [{ ...place, label: null }], null, 1, under);
    const near = (v: number, line: number) => v === line || Math.abs(v - line) === 4;
    expect(read.length).toBeGreaterThan(0);
    expect(read.every(([x, y]) => near(y, 100) || near(y, 300) || near(x, 400) || near(x, 100))).toBe(true);
  });

  it('reads a dashed line on its dashes, never in a gap, as the dash runs on round the box and its corners', () => {
    for (const [line, radius] of [[1, 3], [2, 3], [2.5, 3], [5, 6]]) {
      const dash: [number, number] = [5 * line / 2 + 2, 4 * line / 2 + 1];
      for (const canvas of [[100.5, 50.5, 237, 91], [10, 10, 40, 48], [0.5, 0.5, 400, 300]] as Rect[]) {
        const [x, y, w, h] = canvas;
        const points = probePoints({ canvas, line, halo: 1, radius, dash });
        expect(points.every((point) => point !== null), `${line} px, ${canvas}`).toBe(true);
        const arc = Math.PI * radius / 2, sw = w - 2 * radius, sh = h - 2 * radius;
        // How far round the path each read pixel's stretch along the line runs, from the end of the top left corner.
        const round = points.map((point, side) => {
          const { x: px, y: py } = point!;
          return side === 0 ? [px - x - radius, px + 1 - x - radius] : side === 1 ? [sw + arc + py - y - radius, sw + arc + py + 1 - y - radius] :
            side === 2 ? [sw + sh + 2 * arc + (x + w - px - 1) - radius, sw + sh + 2 * arc + (x + w - px) - radius] :
              [2 * sw + sh + 3 * arc + (y + h - py - 1) - radius, 2 * sw + sh + 3 * arc + (y + h - py) - radius];
        });
        for (const [from, to] of round) {
          const phase = from % (dash[0] + dash[1]);
          expect(phase >= 0 && phase + (to - from) <= dash[0], `${line} px ${canvas}: ${from}–${to} in a dash of ${dash[0]}`).toBe(true);
        }
      }
    }
  });

  it('without the picture alone tells nothing: ink is unverified, never taken as drawn', () => {
    const bare = probeBoxes(canvasOf(drawn()), [place], null, 1, null);
    expect(bare).toMatchObject({ reference: false, boxes: [{ ink: [], labelInk: null, notchInk: null, passed: { drawing: 0, alike: 0 } }] });
  });

  it('passes over a picture already that colour, and where the two drawings differ beside the line', () => {
    const orange = canvasOf(() => [255, 116, 0, 255]);
    expect(probeBoxes(orange, [place], null, 1, orange).boxes[0]).toMatchObject({ ink: [], labelInk: null });
    const off = (x: number, y: number) => Math.abs(x - 250) < 20 || Math.abs(y - 200) < 20;
    const drifted = (x: number, y: number) => { const value = drawn()(x, y); return off(x, y) ? [Math.min(255, value[0] + 30), value[1], value[2], 255] : value; };
    const result = probeBoxes(canvasOf(drifted), [place], null, 1, under).boxes[0];
    expect(result.ink).toEqual([true, true, true, true]);
    expect(result.passed.drawing).toBeGreaterThan(0);
  });

  it('tells a notch: the class colour over its halo', () => {
    const notched: DrawnBoxPlace = { ...place, label: null, notch: { edge: 'left', canvas: [500, 100, 3, 24], point: [501, 112] } };
    const withNotch = (x: number, y: number) => x === 501 && y === 112 ? [255, 116, 0, 255] : drawn({ label: false })(x, y);
    expect(probeBoxes(canvasOf(withNotch), [notched], null, 1, under).boxes[0].notchInk).toBe(true);
    expect(probeBoxes(canvasOf(drawn({ label: false })), [notched], null, 1, under).boxes[0].notchInk).toBe(false);
  });
});

describe('left and removed object region boxes', () => {
  const left = box('region:l1', 0.2, 0.3, 0.15, 0.2, {
    classCode: -1, parent: 0, className: 'left_object', confidence: 1, dashed: false, still: false, firstUs: 10_000_000, eventRegion: 'left_object',
  });
  const removed = box('region:r1', 0.5, 0.3, 0.15, 0.2, {
    classCode: -2, parent: 0, className: 'object_removed', confidence: 1, dashed: true, still: false, firstUs: 10_000_000, eventRegion: 'object_removed',
  });

  it('draws left_object solid and object_removed dashed in --sw-left-object with no confidence percentage', () => {
    const layout = layoutBoxes([left, removed], surface(640, 360), measure, {
      style: { ...DEFAULT_BOX_STYLE, still: 'hidden', label: 'confidence' },
    });
    const byId = Object.fromEntries(layout.items.map((item) => [item.box.identity, item]));
    expect(byId['region:l1']).toMatchObject({ colour: [176, 124, 198, 1], dashed: false, faint: false, alpha: 1, label: { text: 'LEFT OBJECT' } });
    expect(byId['region:r1']).toMatchObject({ colour: [176, 124, 198, 1], dashed: true, faint: false, alpha: 1, label: { text: 'OBJECT REMOVED' } });
  });

  it('follows zoom, hover and faint rules in the events player', () => {
    // Zoomed onto left: removed is outside, left keeps its label at the zoomed tier.
    const zoomed = layoutBoxes([left, removed], surface(390, 219, { view: { x: 0.1, y: 0.1, w: 0.4, h: 0.8 } }), measure);
    const zoomedById = Object.fromEntries(zoomed.items.map((item) => [item.box.identity, item]));
    expect(zoomedById['region:l1'].outside).toBe(false);
    expect(zoomedById['region:r1'].outside).toBe(true);

    // Embedded player showing the left_object event: left is full and labelled, a nearby person track is faint and unlabelled.
    const person = box('t1', 0.6, 0.3, 0.1, 0.2);
    const playingLeft = layoutBoxes([left, removed, person], surface(640, 360), measure, { event: new Set(['region:l1']) });
    const leftItems = Object.fromEntries(playingLeft.items.map((item) => [item.box.identity, item]));
    expect(leftItems['region:l1']).toMatchObject({ faint: false, alpha: 1, label: { text: 'LEFT OBJECT', alpha: 1 } });
    expect(leftItems['region:r1']).toMatchObject({ faint: true, label: null });
    expect(leftItems['t1']).toMatchObject({ faint: true, label: null });
    expect(leftItems['region:r1'].alpha).toBeCloseTo(BOX.stillAlpha, 9);

    // Hovering a faint region box reveals its full-strength label and duration.
    const hovered = layoutBoxes([removed], surface(640, 360), measure, {
      event: new Set(['other']),
      focus: { identity: 'region:r1', selected: false, pts: 35_000_000 },
    }).items[0];
    expect(hovered).toMatchObject({ faint: true, focused: true, label: { text: 'OBJECT REMOVED · 0:25', alpha: 1 } });
  });
});


it('moves a remembered box label around camera text and uses a legal remembered side', () => {
  const { picture: [width, height], box, text, sides } = textFixture.geometry.box_label;
  const object = at('person', box as Rect, width, height);
  const lay = (exclude: Rect[], previous?: ReadonlyMap<string, LabelSide | 'stub'>) =>
    layoutBoxes([object], surface(width, height), measure, { exclude, previous });
  const initial = lay([]);
  const moved = lay([text as Rect], initial.sides);
  const stillLegal = lay([], moved.sides);
  const stub = lay([[0, 0, width, height]], initial.sides);
  const restored = lay([], stub.sides);
  expect([initial, moved, stillLegal, stub, restored].map((result) => result.sides.get('person'))).toEqual(sides);
  expect(stub.items[0].stub).toBeNull();
});
