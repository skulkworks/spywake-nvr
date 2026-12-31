import { BoxPainter, type BoxStyle, type DrawnBoxPlace } from '../../lib/sw/box-paint';
import type { DrawnBox } from '../../lib/sw/overlays';

// How Settings → Viewing's example paints each of its canvases (ViewingExample.svelte): a camera's own snapshot, chosen
// and decoded before it is shown (example-choice.ts), or an illustrated sample picture, scaled to fill the canvas, with
// boxes drawn over it by the media worker's own painter. A sample picture is loaded and decoded once for the page; until
// it has decoded the canvas is the empty frame's colour, and a picture that fails to load leaves that colour with the
// boxes still drawn over it, so the example still explains the choices. While the picture is being chosen, the canvas
// is the empty frame alone.

/** The colour of a camera picture's empty frame in Settings (`CameraStill.svelte`). */
export const EMPTY_PICTURE = '#1a1c20';

/** A picture being loaded: `image` once it has decoded, null if it failed to, undefined until either. */
type ExamplePicture = {
  image: CanvasImageSource | null | undefined;
  /** Resolves once `image` is set, either way, after the paints waiting for it have run. */
  settled: Promise<void>;
  /**
   * The paints waiting for the picture to settle, run once it has and then let go. A paint cancelled before then is
   * taken out, so nothing that outlives its canvas (this picture, kept for the page) still holds the canvas.
   */
  waiting: Set<() => void>;
};

/**
 * What one canvas shows: its size in CSS px, the boxes over the picture, whether the painter draws it as a grid tile,
 * and which picture it is (`illustration`, or the snapshot's ID), which the test build puts on the canvas.
 */
export type ExampleView = {
  size: { readonly width: number; readonly height: number };
  boxes: readonly DrawnBox[];
  tile: boolean;
  source: string;
};

/**
 * What the example shows: nothing yet while a picture is being chosen, the illustration, or a camera's own picture,
 * decoded, with its camera view and grid tile (`realViews`) and where and when it was taken.
 */
export type ExampleShown =
  | { readonly kind: 'choosing' }
  | { readonly kind: 'illustration' }
  | {
    readonly kind: 'real';
    readonly picture: ExamplePicture;
    readonly camera: ExampleView;
    readonly tile: ExampleView;
    readonly cameraId: string;
    /** The camera's name when the picture was chosen, for a camera the catalog no longer holds. */
    readonly cameraName: string;
    readonly atUs: number;
  };

/** The camera view's width and the grid tile's, in CSS px. */
export const CAMERA_WIDTH = 480;
export const TILE_WIDTH = 360;

/** The parts of a canvas the example uses. */
export type ExampleCanvas = Pick<HTMLCanvasElement, 'width' | 'height' | 'setAttribute' | 'removeAttribute'> & {
  getContext(id: '2d', options: { alpha: false }): CanvasRenderingContext2D | null;
};

const pictures = new Map<string, ExamplePicture>();

/** The picture at `url`, loaded and decoded once for the page and shared by every canvas that shows it. `make` stands in for `new Image()` in tests. */
export function examplePicture(url: string, make: () => HTMLImageElement = () => new Image()): ExamplePicture {
  const known = pictures.get(url);
  if (known) return known;
  const image = make();
  image.src = url;
  const picture: ExamplePicture = { image: undefined, settled: Promise.resolve(), waiting: new Set() };
  picture.settled = image.decode().then(() => image, () => null).then((settled) => {
    picture.image = settled;
    const paints = [...picture.waiting];
    picture.waiting.clear();
    for (const paintNow of paints) paintNow();
  });
  pictures.set(url, picture);
  return picture;
}

/** A picture decoded already (a camera's snapshot, chosen only once it has decoded): painted at once, never waited on. */
export function settledPicture(image: CanvasImageSource): ExamplePicture {
  return { image, settled: Promise.resolve(), waiting: new Set() };
}

/** The camera view and the grid tile over a camera's picture of `size` px, each as tall as the picture's proportions make it. */
export function realViews(size: { readonly width: number; readonly height: number }, boxes: readonly DrawnBox[], source: string) {
  const view = (width: number, tile: boolean): ExampleView =>
    ({ size: { width, height: Math.round((width * size.height) / size.width) }, boxes, tile, source });
  return { camera: view(CAMERA_WIDTH, false), tile: view(TILE_WIDTH, true) };
}

