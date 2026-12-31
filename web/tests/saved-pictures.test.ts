import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { render } from 'svelte/server';
import type { PictureView } from '../src/lib/sw/decoder';
import GridTile from '../src/ui/GridTile.svelte';
import { isOld, mayBeSaved, OLD_AFTER_MS, SAVED_BYTES_MAX, SavedPictures, type SavedPicture } from '../src/ui/saved-pictures';
import { tileState, waitingTile } from '../src/ui/tile-state';

const NOW = 1_800_000_000_000;
beforeEach(() => { vi.useFakeTimers({ now: NOW }); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const saved = (atMs = NOW, view: PictureView | null = null, width = 960, height = 540) =>
  ({ bitmap: { width, height, close: vi.fn() } as unknown as ImageBitmap, view, atMs }) satisfies SavedPicture;
const freed = (picture: SavedPicture) => vi.mocked(picture.bitmap.close).mock.calls.length;

/** A server whose frames are answered when told. */
function server() {
  const asked: { url: string; init: RequestInit; answer: (status?: number, takenUs?: number) => Promise<void> }[] = [];
  const made: SavedPicture['bitmap'][] = [];
  vi.stubGlobal('createImageBitmap', async () => {
    const { bitmap } = saved(NOW, null, 640, 360);
    made.push(bitmap);
    return bitmap;
  });
  const pictures = new SavedPictures(((url: string, init: RequestInit) => new Promise<Response>((resolve, reject) => {
    init.signal!.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
    asked.push({ url, init, answer: async (status = 200, takenUs = NOW * 1000) => {
      resolve({ ok: status === 200, headers: new Headers({ 'x-frame-us': String(takenUs) }), blob: async () => new Blob() } as Response);
      await vi.advanceTimersByTimeAsync(0);
    } });
  })) as typeof fetch);
  pictures.allow(['a', 'b', 'c']);
  return { pictures, asked, made, shown: () => [...get(pictures).keys()] };
}

describe('the picture a tile keeps from earlier in this page', () => {
  it('is there at once, gives way to a newer one, and goes once its live picture is up', () => {
    const { pictures, shown } = server();
    const first = saved(), second = saved();
    pictures.put('a', first);
    expect(get(pictures).get('a')).toBe(first);
    pictures.put('a', second);
    expect(freed(first)).toBe(1);
    // The live picture that replaced the first says so late: the second is not its to drop.
    pictures.drop('a', first);
    expect(get(pictures).get('a')).toBe(second);
    pictures.drop('a', second);
    expect(shown()).toEqual([]);
    expect(freed(second)).toBe(1);
  });

  it('goes with its camera: disabled, hidden or no longer to be watched live, and none is taken for it after', () => {
    const { pictures, shown } = server();
    const a = saved(), b = saved(), late = saved();
    pictures.put('a', a);
    pictures.put('b', b);
    pictures.allow(['b']);
    pictures.put('a', late);
    expect(shown()).toEqual(['b']);
    expect([a, b, late].map(freed)).toEqual([1, 0, 1]);
  });

  it('goes with the session, and a frame then on its way is not taken', async () => {
    const { pictures, asked, shown } = server();
    const a = saved();
    pictures.put('a', a);
    void pictures.ask('b', null, 0);
    pictures.clear();
    expect(freed(a)).toBe(1);
    await asked[0].answer();
    expect(asked[0].init.signal!.aborted).toBe(true);
    expect(shown()).toEqual([]);
  });

  it('takes no more than 32 MB with the others: the oldest go first', () => {
    const { pictures, shown } = server();
    const ids = Array.from({ length: 17 }, (_, index) => `cam-${index}`);
    pictures.allow(ids);
    const all = ids.map(() => saved());
    ids.slice(0, 16).forEach((id, index) => pictures.put(id, all[index]));
    expect(shown()).toHaveLength(16);
    pictures.put(ids[16], all[16]);
    expect(shown()).toEqual(ids.slice(1));
    expect(all.map(freed)).toEqual([1, ...Array(16).fill(0)]);
    expect(shown().length * 960 * 540 * 4).toBeLessThanOrEqual(SAVED_BYTES_MAX);
  });
});

describe('the server’s recent frame', () => {
  it('is asked for by every tile without a picture at once, behind the live video, with its time on this device’s clock', async () => {
    const { pictures, asked } = server();
    for (const id of ['a', 'b', 'c']) void pictures.ask(id, null, 5_000);
    void pictures.ask('a', null, 5_000);
    void pictures.ask('stranger', null, 5_000);
    expect(asked.map(({ url }) => url.split('?')[0])).toEqual(['a', 'b', 'c'].map((id) => `/v0/cameras/${id}/frame`));
    expect(asked.map(({ init }) => (init as { priority?: string }).priority)).toEqual(['low', 'low', 'low']);
    await asked[1].answer(200, (NOW + 3_000) * 1000);
    expect(get(pictures).get('b')).toMatchObject({ view: null, atMs: NOW - 2_000 });
    await asked[0].answer(409);
    expect(get(pictures).has('a')).toBe(false);
  });

  it('is asked for only when the picture kept is old or lacks some of what the tile shows', () => {
    const { pictures, asked } = server();
    const part = { x: 0.1, y: 0, w: 0.8, h: 1 };
    pictures.put('a', saved(NOW - 1_000, part));
    void pictures.ask('a', part, 0);
    expect(asked).toHaveLength(0);
    void pictures.ask('a', null, 0);
    expect(asked).toHaveLength(1);
    pictures.put('b', saved(NOW - OLD_AFTER_MS - 1));
    void pictures.ask('b', null, 0);
    expect(asked).toHaveLength(2);
  });

  it('is given up when the live picture is there first', async () => {
    const { pictures, asked, made, shown } = server();
    void pictures.ask('a', null, 0);
    void pictures.ask('b', null, 0);
    pictures.stopAsking('a');
    expect(asked.map(({ init }) => init.signal!.aborted)).toEqual([true, false]);
    await asked[1].answer();
    expect(shown()).toEqual(['b']);
    // Decoded only after the live picture came.
    void pictures.ask('c', null, 0);
    const answered = asked[2].answer();
    pictures.stopAsking();
    await answered;
    expect(shown()).toEqual(['b']);
    expect(made.slice(1).map((bitmap) => vi.mocked(bitmap.close).mock.calls.length)).toEqual(made.slice(1).map(() => 1));
  });
});

describe('a tile with a saved picture', () => {
  const live = tileState({ health: { capabilities: [], streams: { main: { state: 'live', since_us: 0 }, sub: { state: 'live', since_us: 0 } } } as never, now: NOW, timeZone: 'UTC' });
  const tile = (over: object) => render(GridTile, { props: {
    camera: { id: 'a', name: 'Gate', enabled: true, state: 'active' }, box: { id: 'a', x: 0, y: 0, w: 400, h: 400, cs: 1, rs: 1 }, href: '/camera/a',
    archive: null, timeUs: null, playing: false, player: false, keepFrame: false, scrubbing: false, showRecordedStream: false, timeZone: 'UTC', streams: 'waiting',
    numberKey: null, state: live, stale: false, activity: null, pictures: {}, minShown: 1, pictured: false, saved: null, savedOld: false, readout: null,
    frame: null, lit: false, arrange: null, ...over,
  } as never }).body;
  const canvases = (body: string) => [...body.matchAll(/<canvas[^>]*>/g)].map(([tag]) => ({ names: /class="([^"]*)"/.exec(tag)![1].split(' ').filter((name) => name && !name.startsWith('svelte-')), style: /style="([^"]*)"/.exec(tag)![1] }));

  it('shows it where the live picture will be, whole or cropped, without the sheen, and calls it a still', () => {
    expect(tile({})).toMatch(/class="tile[^"]* waiting/);
    for (const minShown of [1, 0]) {
      const cropped = minShown === 0 ? { x: 0.21875, y: 0, w: 0.5625, h: 1 } : null;
      const body = tile({ minShown, saved: saved(NOW, cropped), state: waitingTile(saved(), NOW) });
      const [picture, over] = canvases(body);
      expect(over.names).toEqual(['saved']);
      expect(over.style).toBe(picture.style);
      expect(body).not.toMatch(/class="tile[^"]* waiting/);
      expect(body).toContain('aria-label="Gate, Still picture"');
    }
    // The frame, the whole picture, lies in a cropped tile as the whole picture does.
    const [, whole] = canvases(tile({ minShown: 0, saved: saved() }));
    expect(whole.style).toMatch(/width: 711\.1/);
  });

  it('dims it once it is old, and while the camera or the server is away', () => {
    expect([isOld(NOW - OLD_AFTER_MS, NOW), isOld(NOW - OLD_AFTER_MS - 1, NOW)]).toEqual([false, true]);
    const names = (over: object) => canvases(tile({ saved: saved(), ...over }))[1].names;
    expect(names({ savedOld: true })).toEqual(['saved', 'old']);
    expect(names({ stale: true })).toEqual(['saved', 'old']);
    expect(names({ state: { ...live, tone: 'bad' } })).toEqual(['saved', 'old']);
  });

  // 30 December 2026: the bar said "Live" and the tile nothing over a picture from before, which passed for live.
  it('says how old it is on a tile with the room, and a narrow one leaves that until live video keeps it waiting', () => {
    const state = waitingTile({ atMs: NOW - 27_000 }, NOW);
    const at = (w: number, over = {}) => tile({ box: { id: 'a', x: 0, y: 0, w, h: 225, cs: 1, rs: 1 }, saved: saved(NOW - 27_000), state, ...over });
    expect(at(240)).toMatch(/<span class="detail[^"]*">Last picture 27s ago/);
    expect(at(239)).not.toContain('<span class="detail');
    for (const w of [240, 160]) expect(at(w)).toContain('aria-label="Gate, Connecting. Last picture 27s ago"');
    expect(at(240)).not.toMatch(/class="tile[^"]* dim/);
  });

  it('says Live once the live picture is there', () => {
    expect(tile({ saved: saved(), pictured: true })).toContain('aria-label="Gate, Live"');
  });
});

it('is only for active cameras the person signed in may watch live, also right after another person signed in', () => {
  const cameras = [{ id: 'a', state: 'active' }, { id: 'b', state: 'active' }, { id: 'c', state: 'active' }, { id: 'off', state: 'disabled' }];
  const grants = [{ camera_id: 'a', live: true }, { camera_id: 'b', live: false }, { camera_id: 'off', live: true }];
  expect(mayBeSaved(cameras, { role: 'viewer', grants })).toEqual(['a']);
  expect(mayBeSaved(cameras, { role: 'admin', grants: [] })).toEqual(['a', 'b', 'c']);
  expect(mayBeSaved(cameras, null)).toEqual([]);
});
