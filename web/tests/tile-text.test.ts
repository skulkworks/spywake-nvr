import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { render } from 'svelte/server';
import GridTile from '../src/ui/GridTile.svelte';
import type { Rect } from '../src/lib/sw/box-paint';
import { cameraTextConfig } from '../src/lib/sw/text-overlay-format';
import { layoutText } from '../src/lib/sw/text-overlays';
import { BADGE_GAP, badgesEnd, everyLook, TILE_TEXT_MS, TileText, tileTextArea, underCorner, underText } from '../src/ui/tile-text';

// 29 December 2026: the name and time set for every camera showed on no grid tile of the web client.
const config = cameraTextConfig('Back-slider', undefined, null, 'UTC');
const NOON = Date.UTC(2026, 11, 29, 12) * 1000;

function fakeCanvas() {
  const said: string[] = [];
  const made = { sized: 0, cleared: 0 };
  const context = {
    save() {}, restore() {}, scale() {}, translate() {}, setTransform() {}, clearRect: () => { made.cleared++; }, fillText: (text: string) => said.push(text),
    measureText: (text: string) => ({ width: text.length * 7 }),
  };
  let width = 0;
  const canvas = { hidden: true, height: 0, style: {}, getContext: () => context,
    get width() { return width; }, set width(next) { width = next; made.sized++; } };
  return { said, made, canvas: canvas as unknown as HTMLCanvasElement };
}

