import { describe, expect, it } from 'vitest';
import type { Health, StreamState } from '../src/lib/sw/api';
import { readFileSync } from 'node:fs';
import { areaPart, backAction, backTarget, cameraForNumberKey, fitPicture, GRID_AREA_PADDING, pictureInArea, placeInArea, screenAspect, screenState, streamLabel, type ScreenInput, keyAction, leaveOnce, type KeyInput, zoomHandHeld } from '../src/ui/camera-screen';
import { arrange, cameraForKey } from '../src/ui/grid-screen';
import type { SavedLayout } from '../src/ui/grid';
import type { CatalogCamera } from '../src/ui/cameras';
import type { CameraState } from '../src/lib/sw/api';
import { shownPart } from '../src/ui/tile-picture';
import { clampZoom, viewOf } from '../src/ui/picture-zoom';

const cam = (id: string, state: CameraState = 'active'): CatalogCamera => ({ id, name: id, enabled: state !== 'disabled', state });
import { parseLayout } from '../src/ui/grid';

describe('the whole picture fitted in the picture area', () => {
  const windows = [['wide', 1440, 900], ['tall', 390, 844], ['phone landscape', 844, 390], ['square', 500, 500], ['odd', 1013, 377]] as const;
  const pictures = [['4:3', 4 / 3], ['16:9', 16 / 9]] as const;
  const ratios = [1, 2, 3] as const;
  const cases = windows.flatMap(([name, w, h]) => pictures.flatMap(([picture, aspect]) => ratios.map((ratio) => [name, w, h, picture, aspect, ratio] as const)));

  it.each(cases)('%s window %i × %i, a %s picture, at ratio %i: whole, centred, on whole device pixels', (_, w, h, __, aspect, ratio) => {
    const box = fitPicture(w, h, aspect, ratio);
    const W = w * ratio, H = h * ratio;
    // Whole device pixels: the box starts and ends on one, and its device size is the CSS size times the ratio.
    for (const value of [box.left, box.top, box.width, box.height]) expect(Number.isInteger(Math.round(value * ratio * 1e6) / 1e6)).toBe(true);
    expect(box.device).toEqual({ width: Math.round(box.width * ratio), height: Math.round(box.height * ratio) });
    // Inside the area, touching two opposite sides: as large as the area allows, never cropped.
    expect(box.left).toBeGreaterThanOrEqual(0);
    expect(box.top).toBeGreaterThanOrEqual(0);
    expect(box.device.width).toBeLessThanOrEqual(W);
    expect(box.device.height).toBeLessThanOrEqual(H);
    expect(box.device.width === W || box.device.height === H).toBe(true);
    // Never stretched: the proportions are the picture's, to within one device pixel of rounding.
    if (box.device.width === W) expect(Math.abs(box.device.height - W / aspect)).toBeLessThanOrEqual(0.5);
    else expect(Math.abs(box.device.width - H * aspect)).toBeLessThanOrEqual(0.5);
    // Centred, to within one device pixel.
    expect(Math.abs(box.left * ratio * 2 + box.device.width - W)).toBeLessThanOrEqual(1);
    expect(Math.abs(box.top * ratio * 2 + box.device.height - H)).toBeLessThanOrEqual(1);
  });

  it.each([
    ['16:9 in 1440 × 900 at 1: bars above and below', 1440, 900, 16 / 9, 1, { left: 0, top: 45, width: 1440, height: 810, device: { width: 1440, height: 810 } }],
    ['16:9 in 390 × 844 at 3: a band across the middle', 390, 844, 16 / 9, 3, { left: 0, top: 312.3333333333333, width: 390, height: 219.33333333333334, device: { width: 1170, height: 658 } }],
    ['16:9 in 844 × 390 at 3: bars at the sides', 844, 390, 16 / 9, 3, { left: 75.33333333333333, top: 0, width: 693.3333333333334, height: 390, device: { width: 2080, height: 1170 } }],
    ['4:3 in 1440 × 900 at 2: bars at the sides', 1440, 900, 4 / 3, 2, { left: 120, top: 0, width: 1200, height: 900, device: { width: 2400, height: 1800 } }],
    ['4:3 in 500 × 500 at 1', 500, 500, 4 / 3, 1, { left: 0, top: 62, width: 500, height: 375, device: { width: 500, height: 375 } }],
  ] as const)('%s', (_, w, h, aspect, ratio, expected) => {
    expect(fitPicture(w, h, aspect, ratio)).toEqual(expected);
  });

  // The picture areas of the owner's two windows with the dock up: 2000 × 1101 and 1430 × 1988.
  it.each([
    ['a wide window', 2000, 848, 16 / 9, { left: 0, top: -138.5, width: 2000, height: 1125 }, { w: 1, h: 848 / 1125 }],
    ['a tall window: over half of the width is cut off', 1430, 1735, 16 / 9, { left: -827, top: 0, width: 3084, height: 1735 }, { w: 1430 / 3084, h: 1 }],
    ['a very wide area', 1400, 300, 16 / 9, { left: 0, top: -243.5, width: 1400, height: 788 }, { w: 1, h: 300 / 788 }],
    ['a 4:3 camera in a 16:9 area', 1600, 900, 4 / 3, { left: 0, top: -150, width: 1600, height: 1200 }, { w: 1, h: 0.75 }],
    ['a 9:16 camera in a 16:9 area', 1600, 900, 9 / 16, { left: 0, top: -972, width: 1600, height: 2844 }, { w: 1, h: 900 / 2844 }],
    ['an area with the picture’s proportions', 1600, 900, 16 / 9, { left: 0, top: 0, width: 1600, height: 900 }, { w: 1, h: 1 }],
  ] as const)('Fill covers %s, centred', (_, w, h, aspect, expected, part) => {
    const box = fitPicture(w, h, aspect, 1, 1);
    for (const side of ['left', 'top', 'width', 'height'] as const) expect(Math.abs(box[side] - expected[side]), side).toBeLessThanOrEqual(1);
    expect(box.device.width / box.device.height).toBeCloseTo(aspect, 2);
    // No black on any side, to the pixel.
    expect(Math.max(box.left, box.top)).toBeLessThanOrEqual(0);
    expect(box.left + box.width).toBeGreaterThanOrEqual(w);
    expect(box.top + box.height).toBeGreaterThanOrEqual(h);
    const shown = shownPart(box, w, h) ?? { x: 0, y: 0, w: 1, h: 1 };
    expect(shown.w).toBeCloseTo(part.w, 2);
    expect(shown.h).toBeCloseTo(part.h, 2);
    expect(shown.x + shown.w / 2).toBeCloseTo(0.5, 2);
    expect(shown.y + shown.h / 2).toBeCloseTo(0.5, 2);
  });

  it.each([
    ['16:9, wide', 2560, 1340, 16 / 9], ['9:16, wide', 2560, 1340, 9 / 16], ['16:9, tall', 1430, 1988, 16 / 9], ['32:9, tall', 1032, 1376, 32 / 9],
    ['9:16, wide, with half a CSS pixel', 2559.5, 1339.5, 9 / 16],
  ] as const)('the canvas is never larger than the area: %s', (_, w, h, aspect) => {
    for (const cover of [0, 0.3, 1]) {
      const box = fitPicture(w, h, aspect, 2, cover), { canvas, part } = pictureInArea(box, w, h, 2);
      expect(canvas.width).toBeLessThanOrEqual(w);
      expect(canvas.height).toBeLessThanOrEqual(h);
      if (cover === 1) expect([canvas.left, canvas.top, canvas.width, canvas.height]).toEqual([0, 0, w, h]);
      // On whole device pixels, and the part it holds is where the whole picture's box puts it, unstretched.
      for (const edge of [canvas.left, canvas.top, canvas.width, canvas.height]) expect((edge * 2) % 1).toBe(0);
      const { x, y, w: across, h: down } = part ?? { x: 0, y: 0, w: 1, h: 1 };
      expect(canvas.left - x * box.width).toBeCloseTo(box.left, 6);
      expect(canvas.top - y * box.height).toBeCloseTo(box.top, 6);
      expect(canvas.width / across).toBeCloseTo(box.width, 6);
      expect(canvas.height / down).toBeCloseTo(box.height, 6);
    }
  });

  it('tells the worker the canvas, the part and the whole picture’s size as one, with marks only for what Fill cuts off', () => {
    const goal = fitPicture(1000, 800, 16 / 9, 2, 1), inArea = pictureInArea(goal, 1000, 800, 2);
    const place = placeInArea(inArea, inArea.part, goal.device, 2);
    expect(place).toEqual({ size: { width: 2000, height: 1600, ratio: 2, css: { width: 1000, height: 800 } }, view: inArea.part, picture: goal.device, marks: true });
    // Unstretched: the canvas is the size its part of the whole picture has.
    expect(place.size.width / place.view!.w).toBeCloseTo(place.picture.width, 6);
    expect(place.size.height / place.view!.h).toBeCloseTo(place.picture.height, 6);
    const whole = fitPicture(1000, 800, 16 / 9, 2);
    expect(placeInArea(pictureInArea(whole, 1000, 800, 2), { x: 0, y: 0, w: 0.5, h: 0.5 }, whole.device, 2)).toMatchObject({ size: whole.device, marks: false });
    // Zoomed in within Fill, what is out of view is the zoom's doing.
    const part = inArea.part!;
    expect(placeInArea(inArea, { ...part, w: part.w / 2, h: part.h / 2 }, goal.device, 2).marks).toBe(false);
  });

  // On an upright phone a zoomed picture stayed in the area of the whole one, with free space above and below it.
  const zoomed = JSON.parse(readFileSync(new URL('../../shared-fixtures/zoomed-picture.json', import.meta.url), 'utf8')) as {
    whole: { name: string; area: [number, number]; picture: [number, number]; zoom: number; shown: [number, number, number, number] }[];
  };
  it.each(zoomed.whole)('a zoomed picture grows into the free area: $name', ({ area: [w, h], picture: [across, down], zoom: level, shown }) => {
    const box = fitPicture(w, h, across / down, 2), part = areaPart(box, w, h, 2);
    for (const at of [-9, 0.5, 9]) {
      const zoom = clampZoom({ level, x: at, y: at }, 16, part), { canvas, part: covered } = pictureInArea(box, w, h, 2, zoom.level);
      for (const [i, edge] of [canvas.left, canvas.top, canvas.width, canvas.height].entries()) expect(edge).toBeCloseTo(shown[i], 1);
      // The part drawn is as many times in as the level says, and never reaches past the picture.
      const view = viewOf(zoom, covered) ?? { x: 0, y: 0, w: 1, h: 1 };
      expect(view.w).toBeCloseTo(canvas.width / box.width / level, 6);
      expect(view.h).toBeCloseTo(canvas.height / box.height / level, 6);
      for (const [start, side] of [[view.x, view.w], [view.y, view.h]]) {
        expect(start).toBeGreaterThan(-0.002);
        expect(start + side).toBeLessThan(1.002);
      }
    }
  });

  it('Whole picture is what it was in the same windows, and a part of the way to Fill lies between them', () => {
    expect(fitPicture(2000, 848, 16 / 9, 1, 0)).toEqual(fitPicture(2000, 848, 16 / 9, 1));
    expect(fitPicture(2000, 848, 16 / 9, 1)).toMatchObject({ left: 246, top: 0, width: 1508, height: 848 });
    expect(shownPart(fitPicture(2000, 848, 16 / 9, 1), 2000, 848)).toBeNull();
    const between = fitPicture(2000, 848, 16 / 9, 1, 0.5).width;
    expect(between).toBeGreaterThan(1508);
    expect(between).toBeLessThan(2000);
  });

  it('draws nothing in an area with no size, and treats a missing ratio as 1', () => {
    const none = { left: 0, top: 0, width: 0, height: 0, device: { width: 0, height: 0 } };
    expect(fitPicture(0, 900, 16 / 9, 2)).toEqual(none);
    expect(fitPicture(1440, 0, 16 / 9, 2)).toEqual(none);
    expect(fitPicture(1440, 900, 0, 2)).toEqual(none);
    expect(fitPicture(1440, 900, 16 / 9, 0)).toEqual(fitPicture(1440, 900, 16 / 9, 1));
  });

  it.each([
    ['an infinite width', Infinity, 900, 16 / 9, 2],
    ['a width that is not a number', Number.NaN, 900, 16 / 9, 2],
    ['an infinite height', 1440, Infinity, 16 / 9, 2],
    ['an infinite proportion', 1440, 900, Infinity, 2],
    ['a proportion that is not a number', 1440, 900, Number.NaN, 2],
    ['an infinite device pixel ratio', 1440, 900, 16 / 9, Infinity],
    ['a device pixel ratio that is not a number', 1440, 900, 16 / 9, Number.NaN],
  ] as const)('fits nothing for %s', (_, w, h, aspect, ratio) => {
    expect(fitPicture(w, h, aspect, ratio)).toEqual({ left: 0, top: 0, width: 0, height: 0, device: { width: 0, height: 0 } });
  });

  it('takes the proportions from the main stream’s probe, else the picture on screen, else 16:9', () => {
    const probed = (width?: number, height?: number) => ({ streams: { main: { probe: { width, height } } } }) as unknown as Health;
    expect(screenAspect(probed(2560, 1920), { width: 640, height: 360 })).toBeCloseTo(4 / 3);
    expect(screenAspect(probed(), { width: 640, height: 480 })).toBeCloseTo(4 / 3);
    expect(screenAspect(undefined, null)).toBeCloseTo(16 / 9);
  });
});

