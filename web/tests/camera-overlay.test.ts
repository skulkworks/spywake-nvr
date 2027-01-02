import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { cameraTextConfig } from '../src/lib/sw/text-overlay-format';
import { layoutText, type TextInsets } from '../src/lib/sw/text-overlays';
import { CHIPS_GAP_PX, chipsPlace, OverlayIdle, overlayIdleMs, OVERLAY_IDLE_MS, overlayShown, textClears, type OverlayView } from '../src/ui/camera-overlay';
import { BarShowing } from '../src/ui/play-bar';
import { FakeClock } from './camera-fakes';

function machine(reducedMotion = false) {
  const clock = new FakeClock();
  const seen: OverlayView[] = [];
  /** What the page would say of the controls: in use or not. */
  const page = { inUse: false };
  const idle = new OverlayIdle((view) => seen.push(view), reducedMotion, clock, OVERLAY_IDLE_MS, () => page.inUse);
  return { clock, seen, idle, page };
}

describe('when the overlay shows, as a rule', () => {
  const holds = { live: true };
  it.each([
    ['live, 3.9 s idle', holds, 3_900, true],
    ['live, 4 s idle', holds, 4_000, false],
    ['live, a minute idle', holds, 60_000, false],
    ['not live', { ...holds, live: false }, 60_000, true],
    ['the panel holds it up', { ...holds, pinned: true }, 60_000, true],
    ['a gesture on the timeline', { ...holds, busy: true }, 60_000, true],
    ['neither, 4 s idle', { ...holds, pinned: false, busy: false }, 4_000, false],
  ] as const)('%s', (_, h, idleFor, expected) => {
    expect(overlayShown(h, 10_000 + idleFor, 10_000)).toBe(expected);
  });
});

describe('the overlay with the panel and the timeline', () => {
  it('stays while the panel holds it up, and fades 4 s after the panel lets go', () => {
    const { clock, idle } = machine();
    idle.set({ live: true, pinned: true });
    clock.advance(60_000);
    expect(idle.current.shown).toBe(true);
    expect(idle.counting).toBe(false);
    expect(clock.pending).toBe(0);
    idle.set({ pinned: false });
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
  });

  it('stays through a long drag on the timeline, then counts from its end', () => {
    const { clock, idle } = machine();
    idle.set({ live: true });
    clock.advance(1_000);
    idle.set({ busy: true });
    clock.advance(30_000);
    expect(idle.current.shown).toBe(true);
    idle.set({ busy: false });
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
    expect(clock.pending).toBe(0);
  });

  it('a gesture that begins after it faded brings it back', () => {
    const { clock, idle } = machine();
    idle.set({ live: true });
    clock.advance(OVERLAY_IDLE_MS);
    expect(idle.current.shown).toBe(false);
    idle.set({ busy: true });
    expect(idle.current.shown).toBe(true);
  });
});

