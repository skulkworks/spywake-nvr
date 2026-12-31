// Camera states in the web client: the camera list's groups and number
// keys, the all-cameras timeline's rows, and the camera page's states with what its address keeps.
import { describe, expect, it } from 'vitest';
import type { CameraState } from '../src/lib/sw/api';
import { cameraForListKey, cameraLists, listNumberKey, listOrder } from '../src/ui/camera-list';
import {
  addressOnDisable, addressOnRemove, disabledPageText, eventLinkMissing, eventPart, followCamera, snapshotFailure, snapshotRetryMs, largeSnapshotWidth, pictureBoxWidth, renditionRetryAfter, renditionRetryMs, mayPlayBack, PAGE_START, type PageFollow,
} from '../src/ui/camera-page';
import type { CatalogCamera } from '../src/ui/cameras';
import { neighbour } from '../src/ui/camera-switcher';
import { parseRoute } from '../src/ui/router';
import { DISABLED_DIVIDER, HIDDEN_DIVIDER, overviewRows, overviewWithoutTiles, sameOverviewRows } from '../src/ui/timeline/overview-rows';

const cam = (id: string, state: CameraState = 'active', name = id.toUpperCase()): CatalogCamera => ({ id, name, enabled: state !== 'disabled', state });

describe('the camera list', () => {
  const cameras = [cam('a'), cam('h1', 'hidden'), cam('b'), cam('d', 'disabled'), cam('c'), cam('h2', 'hidden')];

  it('puts the grid’s cameras first in the grid’s order, then the Hidden ones in the catalog’s order, and the Disabled ones apart', () => {
    expect(cameraLists(cameras, ['c', 'a', 'b'])).toEqual({ grid: ['c', 'a', 'b'], hidden: ['h1', 'h2'], disabled: ['d'] });
    expect(listOrder(cameraLists(cameras, ['c', 'a', 'b']))).toEqual(['c', 'a', 'b', 'h1', 'h2']);
  });

  it('takes the grid’s order only for Active cameras, and adds an Active camera it lacks after the others', () => {
    // The order names a Hidden camera, a Disabled one and one no longer there, and lacks b.
    expect(cameraLists(cameras, ['h1', 'c', 'gone', 'd', 'a']).grid).toEqual(['c', 'a', 'b']);
  });

  it('gives number keys to the grid’s first ten only, never to a Hidden camera', () => {
    const many = [...Array.from({ length: 11 }, (_, i) => cam(`g${i}`)), cam('h', 'hidden')];
    const lists = cameraLists(many, []);
    expect(lists.grid.map((id) => listNumberKey(lists, id))).toEqual(['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', null]);
    expect(listNumberKey(lists, 'h')).toBeNull();
    expect(cameraForListKey('1', lists)).toBe('g0');
    expect(cameraForListKey('0', lists)).toBe('g9');
    expect(cameraForListKey('x', lists)).toBeNull();
    // Only Hidden cameras: no key opens anything.
    const none = cameraLists([cam('h', 'hidden')], []);
    expect(['1', '0'].map((key) => cameraForListKey(key, none))).toEqual([null, null]);
  });

  it('swipes through the list’s order, Hidden cameras included, going round', () => {
    const order = listOrder(cameraLists(cameras, ['a', 'b', 'c']));
    expect(neighbour(order, 'c', 1)).toBe('h1');
    expect(neighbour(order, 'h2', 1)).toBe('a');
    expect(neighbour(order, 'a', -1)).toBe('h2');
    expect(neighbour(order, 'd', 1)).toBeNull();
  });
});

