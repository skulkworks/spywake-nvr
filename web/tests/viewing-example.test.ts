// Settings → Viewing's example: each canvas shows the empty frame until its sample picture has decoded,
// then the picture under the boxes, and a picture that fails still gets its boxes. Drawn on a stand-in canvas whose
// context records what is painted, with a stand-in image that decodes when the test says.
import { describe, expect, it } from 'vitest';
import type { BoxStyle } from '../src/lib/sw/box-paint';
import type { DrawnBox } from '../src/lib/sw/overlays';
import {
  blankExample, EMPTY_PICTURE, exampleCaption, examplePicture, paintExample, realViews, settledPicture, type ExampleCanvas,
} from '../src/ui/settings/viewing-example';

const RULES: BoxStyle = { still: 'faint', stillLabels: 'off', label: 'class', tiles: 'from-320' };

function box(identity: string, x: number, y: number, width: number, height: number, extra: Partial<DrawnBox> = {}): DrawnBox {
  return {
    identity, trackId: identity, x, y, width, height, classCode: 1, parent: 1, className: 'person', confidence: 0.91,
    status: 'measured', dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0, ...extra,
  };
}
const CAR = box('car', 0.1, 0.37, 0.4, 0.32, { classCode: 2, parent: 2, className: 'vehicle', still: true });
const PERSON = box('person', 0.64, 0.38, 0.09, 0.25);
const VIEW = { size: { width: 480, height: 270 }, boxes: [CAR, PERSON], tile: false, source: 'illustration' };

/** A canvas whose context records each fill, picture and line, in order, with the attributes set on the canvas. */
function canvas() {
  const ops: string[] = [];
  const attributes = new Map<string, string>();
  const context = {
    canvas: null as unknown as { width: number; height: number },
    globalAlpha: 1, lineWidth: 1, strokeStyle: '', fillStyle: '', font: '', textBaseline: '', letterSpacing: '0px',
    setTransform() {},
    setLineDash() {},
    beginPath() {},
    moveTo() {},
    lineTo() {},
    arcTo() {},
    closePath() {},
    stroke() { if (!this.strokeStyle.startsWith('rgba(0, 0, 0,')) ops.push(`line ${this.strokeStyle}`); },
    fill() {},
    fillRect(this: { fillStyle: string }) { ops.push(`fill ${this.fillStyle}`); },
    fillText() {},
    measureText(text: string) { return { width: text.length * 6 }; },
    drawImage(image: { src: string }, x: number, y: number, width: number, height: number) { ops.push(`picture ${image.src} ${x},${y} ${width}×${height}`); },
  };
  const element = {
    width: 0, height: 0,
    getContext: () => context as unknown as CanvasRenderingContext2D,
    setAttribute: (name: string, value: string) => { attributes.set(name, value); },
    removeAttribute: (name: string) => { attributes.delete(name); },
  };
  context.canvas = element;
  return { element: element as ExampleCanvas, ops, attributes };
}

/** An image that decodes, or fails to, only when the test says. */
function lateImage() {
  let settle: { decoded: () => void; failed: () => void } = { decoded: () => {}, failed: () => {} };
  const image = {
    src: '',
    decode: () => new Promise<void>((resolve, reject) => { settle = { decoded: resolve, failed: () => reject(new Error('no picture')) }; }),
  };
  return { image, make: () => image as unknown as HTMLImageElement, settle: () => settle };
}

let urls = 0;
const freshUrl = () => `/assets/sample-${++urls}.svg`;

