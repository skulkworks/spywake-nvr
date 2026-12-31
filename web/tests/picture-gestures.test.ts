import { describe, expect, it } from 'vitest';
import { applePlatform, PictureGestures, pressModifiers, type GesturePointer } from '../src/ui/picture-gestures';
import { pictureAt, UNZOOMED, zoomToSelection, type Selection, type Zoom } from '../src/ui/picture-zoom';

const BOX = { left: 100, top: 50, width: 800, height: 450 };

function setup(start: Zoom = UNZOOMED, max = 16) {
  let zoom = start;
  const sets: Zoom[] = [];
  const selections: (Selection | null)[] = [];
  const moving: boolean[] = [];
  const gestures = new PictureGestures({
    box: () => BOX,
    zoom: () => zoom,
    max: () => max,
    set: (next) => { zoom = next; sets.push(next); },
    selection: (next) => selections.push(next),
    moving: (on) => moving.push(on),
  });
  return { gestures, sets, selections, moving, zoom: () => zoom };
}

const mouse = (x: number, y: number, extra: Partial<GesturePointer> = {}): GesturePointer =>
  ({ id: 1, x, y, kind: 'mouse', button: 0, modifier: false, ...extra });
const finger = (id: number, x: number, y: number): GesturePointer => ({ id, x, y, kind: 'touch', button: 0, modifier: false });
const close = (a: number, b: number) => expect(a).toBeCloseTo(b, 9);

describe('a picture Fill crops', () => {
  it('gives every gesture its limits: the wheel, a hand and a pinch reach the edge that was cut off', () => {
    // Half of the picture's height is in the area at 1×.
    let zoom: Zoom = { level: 2, x: 0.25, y: 0.25 };
    const gestures = new PictureGestures({
      box: () => BOX, zoom: () => zoom, max: () => 16, part: () => ({ w: 1, h: 0.5 }), set: (next) => { zoom = next; }, selection: () => {},
    });
    const top = () => pictureAt(zoom, { x: 0.5, y: 0.25 }).y;
    gestures.wheel({ x: 500, y: 275, dx: 0, dy: -5000, mode: 0, zoomKey: false, shift: false });
    close(top(), 0);
    zoom = { level: 2, x: 0.25, y: 0.25 };
    gestures.down(mouse(300, 200, { modifier: true }));
    gestures.up(mouse(300, 4000));
    close(top(), 0);
    zoom = { level: 2, x: 0.25, y: 0.25 };
    gestures.down(finger(1, 300, 200));
    gestures.down(finger(2, 500, 200));
    gestures.move(finger(1, 300, 4000));
    gestures.move(finger(2, 500, 4000));
    expect(top()).toBeGreaterThanOrEqual(-1e-9);
    expect(top()).toBeLessThan(0.01);
  });
});

describe('a drag with a mouse or pen', () => {
  it('draws a selection past 12 px and zooms to it on release, at the camera’s proportions', () => {
    const f = setup();
    expect(f.gestures.down(mouse(300, 200))).toBe(true);
    // Held still, or moved less than the threshold, the press is not a selection (Esc goes past it).
    expect(f.gestures.selecting).toBe(false);
    f.gestures.move(mouse(305, 205));
    expect(f.selections).toEqual([]);
    expect(f.gestures.selecting).toBe(false);
    f.gestures.move(mouse(500, 300));
    expect(f.gestures.selecting).toBe(true);
    expect(f.selections.at(-1)).toEqual({ left: 200, top: 150, width: 200, height: 100 });
    f.gestures.up(mouse(500, 300));
    expect(f.selections.at(-1)).toBeNull();
    expect(f.sets).toEqual([zoomToSelection(UNZOOMED, { x0: 0.25, y0: 150 / 450, x1: 0.5, y1: 250 / 450 }, 16)]);
    expect(f.gestures.selecting).toBe(false);
  });

  it('drops a press held still before the threshold on Esc: letting go then selects nothing', () => {
    const f = setup();
    f.gestures.down(mouse(300, 200));
    expect(f.gestures.selecting).toBe(false);
    expect(f.gestures.escape()).toBe(true);
    f.gestures.move(mouse(500, 300));
    f.gestures.up(mouse(500, 300));
    expect(f.selections).toEqual([]);
    expect(f.sets).toEqual([]);
  });

  it('with a pen does the same', () => {
    const f = setup();
    f.gestures.down(mouse(300, 200, { kind: 'pen' }));
    f.gestures.move(mouse(400, 260, { kind: 'pen' }));
    f.gestures.up(mouse(400, 260, { kind: 'pen' }));
    expect(f.sets).toHaveLength(1);
  });

  it('that stays within 12 px is left as a tap: nothing drawn, nothing zoomed', () => {
    const f = setup();
    f.gestures.down(mouse(300, 200));
    f.gestures.move(mouse(310, 200));
    f.gestures.up(mouse(310, 200));
    expect([f.sets, f.selections]).toEqual([[], []]);
  });

  it('that goes back under 12 px takes its selection away', () => {
    const f = setup();
    f.gestures.down(mouse(300, 200));
    f.gestures.move(mouse(400, 260));
    f.gestures.move(mouse(302, 201));
    expect(f.selections.at(-1)).toBeNull();
    f.gestures.up(mouse(302, 201));
    expect(f.sets).toEqual([]);
  });

  it('starts only on the picture, with the main button and no modifier', () => {
    const f = setup();
    expect(f.gestures.down(mouse(50, 200))).toBe(false);
    expect(f.gestures.down(mouse(300, 200, { button: 2 }))).toBe(false);
    expect(f.gestures.down(mouse(300, 200, { modifier: true }))).toBe(false);
  });

  it('is cancelled by Esc, and its release then does nothing', () => {
    const f = setup();
    expect(f.gestures.escape()).toBe(false);
    f.gestures.down(mouse(300, 200));
    f.gestures.move(mouse(500, 300));
    expect(f.gestures.escape()).toBe(true);
    expect(f.selections.at(-1)).toBeNull();
    expect(f.gestures.selecting).toBe(false);
    f.gestures.move(mouse(600, 350));
    f.gestures.up(mouse(600, 350));
    expect(f.sets).toEqual([]);
    expect(f.gestures.escape()).toBe(false);
  });

  it('on a zoomed picture selects inside what is shown', () => {
    const start = { level: 2, x: 0.5, y: 0.5 };
    const f = setup(start);
    f.gestures.down(mouse(100, 50));
    f.gestures.up(mouse(500, 275));
    // The box's top left quarter of a 2× zoom from 0.5, 0.5: the picture's part from 0.5, 0.5 at 4×.
    expect(f.zoom().level).toBeCloseTo(4, 9);
    close(f.zoom().x, 0.5);
    close(f.zoom().y, 0.5);
  });
});