describe('the all-cameras timeline’s rows', () => {
  const cameras = [cam('a'), cam('h', 'hidden'), cam('b'), cam('d', 'disabled'), cam('e', 'disabled')];
  const lists = cameraLists(cameras, ['b', 'a']);
  const rows = (over: { admin?: boolean; grants?: { camera_id: string; playback: boolean }[]; offline?: (id: string) => boolean; lists?: typeof lists } = {}) =>
    overviewRows({ lists: over.lists ?? lists, cameras, admin: over.admin ?? true, grants: over.grants ?? [], offline: over.offline ?? (() => false) });

  it('follows the list: the grid’s cameras, a divider and the Hidden ones, a divider and the Disabled ones', () => {
    expect(rows().map((row) => [row.id, row.kind])).toEqual([
      ['b', 'camera'], ['a', 'camera'],
      [`divider:${HIDDEN_DIVIDER}`, 'divider'], ['h', 'camera'],
      [`divider:${DISABLED_DIVIDER}`, 'divider'], ['d', 'disabled'], ['e', 'disabled'],
    ]);
    expect(rows().find((row) => row.kind === 'divider')?.name).toBe('Hidden from the grid');
  });

  it('gives a Disabled camera a row only with playback, and a group no divider when it has no rows', () => {
    const viewer = rows({ admin: false, grants: [{ camera_id: 'a', playback: true }, { camera_id: 'd', playback: true }, { camera_id: 'e', playback: false }] });
    expect(viewer.map((row) => [row.id, row.playback])).toEqual([
      ['b', false], ['a', true], [`divider:${HIDDEN_DIVIDER}`, false], ['h', false], [`divider:${DISABLED_DIVIDER}`, false], ['d', true],
    ]);
    const noDisabled = rows({ admin: false, grants: [] });
    expect(noDisabled.some((row) => row.id === `divider:${DISABLED_DIVIDER}`)).toBe(false);
    const noHidden = overviewRows({ lists: cameraLists([cam('a')], []), cameras: [cam('a')], admin: true, grants: [], offline: () => false });
    expect(noHidden.map((row) => row.id)).toEqual(['a']);
  });

  it('marks offline only a camera that records, never a Disabled one', () => {
    const offline = rows({ offline: () => true });
    expect(offline.filter((row) => row.offline).map((row) => row.id)).toEqual(['b', 'a', 'h']);
  });

  it('recomputes from the catalog: a camera made Hidden moves under the divider, a removed one goes', () => {
    const before = rows();
    const hiddenNow = [cam('a', 'hidden'), cam('h', 'hidden'), cam('b'), cam('d', 'disabled'), cam('e', 'disabled')];
    const after = overviewRows({ lists: cameraLists(hiddenNow, ['b', 'a']), cameras: hiddenNow, admin: true, grants: [], offline: () => false });
    expect(after.map((row) => row.id)).toEqual(['b', `divider:${HIDDEN_DIVIDER}`, 'a', 'h', `divider:${DISABLED_DIVIDER}`, 'd', 'e']);
    expect(sameOverviewRows(before, after)).toBe(false);
    const removed = cameras.filter((camera) => camera.id !== 'h');
    expect(overviewRows({ lists: cameraLists(removed, ['b', 'a']), cameras: removed, admin: true, grants: [], offline: () => false }).map((row) => row.id))
      .toEqual(['b', 'a', `divider:${DISABLED_DIVIDER}`, 'd', 'e']);
    expect(sameOverviewRows(before, rows())).toBe(true);
  });

  it('opens from a grid with no tiles when a Hidden or Disabled camera can be played back', () => {
    const onlyHidden = [cam('h', 'hidden')];
    const hiddenRows = overviewRows({ lists: cameraLists(onlyHidden, []), cameras: onlyHidden, admin: true, grants: [], offline: () => false });
    expect(overviewWithoutTiles(hiddenRows)).toBe(true);
    const onlyDisabled = [cam('d', 'disabled')];
    const disabledRows = overviewRows({ lists: cameraLists(onlyDisabled, []), cameras: onlyDisabled, admin: true, grants: [], offline: () => false });
    expect(overviewWithoutTiles(disabledRows)).toBe(true);
    // A live-only viewer of the Hidden camera has nothing to see in it.
    const liveOnly = overviewRows({ lists: cameraLists(onlyHidden, []), cameras: onlyHidden, admin: false, grants: [{ camera_id: 'h', playback: false }], offline: () => false });
    expect(overviewWithoutTiles(liveOnly)).toBe(false);
  });
});

