// Enhance: a part of a picture that stands still, enlarged by a model on the server
// When it is offered and what it says are the same in the apps:
// `shared-fixtures/enhance.json`, which their tests read too.
import { snapshotFileName } from './camera-save';
import type { PictureView } from './picture-zoom';
import type { StreamFootage } from '../lib/sw/api';
import type { Rect } from '../lib/sw/box-paint';
import { drawSnapshotBoxes, savedSize } from '../lib/sw/snapshot';
import type { TextConfig, TextFrame } from '../lib/sw/text-overlay-format';

/** A server with this enlarges parts of recorded pictures. Only one on a Mac has it. */
export const ENHANCE_CAPABILITY = 'cameras.enhance';
/** And one with this a part of a live picture it is sent, which it hasn't recorded. */
export const ENHANCE_SENT_CAPABILITY = 'cameras.enhance_sent';

export const ENHANCE = {
  button: 'Enhance',
  label: 'Enhanced',
  preparing: 'Getting ready…',
  serverOffline: 'The server has to fetch a model once, and that needs the internet. Try again when it’s online.',
  gone: 'This moment’s video is no longer kept.',
  failed: 'This picture couldn’t be enhanced.',
  save: 'Enhanced picture',
  original: 'Original picture',
  originalLabel: 'Original',
  showOriginal: 'Show the original',
  showEnhanced: 'Show the enhanced picture',
  saveShown: 'Save this picture',
} as const;

/** The buttons at the picture's top left while there is an enhanced one, in their order, and each one's key. */
export const ENHANCE_CHIPS = [{ chip: 'compare', key: 'O' }, { chip: 'save', key: 'S' }] as const;

/** The longest side of a part, in pixels of the recording. */
export const LARGEST_PART = 1920;
/** Working shows only after this long: most are there before it. */
export const SIGN_AFTER_MS = 300;
/** While the server gets its model, it is asked again this often. */
export const ASK_AGAIN_MS = 2_000;
/** After a panel or the window's edge has moved, the picture's new room counts once it has been still this long. */
export const SETTLED_MS = 300;
/** What went wrong is said this long. */
export const REFUSED_FOR_MS = 6_000;
/** Tries while others are being enhanced, each after the time the server says. */
const BUSY_TRIES = 5;

export type EnhanceMoment = {
  readonly recorded: boolean;
  /** Neither playing nor on its way somewhere. */
  readonly still: boolean;
  readonly zoomed: boolean;
  /** The recorded picture it would be made from. */
  readonly picture: { readonly width: number; readonly height: number } | null;
  /** The part on the screen, in fractions of the picture. */
  readonly part: PictureView | null;
  /** How wide that part is drawn, in the screen's own pixels. */
  readonly drawn: number;
};

/** Whether there is something to enhance: few enough pixels for the model, and drawn larger than they are. */
export function offersEnhance({ recorded, still, zoomed, picture, part, drawn }: EnhanceMoment): boolean {
  if (!recorded || !still || !zoomed || !picture || !part) return false;
  const width = part.w * picture.width, height = part.h * picture.height;
  // Half a pixel over is a rounding, which the cut to whole pixels takes in.
  return width > 0 && height > 0 && Math.max(width, height) <= LARGEST_PART + 0.5 && drawn > width;
}

/**
 * Whether the main stream has the moment on the screen, when it isn't what plays. The same in the apps. `read` is what the
 * coverage read from the server says, null where none was read yet; `footage` the main stream's as the server's live entry
 * has it, null for none and undefined when nothing is known of the camera's. Also true when it only may have it: the server
 * is asked, and knows.
 */
export function mainRecorded(atUs: number, read: boolean | null, footage: Pick<StreamFootage, 'earliest_us' | 'recording_since_us' | 'last_end_us'> | null | undefined): boolean {
  // Coverage is some seconds behind what is being recorded now.
  if (footage?.recording_since_us != null && footage.recording_since_us <= atUs) return true;
  if (read !== null) return read;
  if (footage === undefined) return true;
  if (footage === null || footage.earliest_us > atUs) return false;
  return footage.recording_since_us != null || atUs <= (footage.last_end_us ?? 0);
}

