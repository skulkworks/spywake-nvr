/**
 * The design tokens the timeline track is drawn with (tokens.css). The track reads them
 * from its own element, so a `data-pointer` attribute there switches the sizes between mouse and touch.
 * Reading goes through a getter so it can be tested without a browser.
 */

export interface TrackColours {
  readonly well: string;
  readonly wellRim: string;
  readonly coverage: string;
  readonly coverageEdge: string;
  readonly coverageSub: string;
  readonly coverageSubEdge: string;
  readonly beforeOldest: string;
  readonly future: string;
  readonly loadingHatch: string;
  readonly gapLine: string;
  readonly midnightLine: string;
  readonly tick: string;
  readonly tickMidnight: string;
  readonly tickLabel: string;
  readonly tickLabelMidnight: string;
  readonly wellLabel: string;
  readonly live: string;
  readonly playhead: string;
  readonly playheadRing: string;
  readonly hoverLine: string;
  readonly person: string;
  readonly vehicle: string;
  readonly animal: string;
  readonly camera: string;
  readonly leftObject: string;
  readonly unknown: string;
  readonly motion: string;
  readonly accent: string;
  readonly clusterInk: string;
  readonly markBorder: string;
  readonly markBorderHover: string;
  readonly markBorderSelected: string;
  readonly markPulse: string;
}

/** Sizes in CSS pixels. */
export interface TrackSizeTokens {
  readonly head: number;
  readonly well: number;
  readonly labels: number;
  readonly hit: number;
  readonly radius: number;
  readonly edge: number;
  readonly tick: number;
  readonly tickMidnight: number;
  /** Space between the well and the ticks, the gap baseline and the well's bottom, and labels and the track's ends. */
  readonly tickGap: number;
  readonly dash: number;
  readonly dashGap: number;
  readonly hatch: number;
  readonly hatchWidth: number;
  readonly playheadWidth: number;
  /** The hairline under a hovering mouse. */
  readonly hoverLineWidth: number;
  readonly knob: number;
  /** The knob while pressed, and while snapped ("Anatomy": it grows while pressed and when it snaps). */
  readonly knobPressed: number;
  readonly knobSnapped: number;
  readonly wellLabelSize: number;
  /** Clear space kept each side of a label in the well, inside its stretch. */
  readonly wellLabelPad: number;
  readonly tickLabelSize: number;
  readonly markHeight: number;
  readonly markMinWidth: number;
  readonly markRadius: number;
  readonly markGrow: number;
  readonly markStripe: number;
  readonly markPulseWidth: number;
  readonly clusterMinWidth: number;
  readonly clusterLabelSize: number;
  readonly motionHeight: number;
  readonly bracketWidth: number;
  readonly bracketHeight: number;
}

export interface TrackFonts {
  readonly family: string;
  readonly weightMedium: string;
  readonly weightBold: string;
}

/** Motion durations in milliseconds (0 under prefers-reduced-motion). */
export interface TrackMotionTokens {
  readonly pulseMs: number;
}

export interface TrackTokens {
  readonly colours: TrackColours;
  readonly sizes: TrackSizeTokens;
  readonly fonts: TrackFonts;
  readonly motion: TrackMotionTokens;
}

export const TRACK_COLOUR_TOKENS: Readonly<Record<keyof TrackColours, string>> = {
  well: '--sw-well',
  wellRim: '--sw-well-rim',
  coverage: '--sw-coverage',
  coverageEdge: '--sw-coverage-edge',
  coverageSub: '--sw-coverage-sub',
  coverageSubEdge: '--sw-coverage-sub-edge',
  beforeOldest: '--sw-before-oldest',
  future: '--sw-future',
  loadingHatch: '--sw-loading-hatch',
  gapLine: '--sw-gap-line',
  midnightLine: '--sw-midnight-line',
  tick: '--sw-tick',
  tickMidnight: '--sw-tick-midnight',
  tickLabel: '--sw-tick-label',
  tickLabelMidnight: '--sw-tick-label-midnight',
  wellLabel: '--sw-text-3',
  live: '--sw-live',
  playhead: '--sw-playhead',
  playheadRing: '--sw-playhead-ring',
  hoverLine: '--sw-hover-line',
  person: '--sw-person',
  vehicle: '--sw-vehicle',
  animal: '--sw-animal',
  camera: '--sw-camera',
  leftObject: '--sw-left-object',
  unknown: '--sw-unknown',
  motion: '--sw-motion',
  accent: '--sw-accent',
  clusterInk: '--sw-accent-ink',
  markBorder: '--sw-mark-border',
  markBorderHover: '--sw-mark-border-hover',
  markBorderSelected: '--sw-mark-border-selected',
  markPulse: '--sw-mark-pulse',
};

