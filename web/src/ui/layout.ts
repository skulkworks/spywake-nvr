// Single source of truth for the design's viewport breakpoints.
// CSS media queries in Frame.svelte use these exact pixel numbers.

export const BREAKPOINTS = {
  /** Under 600 px in portrait: bottom tab bar instead of tabs in the top bar (CSS: width < 600px). */
  tabBarBelowWidth: 600,
  /** Under 700 px: compact phone layouts (CSS: width < 700px). */
  compactBelowWidth: 700,
  /** 700 px up to 999 px: medium (tablet) layouts. */
  mediumMinWidth: 700,
  /** 1000 px and wider: wide (desktop) layouts. */
  wideMinWidth: 1000,
  /** 500 px high or less in landscape: short phone-landscape layouts (CSS: height <= 500px). */
  shortMaxHeight: 500,
} as const;

export type LayoutName = 'compact' | 'tab-bar' | 'short' | 'medium' | 'wide';

export type Layout = {
  readonly compact: boolean;
  readonly tabBar: boolean;
  readonly short: boolean;
  readonly medium: boolean;
  readonly wide: boolean;
  readonly portrait: boolean;
  readonly landscape: boolean;
  readonly names: readonly LayoutName[];
};

/**
 * Compute active layout names for a window size in CSS pixels.
 * Matches CSS Media Queries Level 4 orientation: landscape is strictly `width > height`; portrait is `height >= width`.
 */
export function layoutForSize(width: number, height: number): Layout {
  const landscape = width > height;
  const portrait = !landscape;
  const compact = width < BREAKPOINTS.compactBelowWidth;
  const tabBar = width < BREAKPOINTS.tabBarBelowWidth && portrait;
  const short = height <= BREAKPOINTS.shortMaxHeight && landscape;
  const medium = width >= BREAKPOINTS.mediumMinWidth && width < BREAKPOINTS.wideMinWidth;
  const wide = width >= BREAKPOINTS.wideMinWidth;
  const names: LayoutName[] = [];
  if (compact) names.push('compact');
  if (tabBar) names.push('tab-bar');
  if (short) names.push('short');
  if (medium) names.push('medium');
  if (wide) names.push('wide');
  return { compact, tabBar, short, medium, wide, portrait, landscape, names };
}

/** Read the current layout from the browser window. */
export function currentLayout(): Layout {
  return layoutForSize(window.innerWidth, window.innerHeight);
}

/** Subscribe to window resize changes, invoking the listener only when the active layout names change. */
export function watchLayout(listener: (layout: Layout) => void): () => void {
  let lastKey = currentLayout().names.join(' ');
  const update = () => {
    const next = currentLayout();
    const key = next.names.join(' ');
    if (key !== lastKey) {
      lastKey = key;
      listener(next);
    }
  };
  window.addEventListener('resize', update);
  return () => {
    window.removeEventListener('resize', update);
  };
}