type Size = { readonly width: number; readonly height: number };
/** How large the picture is that it would be made from: the main stream's, or the one on the screen where that has none or its size isn't known. */
export const sourceSize = (main: boolean, mainSize: Size | null, shown: Size | null): Size | null => (main ? mainSize ?? shown : shown);

/** "Front Door 2027-01-15 08-00-00 Enhanced.png" */
export function enhancedFileName(cameraName: string, ptsUs: number, timeZone: string): string {
  return snapshotFileName(cameraName, ptsUs, timeZone).replace(/\.png$/, ` ${ENHANCE.label}.png`);
}

/** The enlarged picture, decoded, with the part it shows and its time. */
export type EnhancedPicture = { readonly bitmap: ImageBitmap; readonly part: PictureView; readonly ptsUs: number };

export type EnhanceView =
  | { readonly kind: 'off' }
  /** `sign`: it has taken long enough to show that it goes on. `preparing`: the server is getting its model. */
  | { readonly kind: 'working'; readonly sign: boolean; readonly preparing: boolean }
  /** `original`: the picture it was made from is on the screen instead, to compare the two. */
  | { readonly kind: 'on'; readonly picture: EnhancedPicture; readonly original: boolean }
  | { readonly kind: 'refused'; readonly text: string };

/** The part a server says it used ("0.25,0.5,0.125,0.125"), or null when it says none. */
export function usedPart(header: string | null): PictureView | null {
  const [x, y, w, h, more] = (header ?? '').split(',').map((each) => (each.trim() === '' ? NaN : Number(each)));
  if (more !== undefined || ![x, y, w, h].every((each) => each !== undefined && Number.isFinite(each)) || !(w! > 0) || !(h! > 0)) return null;
  return { x: x!, y: y!, w: w!, h: h! };
}

/** The part to ask for: the canvas ends on whole screen pixels, so what it shows can reach past the picture by less than one. */
export function insidePicture({ x, y, w, h }: PictureView): PictureView {
  const left = Math.max(0, x), top = Math.max(0, y);
  return { x: left, y: top, w: Math.min(1, x + w) - left, h: Math.min(1, y + h) - top };
}

/** Whether a picture of `part` has all of `view`, but for less than a screen's pixel. */
export function covers(part: PictureView, view: PictureView): boolean {
  const little = 1e-4;
  return part.x <= view.x + little && part.y <= view.y + little && part.x + part.w >= view.x + view.w - little && part.y + part.h >= view.y + view.h - little;
}

/** Where a picture of `part` goes in a box that shows `view`, in percent of the box. */
export function placeOf(part: PictureView, view: PictureView): { left: number; top: number; width: number; height: number } {
  return {
    left: ((part.x - view.x) / view.w) * 100, top: ((part.y - view.y) / view.h) * 100,
    width: (part.w / view.w) * 100, height: (part.h / view.h) * 100,
  };
}

/** One press: what asks for it, and asks again while the server is getting ready or busy. */
export type EnhanceAsk = (part: PictureView, atUs: number, signal: AbortSignal) => () => Promise<Response | null>;

const NOTHING = new Blob([], { type: 'image/jpeg' });
/**
 * What asks for a part that is sent, which can be a few MB: it is cut out once, and only goes to a server that has its model.
 * Until then an empty body asks for that.
 */
export function sending<T extends { readonly blob: Blob }>(cut: Promise<T | null>, send: (cut: T, body: Blob) => Promise<Response | null>): () => Promise<Response | null> {
  let there = false;
  return async () => {
    const part = await cut;
    if (!part) return null;
    if (!there) {
      const answer = await send(part, NOTHING);
      const code = answer?.headers.get('X-Error-Code');
      if (!answer || code === 'enhance_preparing' || code === 'enhance_no_model' || code === 'rate_limited') return answer;
      there = true;
    }
    return send(part, part.blob);
  };
}
export type EnhancerDeps = {
  readonly ask: EnhanceAsk;
  /** Runs once after `ms`; the function it gives cancels it. */
  readonly after: (ms: number, run: () => void) => () => void;
  readonly changed: (view: EnhanceView) => void;
  /** Decoded before it is shown, so it takes the old picture's place without a gap. */
  readonly decode: (file: Blob) => Promise<ImageBitmap>;
};

