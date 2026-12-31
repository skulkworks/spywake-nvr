// What Settings says about camera text (`TextOverlayEditor.svelte`) and does with its list, as plain functions: how a
// text looks once it is filled in, the pieces that fill themselves in, where it stands, and its order.
import type { TextAnchor, TextOverlay, TextOverlayStyle } from '../../lib/sw/api';
import { expandText, parsePattern, parseTemplate, type TextConfig, type TextFrame } from '../../lib/sw/text-overlay-format';

/** The most texts a camera can have. */
export const MOST_TEXTS = 4;

/** What fills itself in on each picture, in the words on its button. */
export const PIECES = [
  { word: 'name', label: 'Camera name' },
  { word: 'time', label: 'Time' },
  { word: 'date', label: 'Date' },
  { word: 'stream', label: 'Main or Sub' },
  { word: 'resolution', label: 'Picture size' },
  { word: 'fps', label: 'Frames a second' },
  { word: 'rec', label: 'Recording dot' },
] as const;

/** Which of the two a camera shows, in the same words everywhere: its own list, or what is set for every camera. */
export const textOf = (custom: boolean) => (custom ? 'Custom text' : 'Default text');

/** The places on the picture, by row from the top left. */
export const PLACES: readonly { readonly anchor: TextAnchor; readonly label: string }[] = [
  { anchor: 'top_left', label: 'Top left' }, { anchor: 'top_center', label: 'Top centre' }, { anchor: 'top_right', label: 'Top right' },
  { anchor: 'middle_left', label: 'Middle left' }, { anchor: 'middle_center', label: 'Centre' }, { anchor: 'middle_right', label: 'Middle right' },
  { anchor: 'bottom_left', label: 'Bottom left' }, { anchor: 'bottom_center', label: 'Bottom centre' }, { anchor: 'bottom_right', label: 'Bottom right' },
];
export const placeLabel = (anchor: TextAnchor) => PLACES.find((place) => place.anchor === anchor)?.label ?? '';

/** What a picture can say of itself, for a text shown away from one: everything the preview's own picture doesn't. */
export function exampleFrame(shown: TextFrame | undefined, nowUs: number): TextFrame {
  const known = Object.fromEntries(Object.entries(shown ?? {}).filter(([, value]) => value !== undefined));
  return { pts: nowUs, stream: 'main', width: 3840, height: 2160, fps: 20, recorded: true, ...known };
}

/** A text as it reads on the picture. */
export function textAsShown(template: string, config: TextConfig, frame: TextFrame): string {
  return expandText(template, config, frame).map(({ text }) => text).join('').trim() || template;
}

/** The first thing in braces that stands for nothing, and so is shown as it is typed; null when all is well. */
export function unknownPiece(template: string): string | null {
  return parseTemplate(template).find((part) => part.invalid)?.literal ?? null;
}

/** `{word}` put into `text` in place of what is selected, and where the caret goes after it. */
export function withPiece(text: string, word: string, from: number, to: number): { readonly text: string; readonly caret: number } {
  const piece = `{${word}}`;
  return { text: text.slice(0, from) + piece + text.slice(to), caret: from + piece.length };
}

/** What is wrong with its words, or null. */
export function textProblem({ template }: TextOverlay): string | null {
  if (!template.trim()) return 'Type something, or press one of the buttons below.';
  if ([...template].length > 256) return 'This is too long: 256 characters at most.';
  return null;
}
/** What is wrong with its distance from the edge, or null. */
export const distanceProblem = ({ margin_pct }: TextOverlay): string | null =>
  (Number.isInteger(margin_pct) && margin_pct >= 0 && margin_pct <= 12 ? null : 'Type a whole number from 0 to 12.');

/** The text above (-1) or below (1) this one at the same place on the picture, whose turn it can take; null for none. Between places the order shows nowhere. */
export function neighbour(rows: readonly TextOverlay[], index: number, step: -1 | 1): number | null {
  for (let i = index + step; rows[i]; i += step) if (rows[i].anchor === rows[index].anchor) return i;
  return null;
}
/** The two texts in each other's turn. Texts at the foot of the picture are stacked from below, so the first is the lowest. */
export function swapped(rows: readonly TextOverlay[], a: number, b: number): TextOverlay[] {
  return rows.map((_, i) => rows[i === a ? b : i === b ? a : i]);
}
/** Which way in the list is up on the picture. */
export const upwards = (anchor: TextAnchor): -1 | 1 => (anchor.startsWith('bottom') ? 1 : -1);

/** A new text: the first piece and the first corner not in use. */
export function newText(rows: readonly TextOverlay[]): TextOverlay {
  const free = (['top_left', 'top_right', 'bottom_left', 'bottom_right'] as const).find((anchor) => !rows.some((row) => row.anchor === anchor));
  const word = ['name', 'time', 'date'].find((word) => !rows.some(({ template }) => template.includes(`{${word}`)));
  return { enabled: true, template: `{${word ?? 'name'}}`, anchor: free ?? 'top_left', margin_pct: 2 };
}

/** How text looks, in a line: "Standard, white, 3% of the picture’s height, with a shadow". */
export function lookWords(style: TextOverlayStyle): string {
  const colour = style.color.toUpperCase();
  return [
    `${style.font === 'rounded' ? 'Rounded' : 'Standard'}${style.weight === 'bold' ? ' bold' : ''}`,
    colour === '#FFFFFF' ? 'white' : colour,
    `${style.size_pct}% of the picture’s height`,
    ...(style.edge === 'none' ? [] : [style.edge === 'shadow' ? 'with a shadow' : 'with an outline']),
    ...(style.background === 'box' ? ['on a dark box'] : []),
    ...(style.opacity_pct < 100 ? [`${style.opacity_pct}% solid`] : []),
  ].join(', ');
}

/** The ways to write the date and the time that are offered by example; any other can be typed. */
export const DATE_WAYS = ['yyyy-MM-dd', 'MMM d, yyyy', 'EEE, MMM d', 'dd.MM.yyyy'] as const;
export const TIME_WAYS = ['HH:mm:ss', 'HH:mm', 'h:mm:ss a', 'HH:mm:ss XXX'] as const;
export const isPattern = (pattern: string) => parsePattern(pattern) !== null;
export const patternAsShown = (kind: 'date' | 'time', pattern: string, config: TextConfig, frame: TextFrame) =>
  textAsShown(`{${kind}}`, { ...config, [kind]: pattern }, frame);
