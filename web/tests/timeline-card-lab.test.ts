import { describe, expect, it } from 'vitest';
import type { PreviewCardStateKind } from '../src/ui/timeline/card';
import {
  DEFAULT_LAB_SETTINGS,
  formatCardLabExtras,
  formatLabHashWith,
  parseCardLabExtras,
  parseLabExtras,
  parseLabHash,
} from '../src/ui/timeline/lab/cases';
import { GALLERY, LONGEST_HEADLINE } from '../src/ui/timeline/lab/gallery';

describe('the lab card switches', () => {
  it.each([
    { hash: '#timeline-lab', want: { compact: false, gallery: false } },
    { hash: '#timeline-lab?case=busy&card=compact', want: { compact: true, gallery: false } },
    { hash: '#timeline-lab?gallery=1', want: { compact: false, gallery: true } },
    { hash: '#timeline-lab?card=big&gallery=yes', want: { compact: false, gallery: false } },
    { hash: '#timeline-lab?key=7', want: { compact: false, gallery: false, keyBeforeS: 7 } },
    { hash: '#timeline-lab?key=0&card=compact', want: { compact: true, gallery: false } },
    { hash: '#timeline-lab?key=soon', want: { compact: false, gallery: false } },
    { hash: '#timeline-lab?picture=0', want: { compact: false, gallery: false, noPicture: true } },
  ])('reads $hash', ({ hash, want }) => {
    expect(parseCardLabExtras(hash)).toEqual(want);
  });

  it('writes them after the others, which still read the same', () => {
    const s = { ...DEFAULT_LAB_SETTINGS, caseId: 'midnight', model: 'moving' as const };
    const e = { gestures: true, tall: true, wide: false };
    for (const card of [{ compact: false, gallery: false }, { compact: true, gallery: false }, { compact: true, gallery: true }, { compact: false, gallery: false, keyBeforeS: 3 }, { compact: true, gallery: true, noPicture: true }]) {
      const hash = formatLabHashWith(s, e) + formatCardLabExtras(card);
      expect(parseCardLabExtras(hash)).toEqual(card);
      expect(parseLabHash(hash)).toEqual(s);
      expect(parseLabExtras(hash)).toEqual(e);
    }
  });
});

describe('the gallery', () => {
  const states: PreviewCardStateKind[] = ['recorded', 'sub-only', 'event', 'cluster', 'gap', 'no-footage', 'before-oldest', 'loading', 'live', 'future'];

  it('has every state the card can show', () => {
    expect([...new Set(GALLERY.map((g) => g.data.state))].sort()).toEqual([...states].sort());
  });

  it('has every kind of picture', () => {
    expect([...new Set(GALLERY.map((g) => g.data.picture.kind))].sort()).toEqual(['frame', 'loading', 'message']);
    expect(new Set(GALLERY.flatMap((g) => (g.data.picture.kind === 'message' ? [g.data.picture.text] : [])))).toEqual(
      new Set(['No recording', 'Not yet', 'Before the oldest recording', 'Nothing recorded']),
    );
  });

  it('has the worst cases: the longest headline, three icons, the other-day prefix, an empty detail, an empty icon slot', () => {
    const d = GALLERY.map((g) => g.data);
    expect(d.filter((c) => c.label === LONGEST_HEADLINE).length).toBeGreaterThanOrEqual(2);
    expect(d.some((c) => c.classIcons.length === 3)).toBe(true);
    expect(d.some((c) => c.classIcons.length === 0)).toBe(true);
    expect(d.some((c) => c.detail === '')).toBe(true);
    expect(d.filter((c) => /^(Yesterday|\w{3} \d+( \w{3})?) · /.test(c.detail)).length).toBeGreaterThanOrEqual(4);
    // Hovering, nothing says "let go"; dragging at the live edge and in the future it does.
    for (const g of GALLERY) {
      if (g.id.endsWith('-hover')) expect(g.data.detail).not.toMatch(/let go/i);
    }
    expect(GALLERY.find((g) => g.id === 'live')!.data.detail).toBe('Let go to go live');
    expect(GALLERY.find((g) => g.id === 'live-hover')!.data.detail).toBe('Click to go live');
  });

  it('has unique ids', () => {
    expect(new Set(GALLERY.map((g) => g.id)).size).toBe(GALLERY.length);
  });
});