/** One press of Enhance at a time, from asking to the picture or a refusal. Nothing it got is kept once it ends. */
export class Enhancer {
  private state: EnhanceView = { kind: 'off' };
  private stop: AbortController | null = null;
  private cancelTimer: (() => void) | undefined;
  private cancelSettle: (() => void) | undefined;

  constructor(private readonly deps: EnhancerDeps) {}

  get view(): EnhanceView { return this.state; }

  /** The button: on while off or refused, else off. */
  press(part: PictureView, atUs: number) {
    if (this.state.kind === 'working' || this.state.kind === 'on') this.end();
    else void this.start(part, atUs);
  }

  /** Back to the original: the picture moved, played on or went, or the button was pressed again. */
  end() {
    this.cancelSettle?.();
    this.cancelSettle = undefined;
    this.stop?.abort();
    this.stop = null;
    this.set({ kind: 'off' });
  }

  /** The original in place of the enhanced picture, or back. Nothing is asked for again. */
  compare() {
    if (this.state.kind === 'on') this.set({ ...this.state, original: !this.state.original });
  }

  /** The picture's room is changing, and the part in view with it, by no wish to look elsewhere. */
  get settling(): boolean { return this.cancelSettle !== undefined; }

  /**
   * A panel or the window's edge moved. What is there stays, and where it doesn't cover what is in view then (`next`, null
   * when that can't be enhanced), one that does takes its place.
   */
  resized(next: () => { readonly part: PictureView; readonly atUs: number } | null) {
    if (this.state.kind !== 'working' && this.state.kind !== 'on') return;
    this.cancelSettle?.();
    this.cancelSettle = this.deps.after(SETTLED_MS, () => {
      this.cancelSettle = undefined;
      const to = next();
      if (!to) this.end();
      else if (this.state.kind !== 'on' || !covers(this.state.picture.part, to.part)) void this.start(to.part, to.atUs);
    });
  }

  private set(view: EnhanceView) {
    this.cancelTimer?.();
    this.cancelTimer = undefined;
    if (this.state.kind === 'off' && view.kind === 'off') return;
    if (this.state.kind === 'on' && !(view.kind === 'on' && view.picture === this.state.picture)) this.state.picture.bitmap.close();
    this.state = view;
    this.deps.changed(view);
  }

  private async start(part: PictureView, atUs: number) {
    this.stop?.abort();
    const stop = (this.stop = new AbortController());
    const gone = () => stop.signal.aborted;
    // One that is there stays until the next has come.
    if (this.state.kind !== 'on') {
      this.set({ kind: 'working', sign: false, preparing: false });
      this.cancelTimer = this.deps.after(SIGN_AFTER_MS, () => this.set({ kind: 'working', sign: true, preparing: false }));
    }
    const wait = (ms: number) => new Promise<void>((done) => {
      const cancel = this.deps.after(ms, done);
      stop.signal.addEventListener('abort', () => { cancel(); done(); }, { once: true });
    });
    const ask = this.deps.ask(part, atUs, stop.signal);
    for (let busy = 0; ;) {
      const answer = await ask();
      if (gone()) return;
      if (answer?.ok) {
        const bitmap = await answer.blob().then((file) => this.deps.decode(file)).catch(() => null);
        const used = usedPart(answer.headers.get('X-Enhanced-Part')), at = Number(answer.headers.get('X-Picture-Us'));
        if (bitmap && used && Number.isSafeInteger(at) && at > 0 && !gone()) {
          // One for a room of another size leaves whichever is on the screen.
          const original = this.state.kind === 'on' && this.state.original;
          return this.set({ kind: 'on', picture: { bitmap, part: used, ptsUs: at }, original });
        }
        bitmap?.close();
        return gone() ? undefined : this.refuse(ENHANCE.failed);
      }
      const code = answer?.headers.get('X-Error-Code');
      if (code === 'enhance_preparing') {
        if (this.state.kind !== 'working' || !this.state.preparing) this.set({ kind: 'working', sign: true, preparing: true });
        await wait(ASK_AGAIN_MS);
      } else if (code === 'rate_limited' && busy < BUSY_TRIES) {
        busy += 1;
        await wait(Math.min(10, Math.max(1, Number(answer?.headers.get('Retry-After')) || 1)) * 1_000);
      } else {
        return this.refuse(code === 'enhance_no_model' ? ENHANCE.serverOffline : code === 'footage_gone' ? ENHANCE.gone : ENHANCE.failed);
      }
      if (gone()) return;
    }
  }