describe('the camera page as the catalog changes', () => {
  const step = (page: PageFollow, camera: { name: string; state: CameraState } | undefined, loaded = true) => followCamera(page, loaded, camera);

  it('waits for the catalog, then shows the view for an Active or Hidden camera', () => {
    expect(step(PAGE_START, undefined, false)).toEqual({ page: PAGE_START, change: 'none' });
    expect(step(PAGE_START, { name: 'Porch', state: 'hidden' })).toEqual({ page: { mode: 'view', name: 'Porch', viewed: true, changed: false }, change: 'none' });
  });

  it('a cold link to a Disabled camera says it is disabled; one to an unknown camera is the view’s own missing state', () => {
    expect(step(PAGE_START, { name: 'Shed', state: 'disabled' })).toEqual({ page: { mode: 'disabled', name: 'Shed', viewed: false, changed: false }, change: 'none' });
    expect(step(PAGE_START, undefined)).toEqual({ page: PAGE_START, change: 'none' });
  });

  it('disabled while open says it was disabled; active again makes the view again; removed says so for good', () => {
    const viewing = step(PAGE_START, { name: 'Porch', state: 'active' }).page;
    const disabled = step(viewing, { name: 'Porch', state: 'disabled' });
    expect(disabled).toEqual({ page: { mode: 'disabled', name: 'Porch', viewed: true, changed: true }, change: 'disabled' });
    // The same catalog again changes nothing.
    expect(step(disabled.page, { name: 'Porch', state: 'disabled' })).toEqual({ page: disabled.page, change: 'none' });
    const back = step(disabled.page, { name: 'Porch', state: 'active' });
    expect(back).toEqual({ page: { mode: 'view', name: 'Porch', viewed: true, changed: false }, change: 'enabled' });
    const removed = step(back.page, undefined);
    expect(removed.change).toBe('removed');
    expect(removed.page.mode).toBe('removed');
    expect(step(removed.page, { name: 'Porch', state: 'active' }).change).toBe('none');
    // Removed while the disabled page shows.
    expect(step(disabled.page, undefined).change).toBe('removed');
  });

  it('says what the disabled page offers by role and grant', () => {
    const text = (admin: boolean, playback: boolean, changed = false) => disabledPageText({ cameraId: 'cam-1', name: 'Shed', changed, admin, playback });
    expect(text(true, false)).toEqual({
      headline: 'Shed is disabled',
      detail: 'It isn’t recording. Its past events are in Events, without playback.',
      seeEvents: '/events?days=all&cams=cam-1',
      settings: '/settings/cameras',
    });
    expect(text(false, true, true)).toMatchObject({ headline: 'Shed was disabled', settings: null });
    expect(text(false, true).seeEvents).not.toBeNull();
    // A live-only viewer gets no button: the events browser would show them nothing of it.
    expect(text(false, false)).toMatchObject({ seeEvents: null, settings: null });
    expect(mayPlayBack({ role: 'viewer', grants: [{ camera_id: 'cam-1', playback: true }] }, 'cam-1')).toBe(true);
    expect(mayPlayBack({ role: 'viewer', grants: [{ camera_id: 'cam-1', playback: false }] }, 'cam-1')).toBe(false);
    expect(mayPlayBack({ role: 'admin', grants: [] }, 'cam-1')).toBe(true);
    expect(mayPlayBack(null, 'cam-1')).toBe(false);
  });

  it('writes the time on screen into the address on a disable, keeping a selected event; live writes nothing', () => {
    const paused = parseRoute('/camera/cam-1?ev=inc-1&pick=row');
    expect(addressOnDisable(paused, 'cam-1', 1_700_000_000_123_456)).toBe('/camera/cam-1?t=1700000000123456&ev=inc-1&pick=row');
    expect(addressOnDisable(parseRoute('/camera/cam-1'), 'cam-1', null)).toBeNull();
    expect(addressOnDisable(parseRoute('/camera/cam-1?t=5'), 'cam-1', 5)).toBeNull();
    expect(addressOnDisable(parseRoute('/camera/other'), 'cam-1', 5)).toBeNull();
  });

  it('drops the time and the event from the address on a removal', () => {
    expect(addressOnRemove(parseRoute('/camera/cam-1?t=5&ev=inc-1&pick=row&panel=1'), 'cam-1')).toBe('/camera/cam-1?panel=1');
    expect(addressOnRemove(parseRoute('/camera/cam-1'), 'cam-1')).toBeNull();
  });
});

