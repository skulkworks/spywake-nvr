// Snapshot, Save and Send a link, in the timeline's row and in the bar over the picture: the same buttons in the same order, and one Save menu.
import { readFileSync } from 'node:fs';
import type { ComponentProps } from 'svelte';
import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { liveView } from '../src/ui/camera-dock';
import type { SaveOffer } from '../src/ui/camera-save';
import CameraDock from '../src/ui/CameraDock.svelte';
import { ICONS } from '../src/ui/grid-icons';
import { barParts, openClip, type BarPart } from '../src/ui/play-bar';
import PlayBar from '../src/ui/PlayBar.svelte';
import SaveMenu from '../src/ui/SaveMenu.svelte';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { saving } from './save-offer';

const nowUs = Date.UTC(2026, 11, 26, 15) * 1_000;
const view = liveView(nowUs, 3_600_000_000, 1_000);
const nothing = () => {};
const names = (html: string) => [...html.matchAll(/<button[^>]*aria-label="([^"]+)"/g)].map((match) => match[1]);

function row(offer: SaveOffer): string {
  const { body } = render(CameraDock, { props: {
    arrangement: 'wide', view, settled: view, live: false, nowUs, coverage: prepareCoverageHistory({ items: [], footage: null, nowUs, loadedDays: new Set(), timeZone: 'UTC' }), gestures: true, pointer: 'mouse',
    timeZone: 'UTC', edgeChip: null, note: null, speed: 4, canSnapshot: true, onsnapshot: nothing, saving: offer,
  } as Partial<ComponentProps<typeof CameraDock>> as ComponentProps<typeof CameraDock> });
  return body.slice(body.indexOf('data-dock-actions'));
}
function bar(parts: readonly BarPart[], offer: SaveOffer): string {
  return render(PlayBar, { props: {
    shown: true, parts, motion: 'none', touch: false, clip: openClip('e', { startUs: 0, endUs: 16_000_000 }, 0), ended: false, playheadUs: 0, playing: true, rate: 1, goLiveCount: 0,
    saving: offer, saveOpen: false, snapshotBusy: false, onsnapshot: nothing, onescape: () => false, onplay: nothing, ongolive: nothing, onscrub: nothing, onsettle: nothing,
  } }).body;
}

describe('Snapshot, Save and Send a link', () => {
  const offers = { recorded: true, timeline: false, playable: true, clip: true, snapshot: true, save: true };

  it('stand side by side in the timeline’s row and in the bar, Send a link only for who may send', () => {
    const sends = saving({ onsendlink: nothing });
    expect(names(row(sends)).slice(0, 3)).toEqual(['Snapshot', 'Save', 'Send a link']);
    expect(names(row(saving())).slice(0, 2)).toEqual(['Snapshot', 'Save']);
    expect(row(saving())).not.toContain('data-send-clip');
    expect(names(bar(barParts({ ...offers, link: true }), sends))).toEqual(['Pause', 'Snapshot', 'Save', 'Send a link', 'Go live']);
    expect(names(bar(barParts({ ...offers, recorded: false }), saving()))).toEqual(['Snapshot', 'Save']);
    expect(names(bar(['live'], saving()))).toEqual(['Go live']);
  });

  it('have the same icons in both, and are off in the bar when they are in the row', () => {
    for (const html of [row(saving({ onsendlink: nothing })), bar(barParts({ ...offers, link: true }), saving({ onsendlink: nothing }))]) {
      const at = [ICONS.snapshot, ICONS.save, ICONS.link].map((icon) => html.indexOf(icon));
      expect(at.every((place) => place > 0)).toBe(true);
      expect(at).toEqual([...at].sort((a, b) => a - b));
    }
    expect(bar(['snapshot', 'save'], saving({ canSnapshot: false, busy: true })).match(/<button[^>]*\sdisabled/g)).toHaveLength(2);
  });

  it('have one Save menu between them: the event before the lengths, the sound, then Send a link…', () => {
    const { body } = render(SaveMenu, { props: {
      saving: saving({ eventLabel: 'Event 11:44:05–11:44:47', sound: true, onsendlink: nothing }), off: false, open: true, within: undefined, onescape: () => false,
      button: createRawSnippet(() => ({ render: () => '<button></button>' })),
    } });
    const order = ['data-save-snapshot="own"', 'data-save-event', 'Save around 15:00:00', 'data-save-length="30000000"', 'With sound', 'Send a link…'].map((each) => body.indexOf(each));
    expect(order.every((place) => place > 0)).toBe(true);
    expect(order).toEqual([...order].sort((a, b) => a - b));
    for (const file of ['CameraDock', 'PlayBar']) {
      const source = readFileSync(new URL(`../src/ui/${file}.svelte`, import.meta.url), 'utf8');
      expect(source).toContain('<SaveMenu ');
      expect(source).not.toContain('data-save-length');
    }
  });
});