  private refuse(text: string) {
    this.stop = null;
    this.set({ kind: 'refused', text });
    this.cancelTimer = this.deps.after(REFUSED_FOR_MS, () => this.set({ kind: 'off' }));
  }
}

/** Where the word goes in a saved picture, in its pixels: a plate in the bottom left corner, as large as the picture allows. */
export function wordPlace(width: number, height: number): { size: number; x: number; y: number; pad: number } {
  const size = Math.round(Math.min(Math.max(14, Math.min(width, height) * 0.04), width / 6));
  const pad = Math.round(size * 0.5);
  return { size, x: pad, y: height - pad - size * 2, pad };
}

/** How far down the word's plate begins: at `y`, or above the camera's text (`text`) where that stands in the same corner. */
export function wordTop({ x, y, width, height, pad }: { x: number; y: number; width: number; height: number; pad: number }, text: readonly Rect[]): number {
  const beside = text.filter(([left, , wide]) => left < x + width && left + wide > x).sort((a, b) => b[1] - a[1]);
  return Math.max(0, beside.reduce((at, [, top, , high]) => (top < at + height && top + high > at ? top - pad - height : at), y));
}

/** The size an enhanced picture is saved at: at the proportions it is shown in (`aspect`, the whole picture's). */
export const enhancedSize = ({ bitmap, part }: EnhancedPicture, aspect: number | undefined) =>
  savedSize(bitmap.width, bitmap.height, aspect === undefined ? undefined : aspect * part.w / part.h);

/** The picture to save, with `text`, the camera's, as on the original, and "Enhanced" in its corner. Null when it can't be made. */
export async function enhancedFile(enhanced: EnhancedPicture, aspect: number | undefined, text?: TextConfig, frame?: TextFrame): Promise<Blob | null> {
  try {
    const { bitmap } = enhanced, { width, height } = enhancedSize(enhanced, aspect);
    const canvas = new OffscreenCanvas(width, height);
    const context = canvas.getContext('2d', { alpha: false });
    if (!context) return null;
    context.imageSmoothingQuality = 'high';
    context.drawImage(bitmap, 0, 0, width, height);
    const written = drawSnapshotBoxes(context, [], width, height, text, frame);
    const { size, x, y: low, pad } = wordPlace(width, height);
    context.font = `600 ${size}px -apple-system, system-ui, sans-serif`;
    context.textBaseline = 'middle';
    context.fillStyle = 'rgba(0, 0, 0, 0.62)';
    const plate = { x, y: low, width: context.measureText(ENHANCE.label).width + size * 1.4, height: size * 2 - pad, pad };
    const y = wordTop(plate, written);
    context.beginPath();
    context.roundRect(x, y, plate.width, plate.height, size * 0.4);
    context.fill();
    context.fillStyle = '#fff';
    context.fillText(ENHANCE.label, x + size * 0.7, y + (size * 2 - pad) / 2);
    return await canvas.convertToBlob({ type: 'image/png' });
  } catch {
    return null;
  }
}
