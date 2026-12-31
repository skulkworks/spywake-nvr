// What the grid, its bar and its tiles say. The apps' tests (GridWordsTests, GridWordsViewTests) read the same file.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { ComponentProps } from 'svelte';
import { render } from 'svelte/server';
import ArrangeBar from '../src/ui/ArrangeBar.svelte';
import { awaitsPictures, numberKeyFor } from '../src/ui/grid-screen';
import { overviewLabel, VISIBILITY, visibilityChanged, visibilityMenu } from '../src/ui/grid-tools';
import { codecLabel, formatLate, viewFigures } from '../src/ui/readout';
import GridTile from '../src/ui/GridTile.svelte';
import { tileEntries } from '../src/ui/tile-menu';
import { staleTileState, tooManyWindowsWords } from '../src/ui/link-status';
import { unplayableTile, unplayableWords } from '../src/ui/stream-note';
import { formatClock, waitingTile, type Tone } from '../src/ui/tile-state';

const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/grid-words.json', import.meta.url), 'utf8')) as {
  waiting: { age: number; fetched: boolean; words: string | null }[];
  cantPlay: string;
  away: { wentMinutesAgo: number; known: string };
  windows: Record<string, string>;
  recorded: Record<string, string>;
  arrange: Record<'picture' | 'kept' | 'fitAll' | 'fill' | 'whole' | 'larger' | 'order', string>;
  visibility: { button: string; menus: string[]; hidden: string; shown: string };
  tileMenu: { entries: string[] };
  tooltips: Record<string, string>;
  track: string;
  signedOut: string;
  numberKeys: (string | null)[];
  figures: { codecs: Record<string, string>; streams: Record<string, string>; late: { late: number; of: number; words: string }[] };
};
const source = (name: string) => readFileSync(new URL(`../src/ui/${name}.svelte`, import.meta.url), 'utf8');
const NOW = Date.UTC(2026, 11, 13, 11, 43, 20);

describe('a picture from before', () => {
  it.each(shared.waiting)('$age s old, fetched $fetched: $words', ({ age, fetched, words }) => {
    const state = waitingTile({ atMs: NOW - age * 1000, fetched }, NOW);
    expect(state).toMatchObject({ tone: 'live', chip: null, detail: words });
    expect(state.spoken).not.toMatch(/live/i);
    expect(state.changesAt).toBeGreaterThan(NOW);
  });
});

describe('the bar as the grid opens', () => {
  const tiles = [{ id: 'a', y: 0 }, { id: 'b', y: 0 }, { id: 'below', y: 900 }];
  const waits = (tones: Record<string, Tone | undefined>, pictured: string[], placed: typeof tiles | null = tiles) =>
    awaitsPictures(placed, 800, (id) => tones[id], new Set(pictured));

  it('waits for the live pictures of the cameras in view, and for nothing else', () => {
    expect(waits({}, [], null)).toBe(true);
    expect(waits({ a: 'live', b: 'live', below: 'live' }, ['a'])).toBe(true);
    expect(waits({ a: 'live', b: 'live', below: 'live' }, ['a', 'b'])).toBe(false);
    expect(waits({ a: 'live', b: 'bad' }, ['a'])).toBe(false);
    expect(waits({}, [], [])).toBe(false);
  });
});

it('a camera whose video can’t be played here isn’t called offline', () => {
  expect(unplayableTile(unplayableWords([{ stream: 'main', codec: 'hevc', width: 1, height: 1, cause: 'browser' }])).chip).toBe(shared.cantPlay);
});

it('a tile without a picture says since when the server has been away', () => {
  const linkDownAt = NOW - shared.away.wentMinutesAgo * 60_000;
  expect(staleTileState({ linkDownAt, lastPictureAt: null, now: NOW, timeZone: 'UTC' }).detail)
    .toBe(shared.away.known.replace('{clock}', formatClock(linkDownAt, NOW, 'UTC')));
});

it('a window too many says what to do', () => {
  for (const [limit, words] of Object.entries(shared.windows)) expect(tooManyWindowsWords(Number(limit))).toBe(words);
});

it('a tile’s menu has the entries both clients have, in their order', () => {
  const labels = tileEntries({ opens: true, picture: true, shares: true, admin: true, writable: true }).map(({ label }) => label.toLowerCase());
  expect(labels).toEqual(shared.tileMenu.entries);
});