export const TRACK_SIZE_TOKENS: Readonly<Record<keyof TrackSizeTokens, string>> = {
  head: '--sw-track-head',
  well: '--sw-track-well',
  labels: '--sw-track-labels',
  hit: '--sw-track-hit',
  radius: '--sw-r-control',
  edge: '--sw-track-edge',
  tick: '--sw-track-tick',
  tickMidnight: '--sw-track-tick-midnight',
  tickGap: '--sw-1',
  dash: '--sw-track-dash',
  dashGap: '--sw-track-dash-gap',
  hatch: '--sw-track-hatch',
  hatchWidth: '--sw-track-hatch-w',
  playheadWidth: '--sw-playhead-w',
  hoverLineWidth: '--sw-hover-line-w',
  knob: '--sw-playhead-knob',
  knobPressed: '--sw-playhead-knob-pressed',
  knobSnapped: '--sw-playhead-knob-snapped',
  wellLabelSize: '--sw-size-micro',
  wellLabelPad: '--sw-2',
  tickLabelSize: '--sw-size-chip',
  markHeight: '--sw-mark-h',
  markMinWidth: '--sw-mark-min-w',
  markRadius: '--sw-mark-r',
  markGrow: '--sw-mark-grow',
  markStripe: '--sw-mark-stripe',
  markPulseWidth: '--sw-mark-pulse-w',
  clusterMinWidth: '--sw-cluster-min-w',
  clusterLabelSize: '--sw-size-chip',
  motionHeight: '--sw-motion-h',
  bracketWidth: '--sw-bracket-w',
  bracketHeight: '--sw-bracket-h',
};

export const TRACK_FONT_TOKENS: Readonly<Record<keyof TrackFonts, string>> = {
  family: '--sw-font',
  weightMedium: '--sw-weight-medium',
  weightBold: '--sw-weight-bold',
};

export const TRACK_MOTION_TOKENS: Readonly<Record<keyof TrackMotionTokens, string>> = {
  pulseMs: '--sw-t-pulse',
};

function required(get: (name: string) => string, name: string): string {
  const value = get(name).trim();
  if (!value) throw new Error(`The timeline track needs the design token ${name}.`);
  return value;
}

function pixels(get: (name: string) => string, name: string): number {
  const raw = required(get, name);
  const match = /^(-?\d+(?:\.\d+)?)px$/.exec(raw);
  if (!match) throw new Error(`The design token ${name} must be in px, not "${raw}".`);
  return Number(match[1]);
}

function milliseconds(get: (name: string) => string, name: string): number {
  const raw = required(get, name);
  const match = /^(\d+(?:\.\d+)?)(ms|s)$/.exec(raw);
  if (!match) throw new Error(`The design token ${name} must be in ms or s, not "${raw}".`);
  const value = Number(match[1]);
  return match[2] === 's' ? value * 1_000 : value;
}

function readAll<K extends string, V>(
  names: Readonly<Record<K, string>>,
  read: (name: string) => V,
): Record<K, V> {
  const out = {} as Record<K, V>;
  for (const key of Object.keys(names) as K[]) out[key] = read(names[key]);
  return out;
}

/** Reads every track token through `get` (for example a computed style's getPropertyValue). Throws on a missing one. */
export function readTrackTokens(get: (name: string) => string): TrackTokens {
  return {
    colours: readAll(TRACK_COLOUR_TOKENS, (n) => required(get, n)),
    sizes: readAll(TRACK_SIZE_TOKENS, (n) => pixels(get, n)),
    fonts: readAll(TRACK_FONT_TOKENS, (n) => required(get, n)),
    motion: readAll(TRACK_MOTION_TOKENS, (n) => milliseconds(get, n)),
  };
}