describe('the overlay over time', () => {
  it('stays while nothing is live, and fades 4 s after live pictures begin with nothing happening', () => {
    const { clock, seen, idle } = machine();
    expect(idle.current).toEqual({ shown: true, motion: 'fade' });
    clock.advance(30_000);
    expect(idle.counting).toBe(false);
    expect(seen).toEqual([]);
    idle.set({ live: true });
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
    expect(seen).toEqual([{ shown: false, motion: 'fade' }]);
    expect(clock.pending).toBe(0);
  });

  it('returns on movement, a key or a touch, and fades again 4 s after the last one', () => {
    const { clock, idle } = machine();
    idle.set({ live: true });
    clock.advance(5_000);
    expect(idle.current.shown).toBe(false);
    idle.activity();
    expect(idle.current.shown).toBe(true);
    clock.advance(3_000);
    idle.activity();
    clock.advance(3_000);
    expect(idle.current.shown).toBe(true);
    clock.advance(1_000);
    expect(idle.current.shown).toBe(false);
  });

  it('sets no new timer for each movement: one countdown is pending at a time', () => {
    const { clock, idle } = machine();
    idle.set({ live: true });
    for (let i = 0; i < 100; i++) {
      clock.advance(10);
      idle.activity();
    }
    expect(clock.pending).toBe(1);
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
  });

  it('never fades while its controls are in use; 4 s after they are let go, it does', () => {
    const { clock, idle, page } = machine();
    idle.set({ live: true });
    clock.advance(2_000);
    page.inUse = true;
    idle.look();
    clock.advance(60_500);
    expect(idle.current.shown).toBe(true);
    page.inUse = false;
    idle.look();
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
    expect(clock.pending).toBe(0);
  });

  it('asks the page as it is about to fade, so neither the start nor the end of a use needs an event', () => {
    const { clock, idle, page } = machine();
    idle.set({ live: true });
    clock.advance(2_000);
    page.inUse = true;
    clock.advance(60_000);
    expect(idle.current.shown).toBe(true);
    // The control was taken away with the focus on it: nothing says so.
    page.inUse = false;
    clock.advance(OVERLAY_IDLE_MS);
    expect(idle.current.shown).toBe(false);
    expect(clock.pending).toBe(0);
  });

  it('a control that gets the focus after it has faded brings it back; a focus that moves elsewhere does not', () => {
    const { clock, idle, page } = machine();
    idle.set({ live: true });
    clock.advance(OVERLAY_IDLE_MS);
    idle.look();
    expect(idle.current.shown).toBe(false);
    page.inUse = true;
    idle.look();
    expect(idle.current.shown).toBe(true);
  });

  it('comes back at once when the screen stops showing live pictures, and stays', () => {
    const { clock, idle } = machine();
    idle.set({ live: true });
    clock.advance(5_000);
    expect(idle.current.shown).toBe(false);
    idle.set({ live: false });
    expect(idle.current.shown).toBe(true);
    clock.advance(60_000);
    expect(idle.current.shown).toBe(true);
    expect(clock.pending).toBe(0);
  });

  it('under reduced motion changes at once instead of fading, and follows the setting as it changes', () => {
    const { clock, idle, seen } = machine(true);
    expect(idle.current.motion).toBe('none');
    idle.set({ live: true });
    clock.advance(OVERLAY_IDLE_MS);
    expect(seen).toEqual([{ shown: false, motion: 'none' }]);
    idle.setReducedMotion(false);
    expect(idle.current).toEqual({ shown: false, motion: 'fade' });
  });

  it('leaves no timer behind once disposed, and ignores what comes after', () => {
    const { clock, idle, seen } = machine();
    idle.set({ live: true });
    expect(clock.pending).toBe(1);
    idle.dispose();
    expect(clock.pending).toBe(0);
    idle.activity();
    idle.set({ live: false });
    clock.advance(10_000);
    expect(seen).toEqual([]);
    expect(clock.pending).toBe(0);
  });

  it('takes a shorter idle time (the browser tests’ switch)', () => {
    const clock = new FakeClock();
    const idle = new OverlayIdle(() => {}, false, clock, 300);
    idle.set({ live: true });
    clock.advance(300);
    expect(idle.current.shown).toBe(false);
  });
});

describe('the overlay’s idle time from the test switch', () => {
  it.each([
    ['nothing set', undefined, OVERLAY_IDLE_MS],
    ['a shorter time', 800, 800],
    ['the real time itself', OVERLAY_IDLE_MS, OVERLAY_IDLE_MS],
    ['0', 0, OVERLAY_IDLE_MS],
    ['a negative number', -400, OVERLAY_IDLE_MS],
    ['NaN', Number.NaN, OVERLAY_IDLE_MS],
    ['Infinity', Number.POSITIVE_INFINITY, OVERLAY_IDLE_MS],
    ['a string', '400', OVERLAY_IDLE_MS],
    ['a larger number', OVERLAY_IDLE_MS + 1, OVERLAY_IDLE_MS],
    ['null', null, OVERLAY_IDLE_MS],
  ] as const)('%s', (_, value, expected) => {
    expect(overlayIdleMs(value)).toBe(expected);
  });

  it.each([
    ['0', 0], ['a negative number', -400], ['NaN', Number.NaN], ['Infinity', Number.POSITIVE_INFINITY],
  ] as const)('OverlayIdle refuses %s and uses the real idle time: it still shows on activity and fades after 4 s', (_, value) => {
    const clock = new FakeClock();
    const idle = new OverlayIdle(() => {}, false, clock, value);
    idle.set({ live: true });
    idle.activity();
    expect(idle.current.shown).toBe(true);
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(idle.current.shown).toBe(true);
    clock.advance(1);
    expect(idle.current.shown).toBe(false);
    expect(clock.pending).toBe(0);
  });
});

