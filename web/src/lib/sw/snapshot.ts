// A snapshot of the picture on screen ("Save and snapshot"): the decoded picture drawn at the
// stream's full size on a canvas of its own and encoded as PNG, in the media worker that holds the picture. The
// canvas on screen is sized to its box, not the stream, so it is never read.
//
// Zoomed in, the part on the screen, enlarged where it has few pixels (`savedPart`), else the whole picture. Without boxes unless the owner's "Include boxes" is on: then the picture's boxes, as the engine drew them on screen with that
// picture, are drawn onto it at the large tier, scaled by its width over 1920 (`drawSnapshotBoxes`), before it is
// encoded.
import { paintText, textFor } from './text-overlays';
import type { TextConfig, TextFrame } from './text-overlay-format';
import { BoxPainter, type Rect } from './box-paint';
import type { DrawnBox } from './overlays';

/** A snapshot: the PNG, the picture's time and its size in pixels. */
export type Snapshot = { readonly blob: Blob; readonly ptsUs: number; readonly width: number; readonly height: number };

/** A part of a picture in fractions of it. */
type CutPart = { readonly x: number; readonly y: number; readonly w: number; readonly h: number };

/** The live picture a view was paused on: its time and size, and the part asked for, cut out of it (`cutOut`). */
export type HeldPicture = {
  readonly ptsUs: number; readonly width: number; readonly height: number;
  readonly cut: { readonly blob: Blob; readonly part: CutPart } | null;
};

/** The quality of a part that is sent to be enhanced: high enough that its own marks stay well under the camera's. */
const CUT_QUALITY = 0.95;

/** The whole pixels `part` touches in a picture of `width` x `height`, `most` a side at most, as the server cuts them. */
export function wholePixels(part: CutPart, width: number, height: number, most: number): { x: number; y: number; width: number; height: number } | null {
  const edges = (from: number, size: number, side: number) => {
    const first = Math.min(Math.max(0, Math.floor(from * side + 1e-6)), side - 1);
    return { first, length: Math.min(most, Math.max(1, Math.min(side, Math.ceil((from + size) * side - 1e-6)) - first)) };
  };
  if (!(width > 0 && height > 0 && part.w > 0 && part.h > 0)) return null;
  const across = edges(part.x, part.w, width), down = edges(part.y, part.h, height);
  return { x: across.first, y: down.first, width: across.length, height: down.length };
}

/** `part` of a decoded picture as a JPEG in the picture's own pixels, with the part it really is; null when it can't be made. */
export async function cutOut(frame: VideoFrame, part: CutPart, most: number): Promise<HeldPicture['cut']> {
  const { displayWidth: width, displayHeight: height } = frame;
  const cut = wholePixels(part, width, height, most);
  if (!cut) return null;
  try {
    const canvas = new OffscreenCanvas(cut.width, cut.height);
    const context = canvas.getContext('2d', { alpha: false });
    if (!context) return null;
    // Moved and not cut by a source rectangle, which WebKit ignores for a VideoFrame (see `paint`).
    context.drawImage(frame, -cut.x, -cut.y, width, height);
    const blob = await canvas.convertToBlob({ type: 'image/jpeg', quality: CUT_QUALITY });
    return { blob, part: { x: cut.x / width, y: cut.y / height, w: cut.width / width, h: cut.height / height } };
  } catch {
    return null;
  }
}

/** What a snapshot shows when it isn't the whole picture, and the size of the enhanced picture's file where there is one of it. */
export type SnapshotPart = CutPart & { readonly size?: { readonly width: number; readonly height: number } };

/** A saved part with fewer pixels than this on its longer side is enlarged to it. */
const PART_SIDE = 1920;

/**
 * The part a file shows, and the file's size, for a picture of `width` x `height` pixels saved whole at `whole`
 * (`savedSize`): the whole pixels in view, as Enhance takes them, or exactly what an enhanced picture shows and as large.
 * Never smaller than its own pixels. Null for no part at all. The apps have the same (`picture-proportions.json`).
 */