describe('moving a zoomed picture with a mouse', () => {
  it('⌘ or Ctrl + drag moves it, and says so for the cursor', () => {
    const f = setup({ level: 4, x: 0.5, y: 0.5 });
    expect(f.gestures.down(mouse(300, 200, { modifier: true }))).toBe(true);
    expect(f.moving).toEqual([true]);
    f.gestures.move(mouse(380, 200, { modifier: true }));
    close(f.zoom().x, 0.5 - 80 / 800 / 4);
    f.gestures.up(mouse(380, 200, { modifier: true }));
    expect(f.moving).toEqual([true, false]);
  });

  it('⌘ + drag at 1× does nothing', () => {
    const f = setup();
    expect(f.gestures.down(mouse(300, 200, { modifier: true }))).toBe(false);
  });

  it('reads ⌘ on a Mac and Ctrl or ⌘ elsewhere; on a Mac Ctrl with the main button is a secondary click', () => {
    const press = (metaKey: boolean, ctrlKey: boolean, button = 0) => ({ metaKey, ctrlKey, button });
    expect(pressModifiers(press(true, false), true)).toEqual({ modifier: true, secondary: false });
    expect(pressModifiers(press(false, true), true)).toEqual({ modifier: false, secondary: true });
    expect(pressModifiers(press(false, true, 2), true)).toEqual({ modifier: false, secondary: false });
    expect(pressModifiers(press(false, true), false)).toEqual({ modifier: true, secondary: false });
    expect(pressModifiers(press(true, false), false)).toEqual({ modifier: true, secondary: false });
    expect(applePlatform({ platform: 'MacIntel' })).toBe(true);
    expect(applePlatform({ userAgentData: { platform: 'macOS' } })).toBe(true);
    expect(applePlatform({ platform: 'iPhone' })).toBe(true);
    expect(applePlatform({ platform: 'Win32' })).toBe(false);
    expect(applePlatform({ userAgentData: { platform: 'Linux' } })).toBe(false);
  });

  it('starts nothing from a secondary click, zoomed or not', () => {
    for (const start of [UNZOOMED, { level: 4, x: 0.5, y: 0.5 }]) {
      const f = setup(start);
      expect(f.gestures.down(mouse(300, 200, { secondary: true }))).toBe(false);
      f.gestures.move(mouse(500, 300, { secondary: true }));
      f.gestures.up(mouse(500, 300, { secondary: true }));
      expect([f.sets, f.selections, f.moving]).toEqual([[], [], []]);
    }
  });
});

describe('a gesture cut short', () => {
  it('ends a selection or a hand move when its pointer is cancelled (capture lost), and the next press is taken', () => {
    const f = setup({ level: 4, x: 0.5, y: 0.5 });
    f.gestures.down(mouse(300, 200));
    f.gestures.move(mouse(500, 300));
    expect(f.gestures.selecting).toBe(true);
    f.gestures.cancel(1);
    expect(f.selections.at(-1)).toBeNull();
    expect(f.gestures.busy).toBe(false);
    expect(f.gestures.down(mouse(300, 200, { id: 2, modifier: true }))).toBe(true);
    f.gestures.cancel(2);
    expect(f.moving).toEqual([true, false]);
    expect(f.gestures.down(mouse(300, 200, { id: 3 }))).toBe(true);
    expect(f.sets).toEqual([]);
  });
});

