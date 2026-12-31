import { describe, expect, it } from 'vitest';
import { BREAKPOINTS, layoutForSize, type LayoutName } from '../src/ui/layout';

describe('layout breakpoints', () => {
  it.each<[number, number, readonly LayoutName[]]>([
    [1440, 900, ['wide']],
    [1000, 700, ['wide']],
    [820, 1180, ['medium']],
    [650, 900, ['compact']],
    [390, 844, ['compact', 'tab-bar']],
    [844, 390, ['short', 'medium']],
  ])('layoutForSize(%i, %i) -> %j', (width, height, expected) => {
    const layout = layoutForSize(width, height);
    expect(layout.names).toEqual(expected);
    expect(layout.compact).toBe(expected.includes('compact'));
    expect(layout.tabBar).toBe(expected.includes('tab-bar'));
    expect(layout.short).toBe(expected.includes('short'));
    expect(layout.medium).toBe(expected.includes('medium'));
    expect(layout.wide).toBe(expected.includes('wide'));
  });

  it('handles exact breakpoint edges and orientation rules', () => {
    expect(BREAKPOINTS).toEqual({
      tabBarBelowWidth: 600,
      compactBelowWidth: 700,
      mediumMinWidth: 700,
      wideMinWidth: 1000,
      shortMaxHeight: 500,
    });

    // 599 vs 600 in portrait
    expect(layoutForSize(599, 800).names).toEqual(['compact', 'tab-bar']);
    expect(layoutForSize(600, 800).names).toEqual(['compact']);
    // 599 in landscape has no tab bar (portrait only), and is short when <= 500 high
    expect(layoutForSize(599, 400).names).toEqual(['compact', 'short']);
    // 699 vs 700
    expect(layoutForSize(699, 800).names).toEqual(['compact']);
    expect(layoutForSize(700, 800).names).toEqual(['medium']);
    // 999 vs 1000
    expect(layoutForSize(999, 700).names).toEqual(['medium']);
    expect(layoutForSize(1000, 700).names).toEqual(['wide']);
    // 500 vs 501 height in landscape
    expect(layoutForSize(800, 500).names).toEqual(['short', 'medium']);
    expect(layoutForSize(800, 501).names).toEqual(['medium']);
    // Square is portrait per CSS Media Queries Level 4
    expect(layoutForSize(500, 500).portrait).toBe(true);
    expect(layoutForSize(500, 500).names).toEqual(['compact', 'tab-bar']);
    expect(layoutForSize(501, 500).landscape).toBe(true);
    expect(layoutForSize(501, 500).names).toEqual(['compact', 'short']);
  });
});