describe('the stream chip', () => {
  it.each([
    [3840, 2160, '4K'], [4096, 2160, '4K'], [2160, 3840, '4K'], [3840, 1600, '4K'], [3200, 2160, '4K'],
    [2560, 1440, 'HD'], [2688, 1520, 'HD'], [1920, 1080, 'HD'], [1280, 720, 'HD'], [960, 720, 'HD'], [1080, 1920, 'HD'],
    [1024, 576, 'SD'], [704, 576, 'SD'], [640, 360, 'SD'], [640, 480, 'SD'],
    [0, 0, null], [1920, 0, null],
  ] as const)('%i × %i says %s', (width, height, expected) => {
    expect(streamLabel(width, height)).toBe(expected);
  });
});

describe('where back goes', () => {
  it.each([
    ['opened from the grid', 'grid', 'history-back'],
    ['opened from the events browser', 'events', 'history-back'],
    ['opened by a link or a typed address', null, 'replace-grid'],
    ['after another of the app’s pages', 'settings', 'replace-grid'],
    ['after another camera’s screen', 'camera', 'replace-grid'],
  ] as const)('%s', (_, previous, expected) => {
    expect(backAction(previous)).toBe(expected);
  });
});

describe('what the back control says', () => {
  it.each([
    ['opened from the events browser', 'events', 'Back to Events', '/events'],
    ['opened from the grid', 'grid', 'Back to the grid', '/'],
    ['opened by a link or a typed address', null, 'Back to the grid', '/'],
    ['after another of the app’s pages', 'settings', 'Back to the grid', '/'],
  ] as const)('%s', (_, previous, label, href) => {
    expect(backTarget(previous)).toEqual({ label, href });
  });
});

