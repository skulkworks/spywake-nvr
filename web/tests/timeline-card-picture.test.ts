import { describe, expect, it } from 'vitest';
import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import PreviewCard from '../src/ui/timeline/PreviewCard.svelte';
import { cardPicture, type CardPicture, type CardSize } from '../src/ui/timeline/card-place';
import { GALLERY } from '../src/ui/timeline/lab/gallery';

// What the preview card gives its `picture` snippet: the time of the frame the slot
// shows, or null whenever it shows anything else; whether the card is up; its size. PreviewCard is rendered here as
// the server renders it, with a snippet that records what it is given.

function renderCard(data: (typeof GALLERY)[number]['data'], props: { up?: boolean; size?: CardSize } = {}) {
  const calls: CardPicture[] = [];
  const picture = createRawSnippet((p: () => CardPicture) => ({
    render: () => {
      calls.push({ ...p() });
      return '<i class="probe"></i>';
    },
  }));
  const out = render(PreviewCard, { props: { data, picture, ...props } });
  return { calls, body: out.body };
}

describe('the picture snippet', () => {
  it('is given the frame time on footage, and null for every other picture, never 0', () => {
    let frames = 0;
    let others = 0;
    for (const g of GALLERY) {
      const { calls, body } = renderCard(g.data);
      expect(calls, g.id).toHaveLength(1);
      const want = g.data.picture.kind === 'frame' ? g.data.picture.frameTimeUs : null;
      expect(calls[0], g.id).toEqual({ frameTimeUs: want, up: true, size: 'normal', ...(['event', 'cluster'].includes(g.data.state) ? { icon: true } : {}) });
      expect(calls[0].frameTimeUs, g.id).not.toBe(0);
      // The snippet's element is always there, whatever the slot shows.
      expect(body, g.id).toContain('class="probe"');
      if (want === null) others += 1;
      else frames += 1;
    }
    expect(frames).toBeGreaterThan(0);
    expect(others).toBeGreaterThan(0);
  });

  it('is told when the card is down, and its size', () => {
    const recorded = GALLERY.find((g) => g.id === 'recorded')!.data;
    expect(renderCard(recorded, { up: false }).calls[0]).toEqual({ frameTimeUs: recorded.picture.kind === 'frame' ? recorded.picture.frameTimeUs : -1, up: false, size: 'normal' });
    expect(renderCard(recorded, { size: 'compact' }).calls[0].size).toBe('compact');
    const gap = GALLERY.find((g) => g.id === 'gap')!.data;
    expect(renderCard(gap, { up: false }).calls[0]).toEqual({ frameTimeUs: null, up: false, size: 'normal' });
  });

  it('works out the same from the model alone', () => {
    for (const g of GALLERY) {
      for (const up of [true, false]) {
        for (const size of ['normal', 'compact'] as const) {
          expect(cardPicture(g.data.picture, up, size)).toEqual({
            frameTimeUs: g.data.picture.kind === 'frame' ? g.data.picture.frameTimeUs : null,
            up,
            size,
          });
        }
      }
    }
  });

  it('shows the placeholder in the frame slot when there is no snippet', () => {
    const recorded = GALLERY.find((g) => g.id === 'recorded')!.data;
    const body = render(PreviewCard, { props: { data: recorded } }).body;
    expect(body).toMatch(/<div class="frame[^"]*">(<!--[^>]*-->)*<svg class="placeholder/);
  });
});