describe('hiding a camera', () => {
  const lists = { shown: [{ id: 'a', name: 'Garden' }], hidden: [{ id: 'b', name: 'Shed' }], writable: true, set: () => {} };
  // It was one list with ticks, which didn't say what a tick was for.
  it('has a menu to hide and one to show again, and says that it holds for every device', () => {
    const opened: string[] = [], set: unknown[] = [];
    const top = visibilityMenu(lists, null, (part) => { opened.push(part); });
    expect(top.map(({ label }) => label)).toEqual(shared.visibility.menus);
    for (const entry of top) entry.run();
    expect(opened).toEqual(['hide', 'show']);
    for (const part of ['hide', 'show'] as const) for (const entry of visibilityMenu({ ...lists, set: (camera, visible) => { set.push([camera.id, visible]); } }, part, () => {})) entry.run();
    expect(set).toEqual([['a', false], ['b', true]]);
    expect(visibilityMenu({ ...lists, hidden: [] }, null, () => {}).map(({ id }) => id)).toEqual(['hide-cameras']);
    expect(VISIBILITY.button).toBe(shared.visibility.button);
    expect([visibilityChanged('Garden', false), visibilityChanged('Garden', true)]).toEqual([shared.visibility.hidden, shared.visibility.shown]);
  });
});

it('arranging says what it did in the same words', () => {
  const props = { choices: [], cols: 0, result: { text: '', warn: false }, pictures: 'fill' } as unknown as ComponentProps<typeof ArrangeBar>;
  expect(render(ArrangeBar, { props }).body).toContain(`>${shared.arrange.picture}</span>`);
  const grid = source('GridScreen');
  for (const words of [shared.arrange.kept, shared.arrange.fitAll]) expect(grid).toContain(`'${words}'`);
  for (const words of [shared.arrange.larger, shared.arrange.order]) expect(grid).toContain(`'${words.replace('Switched to 3 columns ', '')}'`);
  for (const words of [shared.arrange.fill, shared.arrange.whole]) expect(grid).toContain(`'${words.replace(' on this device', '')}'`);
});

it('a recorded tile without a picture says why in the same words', () => {
  for (const words of Object.values(shared.recorded)) expect(source('GridRecordedPicture')).toContain(`'${words}'`);
});

it('the tools’ tooltips name their keys, and the timeline’s button says what it does next', () => {
  expect([`${overviewLabel(false)} (T)`, `${overviewLabel(true)} (T)`]).toEqual([shared.tooltips.showTimeline, shared.tooltips.hideTimeline]);
  for (const name of ['performance', 'arrange', 'boxes']) expect(source('Frame'), name).toContain(shared.tooltips[name]);
  expect(source('AllCamerasTimeline')).toContain(`aria-label="${shared.track}"`);
  expect(source('AllCamerasTimeline')).toContain(`title="${shared.tooltips.day}"`);
});

it('a tile’s number key, and the sheet that says you were signed out, are as in the apps', () => {
  expect(shared.numberKeys.map((_, index) => numberKeyFor(index))).toEqual(shared.numberKeys);
  expect(source('SignedOutSheet')).toContain(`'${shared.signedOut}'}</h2>`);
});

describe('the performance figures', () => {
  it('are written so that two devices can be compared', () => {
    for (const { late, of, words } of shared.figures.late) expect(formatLate(of ? late / of : null)).toBe(words);
    for (const [codec, name] of Object.entries(shared.figures.codecs)) expect(codecLabel(codec as 'hevc')).toBe(name);
  });

  it('name the stream on a tile', () => {
    for (const profile of ['main', 'sub'] as const) {
      const readout = viewFigures({ sampledAtMs: 0, scoredDrawn: 0, unclocked: 0, late: 0, dropped: 0, receivedBytes: 0, codec: 'hevc', width: 3840, height: 2160, profile, reason: 'size' } as never,
        { fps: 20, mbps: 6, late: 0.02, dropped: 0 });
      const body = render(GridTile, { props: {
        camera: { id: 'a', name: 'Gate', enabled: true, state: 'active' }, box: { id: 'a', x: 0, y: 0, w: 400, h: 400, cs: 1, rs: 1 }, href: '/camera/a', archive: null, timeUs: null,
        playing: false, player: false, keepFrame: false, scrubbing: false, showRecordedStream: false, timeZone: 'UTC', streams: 'waiting', numberKey: null, state: null, stale: false,
        activity: null, pictures: null, minShown: 1, pictured: true, saved: null, savedOld: false, readout, frame: null, lit: false, arrange: null,
      } as never }).body;
      const words = body.slice(body.indexOf('readout-line'), body.indexOf('readout-flow')).replace(/<!--.*?-->|<[^>]*>/g, '');
      expect(words).toContain(`4K · ${shared.figures.streams[profile]} · H.265 · 20 fps`);
    }
  });
});