export function savedPart(part: SnapshotPart, width: number, height: number, whole: { readonly width: number; readonly height: number }): (CutPart & { width: number; height: number }) | null {
  const cut = wholePixels(part, width, height, Infinity);
  if (!cut) return null;
  const { x, y, w, h } = part.size ? part : { x: cut.x / width, y: cut.y / height, w: cut.width / width, h: cut.height / height };
  const own = { width: whole.width * w, height: whole.height * h };
  if (part.size && part.size.width >= own.width) return { x, y, w, h, ...part.size };
  const larger = Math.max(1, PART_SIDE / Math.max(own.width, own.height));
  return { x, y, w, h, width: Math.max(1, Math.round(own.width * larger)), height: Math.max(1, Math.round(own.height * larger)) };
}

/** How long a snapshot waits for the next picture to be painted before it gives up. */
export const SNAPSHOT_WAIT_MS = 3_000;

/** The width a snapshot's boxes are laid out at: the large tier, scaled to the picture by its width over this. */
export const SNAPSHOT_BOX_WIDTH = 1920;

/**
 * Draws `boxes` onto a picture `width × height` pixels (a snapshot), which shows all of the camera's or its part `view`: as on a picture drawn 1920 CSS px wide (the
 * large tier, with labels), at `width / 1920` pixels a CSS px, so lines and labels keep their proportion to the picture
 * at any stream size. The owner's look (things not moving, label content) applies; nothing is focused.
 * Where `text` went, in the picture's pixels.
 */
export function drawSnapshotBoxes(context: OffscreenCanvasRenderingContext2D, boxes: readonly DrawnBox[], width: number, height: number, text?: TextConfig, frame: TextFrame = {}, view: CutPart | null = null): Rect[] {
  if (!(width > 0) || !(height > 0) || (!boxes.length && !text)) return [];
  const painter = new BoxPainter();
  painter.ratio = width / SNAPSHOT_BOX_WIDTH;
  painter.css = { width: SNAPSHOT_BOX_WIDTH, height: SNAPSHOT_BOX_WIDTH * height / width };
  const layout = textFor(context, painter, text, frame);
  if (boxes.length) painter.draw(context, boxes, view, undefined, { exclude: layout.rects });
  paintText(context, layout, painter.ratio);
  return layout.rects.map((rect) => rect.map((each) => each * painter.ratio) as Rect);
}

/**
 * The size a picture of `width × height` is saved at: its own, with a squeezed one's short side made longer to `aspect`,
 * the camera's proportions, so none of its detail goes. Many sub streams hold the main stream's view squeezed narrower.
 * One that is off by less than a grid tile lets go by (`SAME_PROPORTIONS`) is saved as it is.
 */
export function savedSize(width: number, height: number, aspect?: number): { width: number; height: number } {
  const wider = aspect === undefined ? 1 : aspect * height / width;
  if (!(wider > 0) || !Number.isFinite(wider) || Math.abs(wider - 1) < 0.03) return { width, height };
  return wider > 1 ? { width: Math.round(width * wider), height } : { width, height: Math.round(height / wider) };
}

/**
 * Draws a decoded picture at its full display size, or with the proportions `aspect` when given (`savedSize`), on a
 * canvas of its own, or `part` of it (`savedPart`), at once (the frame may be closed as soon as this returns), with `boxes` over it when given (`drawSnapshotBoxes`). Null when the picture has no size or no
 * canvas can be made.
 */
export function capturePicture(frame: VideoFrame | ImageBitmap, boxes: readonly DrawnBox[] | null = null, text?: TextConfig, info?: TextFrame, aspect?: number, part?: SnapshotPart | null): OffscreenCanvas | null {
  const pixelWidth = "displayWidth" in frame ? frame.displayWidth : frame.width;
  const pixelHeight = "displayHeight" in frame ? frame.displayHeight : frame.height;
  const whole = savedSize(pixelWidth, pixelHeight, aspect);
  const shown = part ? savedPart(part, pixelWidth, pixelHeight, whole) : null;
  const { width, height } = shown ?? whole;
  if (!(width > 0 && height > 0) || typeof OffscreenCanvas !== 'function') return null;
  const canvas = new OffscreenCanvas(width, height);
  const context = canvas.getContext('2d', { alpha: false });
  if (!context) return null;
  if (shown) {
    context.imageSmoothingQuality = 'high';
    // Moved and not cut by a source rectangle, as in `cutOut`.
    const across = width / shown.w, down = height / shown.h;
    context.drawImage(frame, -shown.x * across, -shown.y * down, across, down);
  } else context.drawImage(frame, 0, 0, width, height);
  if (boxes || text) drawSnapshotBoxes(context, boxes ?? [], width, height, text, info, shown);
  return canvas;
}