describe('the camera’s text on a grid tile', () => {
  afterEach(() => vi.useRealTimers());

  it('has a canvas of its own on the tile, unless it is switched off on this device or the grid is being arranged', () => {
    const tile = (over: object) => render(GridTile, { props: {
      camera: { id: 'a', name: 'Back-slider' }, box: { id: 'a', x: 0, y: 0, w: 400, h: 225, cs: 1, rs: 1 }, href: '/camera/a', archive: null,
      timeUs: null, streams: 'waiting', numberKey: null, state: null, activity: null, pictures: null, minShown: 1, saved: null, readout: null,
      frame: null, arrange: null, text: config, ...over,
    } as never }).body;
    expect(tile({})).toContain('data-tile-text');
    expect(tile({ text: null })).not.toContain('data-tile-text');
    expect(tile({ arrange: { size: '1×1' } })).not.toContain('data-tile-text');
    const grid = readFileSync(new URL('../src/ui/GridScreen.svelte', import.meta.url), 'utf8');
    expect(grid).toContain('text={texts.get(camera.id) ?? null}');
  });

  // 29 December 2026: the text jumped down while the badge of what is going on showed.
  it('stays where it is when something goes on: the badge is under the text in its corner', () => {
    const name: Rect = [4, 4, 80, 16], time: Rect = [300, 4, 90, 16], second: Rect = [4, 24, 80, 16], foot: Rect = [4, 180, 80, 16];
    expect(underText([time, name])).toBe(20);
    expect(underText([second, name, foot])).toBe(40);
    expect(underText([time, foot])).toBe(0);
    // Under the performance figures the text is below the badge's row already.
    expect(underText([[4, 64, 80, 16]])).toBe(0);
    const { canvas } = fakeCanvas();
    const text = new TileText(canvas);
    text.draw(config, { pts: NOON }, [0, 0, 400, 199], 1);
    expect(text.under).toBeGreaterThan(12);
    text.draw(config, null, [0, 0, 400, 199], 1);
    expect(text.under).toBe(0);
    const tile = readFileSync(new URL('../src/ui/GridTile.svelte', import.meta.url), 'utf8');
    expect(tile).toContain('Math.max(readout ? marks + 8 : 0');
  });

  it('says the name and the time of the picture, drawn again only when they change', () => {
    const { said, canvas } = fakeCanvas();
    const text = new TileText(canvas);
    const area = tileTextArea({ left: 0, top: 0, width: 400, height: 225 }, 400, 225, 0);
    text.draw(config, { pts: NOON }, area, 2);
    expect(said).toEqual(['Back-slider', '12:00:00']);
    // The strip of the two at the top, not a second canvas as large as the tile.
    expect(canvas.hidden).toBe(false);
    expect(canvas.height).toBeLessThan(80);
    text.draw(config, { pts: NOON + 900_000 }, area, 2);
    expect(said).toHaveLength(2);
    text.draw(config, { pts: NOON + 1_000_000 }, area, 2);
    expect(said.slice(2)).toEqual(['Back-slider', '12:00:01']);
    // No picture, no text; the same on a tile too low for a line.
    text.draw(config, null, area, 2);
    expect(canvas.hidden).toBe(true);
    text.draw(config, { pts: NOON }, area, 2);
    expect(canvas.hidden).toBe(false);
    text.draw(config, { pts: NOON }, [0, 0, 400, 14], 2);
    expect(canvas.hidden).toBe(true);
  });

  // A name at the tile's foot pushed the camera's own text up.
  it('is all the text there is on a picture: no name at the tile’s foot, under the pointer or not', () => {
    const tile = readFileSync(new URL('../src/ui/GridTile.svelte', import.meta.url), 'utf8');
    expect(tile).toContain('{#if !written || stateWords || talker}');
    expect(tile).toContain('{#if !written}<span class="name">');
    expect(tile).not.toMatch(/:hover[^{]*\.foot/);
  });

  // Recorded playback on the grid did all of this for each picture of each tile, and a hidden tab went on with it.
  it('costs nothing for each picture: two looks a second on one timer, and the same canvas from one second to the next', () => {
    vi.useFakeTimers();
    const looks = [vi.fn(), vi.fn()];
    const stop = looks.map((look) => everyLook(look));
    vi.advanceTimersByTime(2 * TILE_TEXT_MS);
    expect(vi.getTimerCount()).toBe(1);
    expect(looks.map((look) => look.mock.calls.length)).toEqual([3, 3]);
    for (const end of stop) end();
    expect(vi.getTimerCount()).toBe(0);

    const { canvas, made } = fakeCanvas();
    const text = new TileText(canvas);
    for (let second = 0; second < 3; second++) text.draw(config, { pts: NOON + second * 1_000_000 }, [0, 0, 400, 199], 2);
    expect(made).toEqual({ sized: 1, cleared: 2 });

    // The tile asks for the picture on screen at a look. Nothing of it is followed, and no picture is told.
    const source = (name: string) => readFileSync(new URL(`../src/ui/${name}.svelte`, import.meta.url), 'utf8');
    expect(source('GridTile')).toMatch(/const look = \(\) => untrack\(/);
    expect(source('GridTile')).toContain('$effect(() => { if (pageVisible()) return everyLook(look); });');
    expect(source('GridRecordedPicture')).not.toMatch(/\$effect\(\(\) => \{[^}]*displayed\.frame/);
  });

  it('keeps to the picture and clear of what stands at the tile’s top and foot', () => {
    expect(tileTextArea({ left: 40, top: 0, width: 240, height: 180 }, 320, 180, 0)).toEqual([40, 0, 240, 180]);
    expect(tileTextArea({ left: -20, top: -10, width: 360, height: 200 }, 320, 180, 38)).toEqual([0, 38, 320, 180 - 38]);
    // A state in words is all there is at the foot.
    expect(tileTextArea({ left: 0, top: 0, width: 320, height: 180 }, 320, 180, 0, 40)).toEqual([0, 0, 320, 140]);
    expect(tileTextArea({ left: 0, top: 0, width: 80, height: 45 }, 80, 45, 45)[3]).toBe(0);
  });
});

// 30 December 2026: the zoom's label stood on the time in the picture's top right corner.
describe('the zoom label under the camera’s text', () => {
  it('goes under the lines in the top right corner, and only those', () => {
    const picture: [number, number, number, number] = [0, 100, 800, 450];
    const lines = (...rects: Rect[]) => rects.map((rect) => ({ rect, letters: [rect[1] + 5, rect[1] + 15] as const }));
    expect(underCorner(lines([640, 110, 150, 20], [700, 134, 90, 20]), picture)).toBe(149 + BADGE_GAP);
    expect(underCorner(lines([10, 110, 150, 20], [640, 520, 150, 20]), picture)).toBe(0);
    expect(underCorner([], picture)).toBe(0);
  });

  // On a paused, zoomed picture the time was pushed down against the badge below it.
  it('has the time in the middle between the badges above and below it, at each size', () => {
    const { badgeGap } = JSON.parse(readFileSync(new URL('../../shared-fixtures/zoomed-picture.json', import.meta.url), 'utf8')) as { badgeGap: number };
    // Under the title bar: 44 px of buttons from 52, whose badges are 30 px tall. A phone's text can put the state on a second line.
    for (const [height, lines, end] of [[44, false, 89], [82, true, 134]] as const) {
      const badges = badgesEnd(52, height, lines), picture: Rect = [0, 0, 1200, 900];
      expect(badges).toBe(end);
      const insets = { top: 52 + height + 8, right: 0, bottom: 0, left: 0, row: badges + BADGE_GAP };
      for (const style of [{ size_pct: 2 }, { size_pct: 3 }, { size_pct: 6 }, { background: 'box' as const }]) {
        const measure = (_: unknown, size: number) => ({ font: '', width: (text: string) => text.length * size * 0.6, letters: [size * 0.4, size * 0.33] as const });
        const layout = (margin_pct: number, over = insets) => layoutText({ ...config, rows: [{ enabled: true, template: '{time}', anchor: 'top_right', margin_pct }], style: { ...config.style, ...style } },
          { pts: NOON }, picture, measure, over);
        const [line] = layout(2);
        expect(line.letters[0] - badges).toBeCloseTo(badgeGap, 6);
        expect(underCorner([line], picture) - line.letters[1]).toBeCloseTo(badgeGap, 6);
        // One that is further from the picture's edge than that stays there, and without the row nothing changes.
        expect(layout(20)[0].rect[1]).toBeCloseTo(180, 6);
        expect(layout(2, { ...insets, top: 0, row: undefined as never })[0].rect[1]).toBeCloseTo(18, 6);
      }
    }
  });
});