describe('which camera a number key opens from the camera screen', () => {
  const cameras = Array.from({ length: 12 }, (_, i) => cam(`c${i + 1}`));

  it.each([
    ['1', 'c1'], ['2', 'c2'], ['9', 'c9'], ['0', 'c10'], ['5', 'c5'],
  ] as const)('key %s opens %s in Fit all', (key, expected) => {
    expect(cameraForNumberKey(key, cameras, null, 1440, 900, 'c3')).toBe(expected);
  });

  it('does nothing for the camera already on screen, another key, or a key past the last camera', () => {
    expect(cameraForNumberKey('3', cameras, null, 1440, 900, 'c3')).toBeNull();
    expect(cameraForNumberKey('a', cameras, null, 1440, 900, 'c3')).toBeNull();
    expect(cameraForNumberKey('Escape', cameras, null, 1440, 900, 'c3')).toBeNull();
    expect(cameraForNumberKey('5', cameras.slice(0, 3), null, 1440, 900, 'c1')).toBeNull();
  });

  it('opens only the grid’s cameras: Hidden and Disabled ones get no number key', () => {
    const some = [cam('a'), cam('off', 'disabled'), cam('quiet', 'hidden'), cam('b')];
    expect(cameraForNumberKey('2', some, null, 1440, 900, 'a')).toBe('b');
    expect(cameraForNumberKey('3', some, null, 1440, 900, 'a')).toBeNull();
    // Even when the camera on screen is the Hidden one, 1 and 2 open the grid's first two.
    expect(cameraForNumberKey('1', some, null, 1440, 900, 'quiet')).toBe('a');
  });

  it('follows the saved layout’s order as the grid draws it in this window', () => {
    // A layout whose packing puts a later camera first: c is 2 × 2 and is drawn top left, before a and b.
    const saved = parseLayout(JSON.stringify({ v: 1, cols: 3, order: ['a', 'b', 'c', 'd'], spans: { c: [2, 2] } })) as SavedLayout;
    expect(saved).not.toBeNull();
    const ids = ['a', 'b', 'c', 'd'];
    expect(cameraForNumberKey('1', ids.map((id) => cam(id)), saved, 1440, 900, 'none')).toBe('c');
    expect(cameraForNumberKey('2', ids.map((id) => cam(id)), saved, 1440, 900, 'none')).toBe('a');
    for (const [w, h] of [[1440, 900], [390, 844]] as const) {
      const tiles = arrange(ids, saved, w - 2 * GRID_AREA_PADDING, h - 2 * GRID_AREA_PADDING).tiles;
      for (const key of ['1', '2', '3', '4']) {
        const expected = cameraForKey(key, tiles);
        expect(cameraForNumberKey(key, ids.map((id) => cam(id)), saved, w, h, 'none'), `${w} key ${key}`).toBe(expected);
      }
    }
  });

  it('follows the order the grid last drew in this page load, whatever the window or the saved layout say now', () => {
    const ids = ['a', 'b', 'c', 'd'];
    const saved = parseLayout(JSON.stringify({ v: 1, cols: 3, order: ['a', 'b', 'c', 'd'], spans: { c: [2, 2] } })) as SavedLayout;
    // As drawn: a grid one column narrower than this window would compute, so the order seen differs.
    const drawn = ['d', 'c', 'b', 'a'];
    const cams = ids.map((id) => cam(id));
    expect(['1', '2', '3', '4'].map((key) => cameraForNumberKey(key, cams, saved, 1440, 900, 'none', drawn))).toEqual(['d', 'c', 'b', 'a']);
    expect(cameraForNumberKey('2', cams, null, 390, 844, 'none', drawn)).toBe('c');
    // The camera on screen, a key past the last, and another key, as before.
    expect(cameraForNumberKey('1', cams, null, 1440, 900, 'd', drawn)).toBeNull();
    expect(cameraForNumberKey('5', cams, null, 1440, 900, 'none', drawn)).toBeNull();
    expect(cameraForNumberKey('x', cams, null, 1440, 900, 'none', drawn)).toBeNull();
  });

  it('without a grid drawn in this page load, or once the cameras have changed since, follows the computed order', () => {
    const cams = ['a', 'b', 'c'].map((id) => cam(id));
    const computed = ['1', '2', '3'].map((key) => cameraForNumberKey(key, cams, null, 1440, 900, 'none'));
    expect(computed).toEqual(['a', 'b', 'c']);
    expect(['1', '2', '3'].map((key) => cameraForNumberKey(key, cams, null, 1440, 900, 'none', null))).toEqual(computed);
    // A camera added, one removed, or one disabled since the grid drew: its order no longer says what a key opens.
    expect(cameraForNumberKey('1', cams, null, 1440, 900, 'none', ['b', 'a'])).toBe('a');
    expect(cameraForNumberKey('1', cams, null, 1440, 900, 'none', ['x', 'c', 'b', 'a'])).toBe('a');
    const disabled = [...cams.slice(0, 2), cam('c', 'disabled')];
    expect(cameraForNumberKey('1', disabled, null, 1440, 900, 'none', ['c', 'b', 'a'])).toBe('a');
  });
});