describe('the event on the disabled page', () => {
  it('asks for the snapshot at the largest stored width', () => {
    expect(largeSnapshotWidth([320, 1920, 640], 0, 1, false)).toBe(1920);
    expect(largeSnapshotWidth([], 0, 1, false)).toBeNull();
  });

  // On a server with snapshots.main, the width its box needs in device pixels, at most 1920, which makes the
  // main-stream rendition; rows keep their small widths (thumbWidth).
  it.each([
    ['a 960 px box at 2x on a server with renditions', [320, 640], 960, 2, true, 1920],
    ['a 960 px box at 1x, rounded up to a step of 320', [320, 640], 960, 1, true, 960],
    ['a 700 px box at 1x', [320, 640], 700, 1, true, 960],
    ['a 1000 px box at 1x', [320, 640], 1000, 1, true, 1280],
    ['a box the snapshot’s own widths cover asks for one of them', [320, 640], 600, 1, true, 640],
    ['a small box at 1x', [320, 640], 300, 1, true, 320],
    ['a rendition already stored is asked for at its width', [320, 640, 1920], 960, 1, true, 1920],
    ['a rendition narrower than the box is still the largest there is', [320, 640, 1280], 960, 2, true, 1920],
    ['a server without renditions: the largest stored width', [320, 640], 960, 2, false, 640],
    ['no widths listed, no renditions: none', [], 960, 2, false, null],
    ['no widths listed, with renditions', [], 960, 2, true, 1920],
  ] as const)('%s', (_, widths, box, ratio, main, expected) => {
    expect(largeSnapshotWidth(widths, box, ratio, main)).toBe(expected);
  });

  it('asks for the largest stored width until the box has been laid out', () => {
    expect(largeSnapshotWidth([320, 640], 0, 2, true)).toBe(640);
    expect(largeSnapshotWidth([], 0, 2, true)).toBeNull();
  });

  it('draws the picture as wide as the page allows, at most 960 px and as tall as half the window at 16:9', () => {
    expect(pictureBoxWidth(1200, 1000)).toBe(889);
    expect(pictureBoxWidth(1200, 2000)).toBe(960);
    expect(pictureBoxWidth(500, 2000)).toBe(500);
    expect(pictureBoxWidth(0, 2000)).toBe(0);
  });

  it('asks again for a rendition being made a few times, further apart, then stops', () => {
    expect([0, 1, 2, 3, 4].map(renditionRetryMs)).toEqual([2_000, 4_000, 8_000, 16_000, null]);
  });

  it.each([
    [null, true], [429, true], [500, true], [502, true], [503, true], [504, true],
    [404, false], [400, false], [401, false], [403, false],
  ])('keeps asking again for a rendition after a failed ask with status %s: %s', (status, again) => {
    expect(renditionRetryAfter(status)).toBe(again);
  });

  it.each([
    ['no event in the address', 'idle', 'none', 'none'],
    ['the event still being looked up', 'loading', 'none', 'loading'],
    ['the event no longer kept', 'missing', 'none', 'gone'],
    ['found, with its snapshot drawn', 'found', 'drawn', 'picture'],
    ['found, its snapshot on its way', 'found', 'loading', 'loading'],
    ['found, with no snapshot kept', 'found', 'none', 'no-picture'],
    ['found, its snapshot answering 404', 'found', 'missing', 'no-picture'],
  ] as const)('%s', (_, lookup, snapshot, expected) => {
    expect(eventPart(lookup, snapshot)).toBe(expected);
  });
});

describe('a cold event link to a camera that is not there', () => {
  const removed: PageFollow = { mode: 'removed', name: 'Porch', viewed: true, changed: false };
  it('says the event isn’t available once the catalog shows the camera missing', () => {
    expect(eventLinkMissing({ loaded: true, inCatalog: false, page: PAGE_START, event: 'ev-1' })).toBe(true);
  });

  it('is the view’s own state without an event, before the catalog loads, and while the camera is there', () => {
    expect(eventLinkMissing({ loaded: true, inCatalog: false, page: PAGE_START, event: null })).toBe(false);
    expect(eventLinkMissing({ loaded: false, inCatalog: false, page: PAGE_START, event: 'ev-1' })).toBe(false);
    expect(eventLinkMissing({ loaded: true, inCatalog: true, page: PAGE_START, event: 'ev-1' })).toBe(false);
  });

  it('leaves a page that saw its camera go to say it was removed', () => {
    expect(eventLinkMissing({ loaded: true, inCatalog: false, page: removed, event: 'ev-1' })).toBe(false);
  });
});

describe('a snapshot the server cannot give now', () => {
  it('is "no picture kept" only on a 404, and not available now on anything else', () => {
    expect(snapshotFailure(404)).toBe('missing');
    expect(snapshotFailure(503)).toBe('unavailable');
    expect(snapshotFailure(500)).toBe('unavailable');
    expect(snapshotFailure(403)).toBe('unavailable');
    expect(snapshotFailure(null)).toBe('unavailable');
  });

  it('shows "Picture not available right now" while it is not available and while it is asked for again', () => {
    expect(eventPart('found', 'unavailable')).toBe('unavailable');
    expect(eventPart('found', 'retrying')).toBe('unavailable');
    expect(eventPart('found', 'missing')).toBe('no-picture');
    expect(eventPart('found', 'none')).toBe('no-picture');
    expect(eventPart('found', 'drawn')).toBe('picture');
  });

  it('is asked for again after 2 s, doubling, at most a minute', () => {
    expect([0, 1, 2, 3, 4, 5, 9].map(snapshotRetryMs)).toEqual([2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]);
  });
});