/** The snapshot of a captured picture: its PNG, or null when it cannot be encoded. */
export async function encodeSnapshot(canvas: OffscreenCanvas | null, ptsUs: number): Promise<Snapshot | null> {
  if (!canvas) return null;
  try {
    const blob = await canvas.convertToBlob({ type: 'image/png' });
    return { blob, ptsUs, width: canvas.width, height: canvas.height };
  } catch {
    return null;
  }
}

/**
 * A picture's snapshot, with `boxes` drawn on it when given, captured now and encoded after; null when it cannot be
 * captured (never throws).
 */
export function snapshotOf(frame: VideoFrame | ImageBitmap, ptsUs: number, boxes: readonly DrawnBox[] | null = null, text?: TextConfig, info?: TextFrame, aspect?: number, part?: SnapshotPart | null): Promise<Snapshot | null> {
  let canvas: OffscreenCanvas | null;
  try {
    canvas = capturePicture(frame, boxes, text, { ...info, pts: ptsUs }, aspect, part);
  } catch {
    canvas = null;
  }
  return encodeSnapshot(canvas, ptsUs);
}

/** Which picture a snapshot waits for: its time and its sequence in the lane. */
export type PictureId = { readonly ptsUs: number; readonly sequence: number };

/**
 * Snapshots waiting for a picture to be painted: each is answered once, with the next picture painted (or, when it
 * names one, with that picture: the same time and sequence), or with null after SNAPSHOT_WAIT_MS or when the view
 * closes. Waiting never asks for a picture: it only takes what playback paints.
 */
export class PendingSnapshots {
  private waiting: { resolve: (snapshot: Snapshot | null) => void; timer: ReturnType<typeof setTimeout>; picture?: PictureId; boxes: boolean; text?: TextConfig; part?: SnapshotPart | null }[] = [];

  constructor(private readonly waitMs = SNAPSHOT_WAIT_MS) {}

  /** Some snapshot waits for a picture. */
  get any(): boolean { return this.waiting.length > 0; }

  /** Waits for the next picture painted (or the one named), or `part` of it, with its boxes drawn on it when `boxes` is true. */
  wait(picture?: PictureId, boxes = false, text?: TextConfig, part?: SnapshotPart | null): Promise<Snapshot | null> {
    return new Promise((resolve) => {
      const entry = {
        resolve,
        picture,
        boxes,
        text,
        part,
        timer: setTimeout(() => {
          this.waiting = this.waiting.filter((other) => other !== entry);
          resolve(null);
        }, this.waitMs),
      };
      this.waiting.push(entry);
    });
  }

  /**
   * The picture being painted now answers every snapshot waiting for any picture or for this one (call before the
   * frame is closed), with `boxes()` (the picture's boxes as drawn on screen) for those that asked for boxes. Others
   * keep waiting. `aspect` is the camera's proportions. Never throws: a picture that cannot be captured answers null.
   */
  take(frame: VideoFrame, ptsUs: number, sequence?: number, boxes: () => readonly DrawnBox[] = () => [], info?: TextFrame, aspect?: number) {
    if (!this.waiting.length) return;
    const answered = this.waiting.filter((e) => !e.picture || (e.picture.ptsUs === ptsUs && e.picture.sequence === sequence));
    if (!answered.length) return;
    this.waiting = this.waiting.filter((e) => !answered.includes(e));
    for (const entry of answered) clearTimeout(entry.timer);
    let plain: Promise<Snapshot | null> | undefined;
    let boxed: Promise<Snapshot | null> | undefined;
    for (const entry of answered) {
      const done = entry.text || entry.part ? snapshotOf(frame, ptsUs, entry.boxes ? boxes() : null, entry.text, info, aspect, entry.part) : entry.boxes ? boxed ??= snapshotOf(frame, ptsUs, boxes(), undefined, undefined, aspect) : plain ??= snapshotOf(frame, ptsUs, null, undefined, undefined, aspect);
      void done.then(entry.resolve);
    }
  }

  /** Answers every snapshot waiting with null. */
  clear() {
    const waiting = this.waiting;
    this.waiting = [];
    for (const entry of waiting) {
      clearTimeout(entry.timer);
      entry.resolve(null);
    }
  }
}

/** How long the page waits for the media worker's answer to a snapshot (a 4K PNG takes a while to encode). */
export const SNAPSHOT_ANSWER_MS = 15_000;