/** The empty frame alone, while the picture is being chosen: no boxes, and nothing said about what the canvas drew. */
export function blankExample(canvas: ExampleCanvas, size: ExampleView['size'], ratio: number) {
  frame(canvas, size, ratio);
  if (__SW_TEST_HOOKS__) {
    for (const name of ['data-drawn', 'data-faint', 'data-labels', 'data-example-picture', 'data-example-source']) canvas.removeAttribute(name);
  }
}

/**
 * The line under the example, which is what a screen reader hears: what the rules do, said of the driveway for the
 * illustration and in general for a camera's picture, whose content isn't known in words.
 */
export function exampleCaption(style: BoxStyle, { motionLightsTiles, real }: { motionLightsTiles: boolean; real: boolean }): string {
  const still = real
    ? style.still === 'faint'
      ? 'Things that are moving are drawn in full; things that aren’t moving are drawn faintly.'
      : style.still === 'shown'
        ? 'Things that are moving and things that aren’t are drawn alike.'
        : 'Things that are moving are drawn; things that aren’t moving have no box.'
    : style.still === 'faint'
      ? 'The person walking past is drawn in full; the parked car, which hasn’t moved for 30 seconds, is drawn faintly.'
      : style.still === 'shown'
        ? 'The person walking past and the parked car, which hasn’t moved for 30 seconds, are drawn alike.'
        : 'The person walking past is drawn; the parked car, which hasn’t moved for 30 seconds, has no box.';
  const stillLabels = style.still === 'hidden' ? '' : style.stillLabels === 'on'
    ? ' Still boxes also show labels.'
    : ' Still boxes show labels when focused.';
  const labels = style.label === 'confidence' ? 'Labels give the class and how sure detection is.' : 'Labels give the class.';
  const tiles = style.tiles === 'never'
    ? 'Grid tiles draw no boxes.'
    : 'Grid tiles 320 px wide and wider draw them too, labelled from 480 px.';
  const mover = real ? 'plain motion' : 'the wind';
  const motion = motionLightsTiles
    ? ` When only ${mover} moves something, the tile is outlined faintly, with MOTION.`
    : ` When only ${mover} moves something, the tile isn’t outlined.`;
  return `${still}${stillLabels} ${labels} ${tiles}${motion}`;
}

/**
 * Paints `view` on `canvas` at `ratio` device px per CSS px with `rules`: at once when `picture` has settled, otherwise
 * the empty frame now and the whole of it once the picture settles. Returns a function that drops a paint still
 * waiting, for when the rules change first or the canvas goes away.
 */
export function paintExample(canvas: ExampleCanvas, picture: ExamplePicture, view: ExampleView, rules: BoxStyle, ratio: number): () => void {
  if (picture.image !== undefined) {
    paint(canvas, picture.image, view, rules, ratio);
    return () => {};
  }
  frame(canvas, view.size, ratio);
  const paintLater = () => paint(canvas, picture.image ?? null, view, rules, ratio);
  picture.waiting.add(paintLater);
  return () => { picture.waiting.delete(paintLater); };
}

/** Sizes the canvas for `size` at `ratio` and fills it with the empty frame's colour; the context is left scaled to CSS px. */
function frame(canvas: ExampleCanvas, size: ExampleView['size'], ratio: number): CanvasRenderingContext2D | null {
  canvas.width = Math.round(size.width * ratio);
  canvas.height = Math.round(size.height * ratio);
  const context = canvas.getContext('2d', { alpha: false });
  if (!context) return null;
  context.setTransform(ratio, 0, 0, ratio, 0, 0);
  context.fillStyle = EMPTY_PICTURE;
  context.fillRect(0, 0, size.width, size.height);
  return context;
}

/** The empty frame, the picture over it when there is one, then the boxes over both. */
function paint(canvas: ExampleCanvas, image: CanvasImageSource | null, view: ExampleView, rules: BoxStyle, ratio: number) {
  const context = frame(canvas, view.size, ratio);
  if (!context) return;
  if (image) context.drawImage(image, 0, 0, view.size.width, view.size.height);
  context.setTransform(1, 0, 0, 1, 0, 0);
  const painter = new BoxPainter();
  painter.ratio = ratio;
  painter.css = view.size;
  painter.tile = view.tile;
  const places: DrawnBoxPlace[] = [];
  const counts = painter.draw(context, view.boxes, null, places, { style: rules });
  if (__SW_TEST_HOOKS__) {
    canvas.setAttribute('data-drawn', String(counts.drawn));
    canvas.setAttribute('data-faint', String(counts.faint));
    canvas.setAttribute('data-labels', places.map((place) => place.label?.text ?? '').filter(Boolean).join(','));
    canvas.setAttribute('data-example-picture', image ? 'painted' : 'failed');
    canvas.setAttribute('data-example-source', view.source);
  }
}
