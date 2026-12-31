// The rounded letters of camera text: the same font file in every client, since no browser and no system has one that can
// be counted on (`tools/fonts/rounded.py`). It is fetched from this server the first time some text is laid out with it,
// on the page and in the media worker each for itself. Until it is there the text shows in the standard letters, and what
// drew it draws again when `onTextFont` calls.
import bold from '../../assets/fonts/Nunito-ExtraBold.woff2?url';
import normal from '../../assets/fonts/Nunito-Medium.woff2?url';
import type { TextOverlayStyle } from './api';
import type { TextConfig } from './text-overlay-format';

/** Its name on a canvas. Not Nunito's own, which may be another version on somebody's computer. */
export const ROUNDED = 'sw-rounded';
const FILES = { normal, bold };
type Weight = keyof typeof FILES;
export const weightOf = (style: Pick<TextOverlayStyle, 'weight'>): Weight => (style.weight === 'bold' ? 'bold' : 'normal');

/** After a failure it is asked for again, but not for each picture. */
const AGAIN_MS = 30_000;
const faces = new Map<Weight, { ready: boolean; failedAt?: number; done: Promise<void> }>();
const listeners = new Set<() => void>();
let came = 0;

/** Changes whenever text may be laid out differently because a font has come. */
export const textFonts = () => came;
/** Calls `run` whenever a font has come, until the returned function is called. */
export function onTextFont(run: () => void): () => void {
  listeners.add(run);
  return () => { listeners.delete(run); };
}

function load(weight: Weight) {
  const fonts = (globalThis as { fonts?: FontFaceSet }).fonts ?? globalThis.document?.fonts;
  if (typeof FontFace !== 'function' || !fonts) return undefined;
  const known = faces.get(weight);
  if (known && (known.failedAt === undefined || Date.now() - known.failedAt < AGAIN_MS)) return known;
  const face = { ready: false, failedAt: undefined as number | undefined, done: Promise.resolve() };
  faces.set(weight, face);
  face.done = new FontFace(ROUNDED, `url(${FILES[weight]})`, { weight }).load().then((loaded) => {
    fonts.add(loaded);
    face.ready = true;
    came++;
    for (const run of [...listeners]) run();
  }, () => { face.failedAt = Date.now(); });
  return face;
}

/** Whether the rounded letters can be drawn with now. Asks for them when they aren't here. */
export const hasRounded = (weight: Weight) => load(weight)?.ready === true;

/** For a picture that is drawn once: settles when the fonts `config` uses have come or can't be had, or null when there is nothing to wait for. */
export function fontsComing(config: TextConfig | undefined): Promise<unknown> | null {
  const coming = (config?.rows ?? []).filter(({ enabled }) => enabled).flatMap(({ style }) => {
    if ((style?.font ?? config!.style.font) !== 'rounded') return [];
    const face = load(weightOf({ weight: style?.weight ?? config!.style.weight }));
    return face && !face.ready && face.failedAt === undefined ? [face.done] : [];
  });
  return coming.length ? Promise.all(coming) : null;
}
