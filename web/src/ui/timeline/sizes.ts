export type PointerKind = 'mouse' | 'touch';

/** Button hit-target tokens (fixed pair across pointer kinds). */
export const TIMELINE_BUTTON_TOKENS = {
  '--sw-hit-pointer': 32,
  '--sw-hit-touch': 44,
} as const;

/**
 * Track and hit-target pixel sizes.
 * Token properties keep the exact CSS custom property names in tokens.css.
 */
export interface TimelineSizes {
  readonly '--sw-track-head': number;
  readonly '--sw-track-well': number;
  readonly '--sw-track-labels': number;
  readonly '--sw-track-hit': number;
  readonly '--sw-mark-h': number;
  readonly '--sw-mark-min-w': number;
  readonly '--sw-event-hit': number;
  readonly '--sw-cluster-min-w': number;
  readonly smallestButton: number;
  readonly snapDistance: number;
  readonly dragStartSlop: number;
  readonly playheadKnob: number;
}

export const TIMELINE_SIZES: Readonly<Record<PointerKind, TimelineSizes>> = {
  mouse: {
    '--sw-track-head': 16,
    '--sw-track-well': 36,
    '--sw-track-labels': 20,
    '--sw-track-hit': 72,
    '--sw-mark-h': 24,
    '--sw-mark-min-w': 8,
    '--sw-event-hit': 28,
    '--sw-cluster-min-w': 24,
    smallestButton: TIMELINE_BUTTON_TOKENS['--sw-hit-pointer'],
    snapDistance: 10,
    dragStartSlop: 4,
    playheadKnob: 12,
  },
  touch: {
    '--sw-track-head': 16,
    '--sw-track-well': 52,
    '--sw-track-labels': 24,
    '--sw-track-hit': 92,
    '--sw-mark-h': 36,
    '--sw-mark-min-w': 10,
    '--sw-event-hit': 44,
    '--sw-cluster-min-w': 28,
    smallestButton: TIMELINE_BUTTON_TOKENS['--sw-hit-touch'],
    snapDistance: 16,
    dragStartSlop: 8,
    playheadKnob: 16,
  },
};

export function timelineSizes(pointer: PointerKind): TimelineSizes {
  return TIMELINE_SIZES[pointer];
}