// 2026-12-13 11:43:20 UTC.
const NOW = Date.UTC(2026, 11, 13, 11, 43, 20);
const ago = (ms: number) => (NOW - ms) * 1000;
function health(main: StreamState, since: number, extra: { last?: number; sub?: StreamState } = {}): Health {
  const stream = (state: StreamState) => ({
    state, since_us: ago(since), reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' },
    ...(extra.last === undefined ? {} : { last_picture_us: ago(extra.last) }),
  });
  return { capabilities: [], streams: { main: stream(main), sub: stream(extra.sub ?? main) } } as unknown as Health;
}

describe('what the camera screen says', () => {
  const camera = { name: 'Front porch', enabled: true };
  const input = (change: Partial<ScreenInput>): ScreenInput => ({
    signedIn: true, catalogLoaded: true, camera, health: health('live', 60_000), now: NOW, timeZone: 'Europe/London', pictured: false, arriving: false, ...change,
  });
  it('offline over the dimmed picture: the age is of the picture this view drew, and the server’s last picture without one', () => {
    const offline = health('offline', 120_000, { last: 120_000 });
    const drawn = screenState(input({ health: offline, pictured: true, drawnAt: NOW - 300_000 }));
    expect([drawn.headline, drawn.detail, drawn.chip]).toEqual(['Offline · reconnecting', 'No picture since 11:38 (5m).', 'Offline']);
    expect(screenState(input({ health: offline, pictured: true })).detail).toBe('No picture since 11:41 (2m).');
  });

  const said = (change: Partial<ScreenInput>) => {
    const s = screenState(input(change));
    return [s.kind, s.tone, s.chip, s.headline, s.detail, s.note, s.dimmed, s.wantsStream];
  };

  it.each([
    ['the catalog still loading', { catalogLoaded: false }, ['loading', 'slow', 'Connecting', null, 'Connecting…', null, false, false]],
    ['an ID not in the catalog', { camera: undefined }, ['missing', 'off', '', 'This camera isn’t on this server', null, null, false, false]],
    ['before the first picture', {}, ['opening', 'slow', 'Connecting', 'Front porch', 'Connecting…', null, false, true]],
    ['before health has anything for it', { health: undefined }, ['opening', 'slow', 'Connecting', 'Front porch', 'Connecting…', null, false, false]],
    ['live pictures arriving', { pictured: true, arriving: true }, ['live', 'live', 'Live', null, null, null, false, true]],
    ['pictures stopped while health still says live', { pictured: true }, ['stopped', 'slow', 'Waiting', 'Waiting for pictures', 'Pictures stopped arriving from the server.', 'The last picture is shown dimmed.', true, true]],
    ['connecting', { health: health('connecting', 2_000) }, ['opening', 'slow', 'Connecting', 'Front porch', 'Connecting…', null, false, false]],
    ['still connecting', { health: health('connecting', 12_000) }, ['opening', 'slow', 'Connecting', 'Front porch', 'Still connecting…', null, false, false]],
    ['connecting again after pictures', { health: health('connecting', 2_000), pictured: true }, ['health', 'slow', 'Connecting', 'Connecting', 'Connecting…', 'The last picture is shown dimmed.', true, false]],
    ['stalled', { health: health('stalled', 8_000), pictured: true }, ['health', 'slow', 'Stalled 8s', 'Stalled', 'No new picture from the camera for 8s', 'The last picture is shown dimmed.', true, false]],
    ['stalled before any picture', { health: health('stalled', 8_000) }, ['health', 'slow', 'Stalled 8s', 'Stalled', 'No new picture from the camera for 8s', null, false, false]],
    ['stalled but pictures arriving again', { health: health('stalled', 8_000), pictured: true, arriving: true }, ['live', 'live', 'Live', null, null, null, false, false]],
    ['offline with a last picture', { health: health('offline', 600_000, { last: 720_000 }), pictured: true }, ['health', 'bad', 'Offline', 'Offline · reconnecting', 'No picture since 11:31 (12m).', 'The last picture is shown dimmed.', true, false]],
    ['offline from the start', { health: health('offline', 300_000) }, ['health', 'bad', 'Offline', 'Offline · reconnecting', 'Offline since 11:38 (5m).', null, false, false]],
    ['password rejected', { health: health('auth_failed', 60_000) }, ['health', 'bad', 'Offline', 'Offline', 'Camera password rejected', null, false, false]],
    ['refused', { health: health('refused', 60_000) }, ['health', 'bad', 'Offline', 'Offline', 'Camera refused the connection', null, false, false]],
    ['unsupported', { health: health('unsupported', 60_000) }, ['health', 'bad', 'Offline', 'Offline', 'Camera stream not supported', null, false, false]],
    // A Disabled camera's view is the disabled page (camera-page.ts); a stream saying disabled before the catalog does is a state with no words of its own.
    ['a stream disabled before the catalog says so', { health: health('disabled', 60_000) }, ['health', 'off', '', 'No state yet', null, null, false, false]],
    ['main offline, sub live', { health: health('offline', 60_000, { sub: 'live' }) }, ['opening', 'slow', 'Connecting', 'Front porch', 'Connecting…', null, false, true]],
    // The screen reads the live stream, as the view asks for it, whichever of the two is offline.
    ['main live, sub offline', { health: health('live', 60_000, { sub: 'offline' }) }, ['opening', 'slow', 'Connecting', 'Front porch', 'Connecting…', null, false, true]],
    ['main offline, sub live, pictures arriving', { health: health('offline', 60_000, { sub: 'live' }), pictured: true, arriving: true }, ['live', 'live', 'Live', null, null, null, false, true]],
    ['main live, sub offline, pictures arriving', { health: health('live', 60_000, { sub: 'offline' }), pictured: true, arriving: true }, ['live', 'live', 'Live', null, null, null, false, true]],
    // A window waiting for a slot says so, not that it is connecting; offline still says offline.
    ['waiting for a slot, before the first picture', { waitingForSlot: true }, ['opening', 'slow', 'Waiting', 'Front porch', 'Waiting for a slot', null, false, true]],
    ['waiting for a slot while the server connects', { waitingForSlot: true, health: health('connecting', 2_000) }, ['opening', 'slow', 'Waiting', 'Front porch', 'Waiting for a slot', null, false, false]],
    ['waiting for a slot after pictures stopped', { waitingForSlot: true, pictured: true }, ['stopped', 'slow', 'Waiting', 'Waiting for a slot', null, 'The last picture is shown dimmed.', true, true]],
    ['waiting for a slot, offline', { waitingForSlot: true, health: health('offline', 300_000) }, ['health', 'bad', 'Offline', 'Offline · reconnecting', 'Offline since 11:38 (5m).', null, false, false]],
    // Behind the signed-out sheet health is gone with the session: the name, and nothing pulsing or connecting.
    ['signed out, behind the sheet', { signedIn: false, health: undefined }, ['signed-out', 'off', '', 'Front porch', null, null, false, false]],
    ['signed out, with health still drawn', { signedIn: false }, ['signed-out', 'off', '', 'Front porch', null, null, false, false]],
    ['signed out with the last picture', { signedIn: false, health: undefined, pictured: true }, ['signed-out', 'off', '', 'Front porch', null, null, false, false]],
    ['signed out before the catalog', { signedIn: false, catalogLoaded: false, camera: undefined }, ['signed-out', 'off', '', null, null, null, false, false]],
    // Health saying offline is said at once, over the dimmed picture, while pictures still count as arriving.
    ['offline while pictures still count as arriving', { health: health('offline', 1_000, { last: 2_000 }), pictured: true, arriving: true }, ['health', 'bad', 'Offline', 'Offline · reconnecting', 'No picture since 11:43 (2s).', 'The last picture is shown dimmed.', true, false]],
    ['refused while pictures still count as arriving', { health: health('refused', 1_000), pictured: true, arriving: true }, ['health', 'bad', 'Offline', 'Offline', 'Camera refused the connection', 'The last picture is shown dimmed.', true, false]],
    // Neither stream plays in this browser: a plain failure, not a wait for a first picture.
    ['neither stream plays here', { unplayable: { chip: 'Can’t play', headline: 'This browser can’t play either of this camera’s streams', detail: 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: HEVC 640×360, a codec this browser doesn’t play.' } }, ['unplayable', 'bad', 'Can’t play', 'This browser can’t play either of this camera’s streams', 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: HEVC 640×360, a codec this browser doesn’t play.', null, false, true]],
    // Main offline and sub not playable here is that failure, not "Connecting…" from sub's live health.
    ['main offline, sub not playable here', { health: health('offline', 60_000, { sub: 'live' }), unplayable: { chip: 'Can’t play', headline: 'The main stream is offline, and this browser can’t play the sub stream', detail: 'Main stream: AVC 3840×2160, offline. Sub stream: HEVC 640×360, a codec this browser doesn’t play.' } }, ['unplayable', 'bad', 'Can’t play', 'The main stream is offline, and this browser can’t play the sub stream', 'Main stream: AVC 3840×2160, offline. Sub stream: HEVC 640×360, a codec this browser doesn’t play.', null, false, true]],
    ['neither stream plays here, after pictures stopped', { unplayable: { chip: 'Can’t play', headline: 'This browser can’t play either of this camera’s streams', detail: 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: HEVC 640×360, a codec this browser doesn’t play.' }, pictured: true }, ['unplayable', 'bad', 'Can’t play', 'This browser can’t play either of this camera’s streams', 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: HEVC 640×360, a codec this browser doesn’t play.', 'The last picture is shown dimmed.', true, true]],
    ['neither stream plays here, with health saying offline', { unplayable: { chip: 'Can’t play', headline: 'This browser can’t play either of this camera’s streams', detail: 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: HEVC 640×360, a codec this browser doesn’t play.' }, health: health('offline', 300_000) }, ['health', 'bad', 'Offline', 'Offline · reconnecting', 'Offline since 11:38 (5m).', null, false, false]],
    // A stream state this build does not know: its own words, no pulse, no stream asked for.
    ['a state this build does not know', { health: health('sleeping' as StreamState, 60_000) }, ['health', 'off', '', 'No state yet', null, null, false, false]],
    ['a state this build does not know, after pictures', { health: health('sleeping' as StreamState, 60_000), pictured: true }, ['health', 'off', '', 'No state yet', null, 'The last picture is shown dimmed.', true, false]],
  ] as const)('%s', (_, change, expected) => {
    expect(said(change as Partial<ScreenInput>)).toEqual(expected);
  });

  it.each([
    ['signed out', { signedIn: false, health: undefined }],
    ['a state this build does not know', { health: health('sleeping' as StreamState, 60_000) }],
    ['a stream disabled before the catalog says so', { health: health('disabled', 1_000) }],
  ] as const)('nothing pulses: %s', (_, change) => {
    expect(screenState(input(change as Partial<ScreenInput>)).pulse).toBe(false);
  });

  it('says when the words next change on their own', () => {
    expect(screenState(input({ health: health('connecting', 2_000) })).changesAt).toBe(NOW + 8_000);
    expect(screenState(input({ health: health('stalled', 8_000), pictured: true })).changesAt).toBe(NOW + 1_000);
    expect(screenState(input({ pictured: true, arriving: true })).changesAt).toBeNull();
  });
});

describe('what a key does on the camera screen', () => {
  const press = (over: Partial<KeyInput> = {}): KeyInput => ({ key: 'Escape', repeat: false, signedIn: true, inDialog: false, allowed: true, ...over });
  it.each([
    ['Esc goes back', press(), 'back'],
    ['a digit may open a camera', press({ key: '3' }), 'number'],
    ['0 may open the tenth', press({ key: '0' }), 'number'],
    ['any other key brings the overlay back', press({ key: 'Tab' }), 'activity'],
    ['a key the grid’s rule refuses (typing, a modifier) only brings the overlay back', press({ allowed: false }), 'activity'],
    ['signed out, Esc does nothing', press({ signedIn: false }), 'none'],
    ['signed out, a digit does nothing', press({ key: '1', signedIn: false }), 'none'],
    ['signed out, no key brings the overlay back', press({ key: 'Tab', signedIn: false }), 'none'],
    ['Esc held down does nothing after its first press', press({ repeat: true }), 'none'],
    ['a digit held down does nothing after its first press', press({ key: '2', repeat: true }), 'none'],
    ['any key held down does nothing after its first press', press({ key: 'a', repeat: true }), 'none'],
    ['Esc in a dialog is the dialog’s', press({ inDialog: true }), 'none'],
    ['a digit in a dialog is the dialog’s', press({ key: '1', inDialog: true }), 'none'],
    ['T brings the panel up', press({ key: 't' }), 'panel'],
    ['C opens the camera list', press({ key: 'c' }), 'cameras'],
    ['C with Caps Lock on is the same key', press({ key: 'C' }), 'cameras'],
    ['C held down does nothing after its first press', press({ key: 'c', repeat: true }), 'none'],
    ['C in a dialog (the list itself) is the dialog’s', press({ key: 'c', inDialog: true }), 'none'],
    ['C while typing or with a modifier only brings the overlay back', press({ key: 'c', allowed: false }), 'activity'],
    ['B turns boxes on or off', press({ key: 'b' }), 'boxes'],
    ['B with Caps Lock on is the same key', press({ key: 'B' }), 'boxes'],
    ['B held down does nothing after its first press', press({ key: 'b', repeat: true }), 'none'],
    ['B in a dialog (the Boxes menu) is the dialog’s', press({ key: 'b', inDialog: true }), 'none'],
    ['B while typing or with a modifier only brings the overlay back', press({ key: 'b', allowed: false }), 'activity'],
    ['T with Caps Lock on is the same key', press({ key: 'T' }), 'panel'],
    ['T with the panel up takes it down', press({ key: 't', panelUp: true }), 'panel'],
    ['Esc with the panel up takes the panel down first', press({ panelUp: true }), 'close-panel'],
    ['Esc with the panel down goes back', press({ panelUp: false }), 'back'],
    ['Esc while a zoom selection is dragged cancels it, before anything else', press({ selecting: true, zoomed: true, panelUp: true }), 'cancel-selection'],
    ['Esc on a zoomed picture resets the zoom before the panel goes down', press({ zoomed: true, panelUp: true }), 'reset-zoom'],
    ['Esc on a zoomed picture with the panel down resets the zoom before going back', press({ zoomed: true }), 'reset-zoom'],
    ['Esc while typing on a zoomed picture only brings the overlay back', press({ zoomed: true, allowed: false }), 'activity'],
    ['Esc on a zoomed picture in a dialog is the dialog’s', press({ zoomed: true, inDialog: true }), 'none'],
    ['a digit with the panel up may open a camera', press({ key: '4', panelUp: true }), 'number'],
    ['T while typing or with a modifier only brings the overlay back', press({ key: 't', allowed: false }), 'activity'],
    ['Esc while typing with the panel up only brings the overlay back', press({ allowed: false, panelUp: true }), 'activity'],
    ['T signed out does nothing', press({ key: 't', signedIn: false }), 'none'],
    ['T held down does nothing after its first press', press({ key: 't', repeat: true }), 'none'],
    ['T in a dialog is the dialog’s', press({ key: 't', inDialog: true }), 'none'],
    ['Space plays or pauses', press({ key: ' ' }), 'play'],
    ['Space on a button or link is the control’s', press({ key: ' ', onControl: true }), 'activity'],
    ['Space while typing or with a modifier only brings the overlay back', press({ key: ' ', allowed: false }), 'activity'],
    ['Space held down does nothing after its first press', press({ key: ' ', repeat: true }), 'none'],
    [', steps back', press({ key: ',' }), 'step-backward'],
    ['. steps forward', press({ key: '.' }), 'step-forward'],
    ['. while typing only brings the overlay back', press({ key: '.', allowed: false }), 'activity'],
    [', in a dialog is the dialog’s', press({ key: ',', inDialog: true }), 'none'],
    ['. signed out does nothing', press({ key: '.', signedIn: false }), 'none'],
    ['ArrowDown walks to the next older event when the list is shown', press({ key: 'ArrowDown', hasList: true }), 'event-older'],
    ['ArrowUp walks to the next newer event when the list is shown', press({ key: 'ArrowUp', hasList: true }), 'event-newer'],
    ['ArrowDown does nothing when no list is shown', press({ key: 'ArrowDown', hasList: false }), 'activity'],
    ['ArrowUp does nothing when no list is shown', press({ key: 'ArrowUp' }), 'activity'],
    ['ArrowDown yields to the zoom slider when focused', press({ key: 'ArrowDown', hasList: true, onSlider: true }), 'activity'],
    ['ArrowUp yields to the zoom slider when focused', press({ key: 'ArrowUp', hasList: true, onSlider: true }), 'activity'],
    ['ArrowDown while typing or with a modifier only brings the overlay back', press({ key: 'ArrowDown', hasList: true, allowed: false }), 'activity'],
    ['ArrowUp in a dialog is the dialog’s', press({ key: 'ArrowUp', hasList: true, inDialog: true }), 'none'],
    ['ArrowDown signed out does nothing', press({ key: 'ArrowDown', hasList: true, signedIn: false }), 'none'],
    ['ArrowDown held down does nothing after its first press', press({ key: 'ArrowDown', hasList: true, repeat: true }), 'none'],
    ['⌘↑ zooms the picture in', press({ key: 'ArrowUp', zoomHand: true, allowed: false }), 'zoom-in'],
    ['⌘↓ zooms the picture out', press({ key: 'ArrowDown', zoomHand: true, allowed: false }), 'zoom-out'],
    ['⌘↑ zooms in with the events list shown, rather than walking it', press({ key: 'ArrowUp', zoomHand: true, allowed: false, hasList: true }), 'zoom-in'],
    ['⌘↑ held down keeps zooming in', press({ key: 'ArrowUp', zoomHand: true, allowed: false, repeat: true }), 'zoom-in'],
    ['⌘↓ held down keeps zooming out', press({ key: 'ArrowDown', zoomHand: true, allowed: false, repeat: true }), 'zoom-out'],
    ['⌘↑ while typing is the text field’s', press({ key: 'ArrowUp', zoomHand: true, allowed: false, typing: true }), 'activity'],
    ['⌘↓ held down while typing does nothing after its first press', press({ key: 'ArrowDown', zoomHand: true, allowed: false, typing: true, repeat: true }), 'none'],
    ['⌘↑ on the zoom slider is the slider’s', press({ key: 'ArrowUp', zoomHand: true, allowed: false, onSlider: true, hasList: true }), 'activity'],
    ['⌘↓ in a dialog is the dialog’s', press({ key: 'ArrowDown', zoomHand: true, allowed: false, inDialog: true }), 'none'],
    ['⌘↑ signed out does nothing', press({ key: 'ArrowUp', zoomHand: true, allowed: false, signedIn: false }), 'none'],
    ['plain ↑ still walks the events list', press({ key: 'ArrowUp', hasList: true, zoomHand: false }), 'event-newer'],
    ['⌘ with another key is not a zoom', press({ key: 't', zoomHand: true, allowed: false }), 'activity'],
  ] as const)('%s', (_, input, expected) => {
    expect(keyAction(input)).toBe(expected);
  });

  it('the zoom keys’ hand: ⌘ alone on a Mac, Ctrl alone elsewhere', () => {
    const keys = (over: Partial<Record<'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'isComposing' | 'defaultPrevented', boolean>>) =>
      ({ metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...over });
    expect(zoomHandHeld(keys({ metaKey: true }), true)).toBe(true);
    expect(zoomHandHeld(keys({ ctrlKey: true }), true)).toBe(false);
    expect(zoomHandHeld(keys({ metaKey: true, ctrlKey: true }), true)).toBe(false);
    expect(zoomHandHeld(keys({ ctrlKey: true }), false)).toBe(true);
    expect(zoomHandHeld(keys({ metaKey: true }), false)).toBe(false);
    for (const other of ['altKey', 'shiftKey', 'isComposing', 'defaultPrevented'] as const) {
      expect(zoomHandHeld(keys({ metaKey: true, [other]: true }), true), other).toBe(false);
      expect(zoomHandHeld(keys({ ctrlKey: true, [other]: true }), false), other).toBe(false);
    }
    expect(zoomHandHeld(keys({}), true)).toBe(false);
  });

  it('the screen leaves at most once, however often it is asked', () => {
    let left = 0;
    const leave = leaveOnce(() => { left++; });
    leave();
    leave();
    leave();
    expect(left).toBe(1);
  });
});