// 2 January 2027: under the pointer the camera's text jumped up for the play bar at the other side, and its date far down
// for two rows of buttons, which stayed on for seconds after the bar had gone.
describe('what lies over an open camera’s picture', () => {
  const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/play-bar.json', import.meta.url), 'utf8')).top;
  const screen = readFileSync(new URL('../src/ui/CameraScreen.svelte', import.meta.url), 'utf8');

  it('the text at the picture’s foot never makes way for the play bar', () => {
    const insets = screen.slice(screen.indexOf('const textInsets = '), screen.indexOf('sameFields(lastInsets, insets)'));
    expect(insets).toContain('floatingBand');
    expect(insets).not.toMatch(/bar(Lift|Up|On)/);
  });

  it('the chips stand beside the tools, or after the name, by the window’s width', () => {
    expect(CHIPS_GAP_PX).toBe(shared.gap);
    for (const { why, place, ...on } of shared.places) expect(chipsPlace(on), why).toBe(place);
    // Before the tools in the bar, and before them in a row that has them too: their words never move a button.
    expect(screen).toMatch(/streamState\(\)\}<\/div>\{\/if\}\s*\{@render tools\('bar', gear\)\}/);
    expect(screen).toMatch(/\{@render streamState\(\)\}\s*\{@render tools\('row'\)\}/);
  });

  it('the text at its top clears only the row that lies over it', () => {
    for (const { why, left, center, right, ...on } of shared.clears) expect(textClears(on), why).toEqual({ left, center, right });
    const tops = (insets: Partial<TextInsets>) => layoutText({ ...cameraTextConfig('Gate', undefined, null, 'UTC'),
      rows: ['top_left', 'top_right', 'middle_center', 'bottom_left'].map((anchor) => ({ enabled: true, template: '{name}', anchor, margin_pct: 2 })) as never },
    { pts: 0 }, [0, 0, 1200, 700], (_, size) => ({ font: '', width: (text) => text.length * size * 0.6 }), { top: 0, right: 0, bottom: 0, left: 0, ...insets }).map(({ rect }) => rect[1]);
    const [left, right, middle, foot] = tops({});
    const under = tops({ rowRight: 60 });
    expect(under[1]).toBeGreaterThan(right);
    expect([under[0], under[2], under[3]]).toEqual([left, middle, foot]);
    expect(tops({ rowLeft: 110 }).slice(1)).toEqual([right, middle, foot]);
  });

  /** The two as the camera screen has them, on one clock. */
  function together(paused = false) {
    const clock = new FakeClock(), page = { inUse: false };
    const buttons = new OverlayIdle(({ shown }) => bar.set({ playing: !paused, here: true, buttons: shown }), false, clock, OVERLAY_IDLE_MS, () => page.inUse);
    const bar = new BarShowing(clock, () => {}, () => false);
    bar.set({ playing: !paused, here: true, buttons: true });
    buttons.set({ live: !paused, paused });
    let x = 0;
    const move = () => { buttons.over(); bar.move(++x, 0); };
    const leave = () => { if (!buttons.leave()) bar.tell('leave'); };
    return { clock, page, buttons, move, leave, shown: () => [buttons.current.shown, bar.shown] };
  }

  it('the buttons and the play bar come and go together: at once as the mouse leaves, 4 s after it rests, and not under a control or a menu', () => {
    const { clock, page, buttons, move, leave, shown } = together();
    move();
    expect(shown()).toEqual([true, true]);
    clock.advance(OVERLAY_IDLE_MS - 1);
    expect(shown()).toEqual([true, true]);
    clock.advance(1);
    expect(shown()).toEqual([false, false]);
    move();
    leave();
    expect(shown()).toEqual([false, false]);
    // On a button, and then with its menu open and the mouse off the picture.
    move();
    page.inUse = true;
    clock.advance(60_000);
    expect(shown()).toEqual([true, true]);
    leave();
    expect(shown()).toEqual([true, true]);
    page.inUse = false;
    buttons.look();
    expect(shown()).toEqual([false, false]);
  });

  it('paused, both stay for as long as the mouse is over the picture, and no longer', () => {
    const { clock, move, leave, shown } = together(true);
    move();
    clock.advance(60_000);
    expect(shown()).toEqual([true, true]);
    leave();
    expect(shown()).toEqual([false, false]);
  });
});