describe('the wheel', () => {
  const wheel = (x: number, y: number, dy: number, extra: Partial<{ dx: number; zoomKey: boolean; shift: boolean; mode: number }> = {}) =>
    ({ x, y, dx: 0, dy, mode: 0, zoomKey: false, shift: false, ...extra });

  it('with ⌘ or Ctrl zooms around the pointer, which stays over the same point', () => {
    const f = setup();
    const at = { x: (300 - 100) / 800, y: (200 - 50) / 450 };
    const under = pictureAt(f.zoom(), at);
    for (const dy of [-100, -100, -8, 50]) expect(f.gestures.wheel(wheel(300, 200, dy, { zoomKey: true }))).toBe(true);
    expect(f.zoom().level).toBeGreaterThan(1.2);
    close(pictureAt(f.zoom(), at).x, under.x);
    close(pictureAt(f.zoom(), at).y, under.y);
  });

  it('plain does nothing to the whole picture, so the page keeps it', () => {
    const f = setup();
    expect(f.gestures.wheel(wheel(300, 200, 100))).toBe(false);
    expect(f.sets).toEqual([]);
  });

  it('plain moves a zoomed picture, and Shift turns an up-and-down wheel sideways', () => {
    const f = setup({ level: 4, x: 0.5, y: 0.5 });
    expect(f.gestures.wheel(wheel(300, 200, 90))).toBe(true);
    close(f.zoom().y, 0.5 + 90 / 450 / 4);
    expect(f.gestures.wheel(wheel(300, 200, -160, { shift: true }))).toBe(true);
    close(f.zoom().x, 0.5 - 160 / 800 / 4);
    // Lines are turned into pixels.
    f.gestures.wheel(wheel(300, 200, -1, { mode: 1 }));
    close(f.zoom().y, 0.5 + (90 - 40) / 450 / 4);
  });
});

describe('touch', () => {
  it('one finger at 1× does nothing (taps are the screen’s)', () => {
    const f = setup();
    f.gestures.down(finger(1, 300, 200));
    f.gestures.move(finger(1, 400, 260));
    f.gestures.up(finger(1, 400, 260));
    expect(f.sets).toEqual([]);
  });

  it('one finger moves a zoomed picture once past 8 px', () => {
    const f = setup({ level: 4, x: 0.5, y: 0.5 });
    f.gestures.down(finger(1, 300, 200));
    f.gestures.move(finger(1, 306, 200));
    expect(f.sets).toEqual([]);
    f.gestures.move(finger(1, 380, 200));
    close(f.zoom().x, 0.5 - 80 / 800 / 4);
    f.gestures.up(finger(1, 380, 200));
  });

  it('a pinch zooms around the fingers and moves with them; the finger left on carries on moving it', () => {
    const f = setup();
    f.gestures.down(finger(1, 400, 250));
    f.gestures.down(finger(2, 500, 250));
    const from = { x: (450 - 100) / 800, y: (250 - 50) / 450 };
    const under = pictureAt(UNZOOMED, from);
    f.gestures.move(finger(1, 350, 250));
    f.gestures.move(finger(2, 550, 250));
    close(f.zoom().level, 2);
    close(pictureAt(f.zoom(), from).x, under.x);
    close(pictureAt(f.zoom(), from).y, under.y);
    // Both fingers move right 40 px: the picture follows.
    f.gestures.move(finger(1, 390, 250));
    f.gestures.move(finger(2, 590, 250));
    const to = { x: (490 - 100) / 800, y: from.y };
    close(pictureAt(f.zoom(), to).x, under.x);
    f.gestures.up(finger(2, 590, 250));
    const before = f.zoom();
    f.gestures.move(finger(1, 310, 250));
    close(f.zoom().x, before.x + 80 / 800 / before.level);
    f.gestures.up(finger(1, 310, 250));
    expect(f.gestures.busy).toBe(false);
  });

  it('Safari’s own pinch events zoom too, and a Ctrl wheel during one is not counted twice', () => {
    const f = setup();
    expect(f.gestures.gestureStart(500, 275)).toBe(true);
    expect(f.gestures.gestureChange(2)).toBe(true);
    close(f.zoom().level, 2);
    const sets = f.sets.length;
    expect(f.gestures.wheel({ x: 500, y: 275, dx: 0, dy: -10, mode: 0, zoomKey: true, shift: false })).toBe(true);
    expect(f.sets).toHaveLength(sets);
    f.gestures.gestureEnd();
    expect(f.gestures.gestureChange(3)).toBe(false);
  });

  it('Safari’s gesture events during a touch pinch are left to the pointer events', () => {
    const f = setup();
    f.gestures.down(finger(1, 400, 250));
    f.gestures.down(finger(2, 500, 250));
    expect(f.gestures.gestureStart(450, 250)).toBe(false);
  });
});