describe('Viewing example', () => {
  it('shows only the empty frame until the picture has decoded, then the picture filling the canvas, then the boxes over it', async () => {
    const late = lateImage();
    const url = freshUrl();
    const picture = examplePicture(url, late.make);
    const { element, ops, attributes } = canvas();
    paintExample(element, picture, VIEW, RULES, 2);
    expect([element.width, element.height]).toEqual([960, 540]);
    expect(ops).toEqual([`fill ${EMPTY_PICTURE}`]);
    expect([...attributes.keys()]).toEqual([]);

    late.settle().decoded();
    await picture.settled;
    // The empty colour under it, the whole picture at the canvas's CSS size (the context is scaled by the ratio),
    // and only then the boxes: the car's line in the vehicle colour, the person's in the person colour.
    expect(ops.slice(1, 3)).toEqual([`fill ${EMPTY_PICTURE}`, `picture ${url} 0,0 480×270`]);
    expect(ops.slice(3).filter((op) => op.startsWith('line'))).toEqual(['line rgba(79, 134, 198, 1)', 'line rgba(255, 116, 0, 1)']);
    expect(ops.slice(3).some((op) => op.startsWith('picture'))).toBe(false);
    expect(Object.fromEntries(attributes)).toEqual({
      'data-drawn': '2', 'data-faint': '1', 'data-labels': 'PERSON', 'data-example-picture': 'painted', 'data-example-source': 'illustration',
    });
  });

  it('repaints at once when the rules change after decoding, and a paint waiting on the picture is dropped when the rules change first', async () => {
    const late = lateImage();
    const picture = examplePicture(freshUrl(), late.make);
    const { element, ops, attributes } = canvas();
    const stale = paintExample(element, picture, VIEW, RULES, 1);
    // The rules change before the picture decodes: the first paint is dropped, the second waits in its place.
    stale();
    paintExample(element, picture, VIEW, { ...RULES, still: 'hidden' }, 1);
    late.settle().decoded();
    await picture.settled;
    expect(ops.filter((op) => op.startsWith('picture'))).toHaveLength(1);
    expect(attributes.get('data-drawn')).toBe('1');
    // Decoded: a change paints the picture and boxes straight away, with no empty frame in between.
    ops.length = 0;
    paintExample(element, picture, VIEW, { ...RULES, label: 'confidence', stillLabels: 'on' }, 1);
    expect(ops[1]).toMatch(/^picture /);
    expect(attributes.get('data-labels')).toBe('VEHICLE 91%,PERSON 91%');
  });

  it('lets go of a canvas whose paint is cancelled while the picture decodes (the rules change, or Viewing is left), and paints nothing on it later', async () => {
    const late = lateImage();
    const picture = examplePicture(freshUrl(), late.make);
    const { element, ops, attributes } = canvas();
    const cancel = paintExample(element, picture, VIEW, RULES, 1);
    expect(picture.waiting.size).toBe(1);
    cancel();
    // Nothing that outlives the canvas holds it: the picture keeps no paint for it.
    expect(picture.waiting.size).toBe(0);
    late.settle().decoded();
    await picture.settled;
    expect(ops).toEqual([`fill ${EMPTY_PICTURE}`]);
    expect([...attributes.keys()]).toEqual([]);
  });

  it('keeps the empty colour and still draws the boxes when the picture fails to load', async () => {
    const late = lateImage();
    const picture = examplePicture(freshUrl(), late.make);
    const { element, ops, attributes } = canvas();
    paintExample(element, picture, VIEW, RULES, 1);
    late.settle().failed();
    await picture.settled;
    expect(ops.some((op) => op.startsWith('picture'))).toBe(false);
    expect(ops.filter((op) => op.startsWith('line'))).toHaveLength(2);
    expect(Object.fromEntries(attributes)).toEqual({
      'data-drawn': '2', 'data-faint': '1', 'data-labels': 'PERSON', 'data-example-picture': 'failed', 'data-example-source': 'illustration',
    });
  });

  it('loads each picture once, however many canvases show it', () => {
    let made = 0;
    const late = lateImage();
    const url = freshUrl();
    const make = () => { made++; return late.make(); };
    expect(examplePicture(url, make)).toBe(examplePicture(url, make));
    expect(made).toBe(1);
    expect(late.image.src).toBe(url);
  });

  it('paints a camera’s picture, decoded before it is chosen, at once under its boxes, saying which snapshot it is', () => {
    const image = { src: 'snapshot', width: 640, height: 360 } as unknown as CanvasImageSource;
    const picture = settledPicture(image);
    const { element, ops, attributes } = canvas();
    paintExample(element, picture, { ...VIEW, source: 'snap-1' }, RULES, 1);
    expect(ops.slice(0, 2)).toEqual([`fill ${EMPTY_PICTURE}`, 'picture snapshot 0,0 480×270']);
    expect(ops.filter((op) => op.startsWith('line'))).toHaveLength(2);
    expect(attributes.get('data-example-picture')).toBe('painted');
    expect(attributes.get('data-example-source')).toBe('snap-1');
    expect(picture.waiting.size).toBe(0);
  });

  it('while a picture is being chosen, shows only the empty frame, with no boxes and nothing said about what it drew', () => {
    const { element, ops, attributes } = canvas();
    attributes.set('data-drawn', '2');
    attributes.set('data-faint', '1');
    blankExample(element, { width: 480, height: 270 }, 2);
    expect([element.width, element.height]).toEqual([960, 540]);
    expect(ops).toEqual([`fill ${EMPTY_PICTURE}`]);
    expect([...attributes.keys()]).toEqual([]);
  });

  it('sizes the camera view and the grid tile by a camera picture’s own proportions', () => {
    const boxes = [PERSON];
    expect(realViews({ width: 640, height: 360 }, boxes, 'snap-1')).toEqual({
      camera: { size: { width: 480, height: 270 }, boxes, tile: false, source: 'snap-1' },
      tile: { size: { width: 360, height: 203 }, boxes, tile: true, source: 'snap-1' },
    });
    expect(realViews({ width: 640, height: 480 }, boxes, 'snap-2').camera.size).toEqual({ width: 480, height: 360 });
  });
});

describe('the line under the example', () => {
  const tiles = { motionLightsTiles: false };
  it('describes the driveway for the illustration', () => {
    expect(exampleCaption(RULES, { ...tiles, real: false })).toBe('The person walking past is drawn in full; the parked car, which hasn’t moved for 30 seconds, is drawn faintly. Still boxes show labels when focused. Labels give the class. Grid tiles 320 px wide and wider draw them too, labelled from 480 px. When only the wind moves something, the tile isn’t outlined.');
  });

  it('says what the rules do in general for a camera’s picture, whatever is in it', () => {
    expect(exampleCaption(RULES, { ...tiles, real: true })).toBe('Things that are moving are drawn in full; things that aren’t moving are drawn faintly. Still boxes show labels when focused. Labels give the class. Grid tiles 320 px wide and wider draw them too, labelled from 480 px. When only plain motion moves something, the tile isn’t outlined.');
    expect(exampleCaption({ still: 'shown', stillLabels: 'on', label: 'confidence', tiles: 'never' }, { motionLightsTiles: true, real: true }))
      .toBe('Things that are moving and things that aren’t are drawn alike. Still boxes also show labels. Labels give the class and how sure detection is. Grid tiles draw no boxes. When only plain motion moves something, the tile is outlined faintly, with MOTION.');
    expect(exampleCaption({ ...RULES, still: 'hidden' }, { motionLightsTiles: false, real: true }))
      .toBe('Things that are moving are drawn; things that aren’t moving have no box. Labels give the class. Grid tiles 320 px wide and wider draw them too, labelled from 480 px. When only plain motion moves something, the tile isn’t outlined.');
  });
});
