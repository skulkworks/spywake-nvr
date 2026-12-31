// How events and boxes are shown, from the one place that decides it: the server's Viewing item (`/viewing`) once it has
// arrived in the mirror, the defaults until then. Every screen reads the rules here, never `/viewing` itself, so a change
// of the item applies everywhere at once, the media worker's painter included (`boxes.ts`). Plain TypeScript, tested
// without a browser.
import { readable, type Readable } from 'svelte/store';
import type { Info, Viewing } from '../lib/sw/api';
import { DEFAULT_BOX_STYLE, type BoxStyle } from '../lib/sw/box-paint';
import type { PlainMotionSetting } from './timeline/events';

/** The Viewing item as the mirror holds it: its version (for If-Match) and its value. */
export type ViewingItem = { readonly version: number; readonly value: Viewing };

export type ViewingRules = {
  /** Plain motion: a faint tick on the camera track only, also listed in Events with a Motion chip, or nothing. */
  readonly plainMotion: PlainMotionSetting;
  /**
   * Whether an open plain motion incident lights its camera's grid tile (an object on the same camera always wins):
   * Viewing's switch, and never while plain motion is hidden, which shows nothing at all.
   */
  readonly plainMotionTiles: boolean;
  /**
   * How boxes are drawn everywhere (the painter's `BoxStyle`): things that aren't moving faint, shown or hidden, with or without labels;
   * labels with the class or the class and confidence; boxes on grid tiles from 320 px wide or never.
   */
  readonly boxes: BoxStyle;
};

/** The rules until the item arrives: the defaults everywhere. */
export const DEFAULT_VIEWING_RULES: ViewingRules = Object.freeze({ plainMotion: 'faint', plainMotionTiles: false, boxes: DEFAULT_BOX_STYLE });

const PLAIN_MOTION: readonly PlainMotionSetting[] = ['faint', 'listed', 'hidden'];
const STILL: readonly BoxStyle['still'][] = ['faint', 'shown', 'hidden'];
const LABELS: Readonly<Record<Viewing['labels'], BoxStyle['label']>> = { class: 'class', class_confidence: 'confidence' };
const TILES: Readonly<Record<Viewing['tile_boxes'], BoxStyle['tiles']>> = { from_320: 'from-320', never: 'never' };

/** The box rules a Viewing item gives; a value this client does not know reads as its default. */
export function viewingBoxStyle(value: Viewing): BoxStyle {
  return {
    still: STILL.includes(value.not_moving) ? value.not_moving : DEFAULT_BOX_STYLE.still,
    stillLabels: value.not_moving_labels === 'on' ? 'on' : DEFAULT_BOX_STYLE.stillLabels,
    label: Object.hasOwn(LABELS, value.labels) ? LABELS[value.labels] : DEFAULT_BOX_STYLE.label,
    tiles: Object.hasOwn(TILES, value.tile_boxes) ? TILES[value.tile_boxes] : DEFAULT_BOX_STYLE.tiles,
  };
}

/**
 * The rules of the server's Viewing item, or the defaults without one. A value this client does not know reads as its
 * default, so a later server's new choice never leaves a screen without a rule.
 */
export function viewingRulesFrom(item: ViewingItem | null): ViewingRules {
  if (!item) return DEFAULT_VIEWING_RULES;
  const plainMotion = PLAIN_MOTION.includes(item.value.plain_motion) ? item.value.plain_motion : 'faint';
  const plainMotionTiles = item.value.plain_motion_tiles === 'on' && plainMotion !== 'hidden';
  return { plainMotion, plainMotionTiles, boxes: viewingBoxStyle(item.value) };
}

/**
 * Whether the rules are the server's: `/info` is read and its Viewing item has arrived. Until then
 * the rules are the defaults, which may not be the server's.
 */
export function viewingKnown(info: Info | null | undefined, item: ViewingItem | null): boolean {
  return info != null && item !== null;
}

/**
 * Above the player while it plays a plain motion incident opened from a direct link (an event in the address, the
 * camera route, a notification) on a server where plain motion is hidden: the person asked for
 * that incident, so it opens, and this says why no list shows it.
 */
export const HIDDEN_MOTION_NOTE = 'Plain motion is hidden on this server, so this event isn’t listed.';

/**
 * Whether a player or page showing `item` says `HIDDEN_MOTION_NOTE`: a plain motion incident while plain motion is
 * hidden, whether its footage plays or, its camera being Disabled, only its snapshot shows.
 */
export function hiddenMotionNoted(item: { readonly kind: string } | null | undefined, setting: PlainMotionSetting): boolean {
  return item?.kind === 'motion' && setting === 'hidden';
}

/**
 * Whether the plain motion setting just became Hidden, from one known setting to the next: a
 * selected motion row is then let go. The first known setting is not a change, so a link opened on a Hidden server
 * stays open.
 */
export function becameHidden(previous: PlainMotionSetting | null, next: PlainMotionSetting): boolean {
  return previous !== null && previous !== 'hidden' && next === 'hidden';
}

/** Whether two sets of rules say the same thing. */
function sameViewingRules(a: ViewingRules, b: ViewingRules): boolean {
  return a.plainMotion === b.plainMotion && a.plainMotionTiles === b.plainMotionTiles
    && a.boxes.still === b.boxes.still && a.boxes.stillLabels === b.boxes.stillLabels
    && a.boxes.label === b.boxes.label && a.boxes.tiles === b.boxes.tiles;
}

/**
 * The rules as a store over the mirror's Viewing item. It sends a new value only when the rules change, so a Viewing
 * change that moves nothing here redraws nothing.
 */
export function viewingRules(item: Readable<ViewingItem | null>): Readable<ViewingRules> {
  return readable(DEFAULT_VIEWING_RULES, (set) => {
    let last: ViewingRules | null = null;
    return item.subscribe(($item) => {
      const next = viewingRulesFrom($item);
      // Svelte's stores send every object they are given, even the same one, so the comparison is done here.
      if (last && sameViewingRules(last, next)) return;
      last = next;
      set(next);
    });
  });
}
