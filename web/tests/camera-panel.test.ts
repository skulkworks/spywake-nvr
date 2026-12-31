import { describe, expect, it } from 'vitest';
import {
  addressWithEvents,
  addressWithPanel,
  dockArrangement,
  EVENTS_DRAWER_HYSTERESIS_PX,
  EVENTS_MIN_INLINE_PX,
  eventsDrawerHandleText,
  eventsInRoute,
  inlineEventsSpacePx,
  alwaysWhole,
  isPhonePortrait,
  overlayPinned,
  PANEL_IN_MS,
  PANEL_OUT_MS,
  panelInRoute,
  panelLayoutFor,
  panelOnOpening,
  PanelMotion,
  phonePortraitFor,
  switchedWithPanel,
  TAP_MAX_MS,
  TAP_SLOP_PX,
  tapAction,
  TapWatch,
  titleBarFor,
  useEventsDrawer,
  type PanelPhase,
} from '../src/ui/camera-panel';
import { parseRoute, type Route } from '../src/ui/router';
import { FakeClock } from './camera-fakes';

describe('the layout a window gets', () => {
  it.each([
    ['a desktop', 1440, 900, 'side'],
    ['a small desktop window', 1000, 1200, 'side'],
    ['a tablet held sideways', 1024, 768, 'side'],
    ['a small tablet held sideways', 800, 600, 'side'],
    ['a tablet held upright', 768, 1024, 'stacked'],
    ['a phone held upright', 390, 844, 'stacked'],
    ['a narrow window, sideways but under 700 px', 690, 520, 'stacked'],
    ['a phone held sideways', 844, 390, 'floating'],
    ['a short desktop window', 1440, 480, 'floating'],
    ['500 px high and sideways is still short', 900, 500, 'floating'],
    ['501 px high is not', 900, 501, 'side'],
    ['a square', 600, 600, 'stacked'],
  ] as const)('%s (%i × %i): %s', (_, width, height, expected) => {
    expect(panelLayoutFor(width, height)).toBe(expected);
  });

  it.each([
    ['a desktop', 1440, 900, true],
    ['a tablet held upright', 768, 1024, true],
    ['700 px wide', 700, 900, true],
    ['699 px wide', 699, 900, false],
    ['a phone held upright', 390, 844, false],
    ['a phone held sideways', 844, 390, false],
  ] as const)('the bar over the picture: %s (%i × %i): %s', (_, width, height, expected) => {
    expect(titleBarFor(width, height)).toBe(expected);
  });

  it.each([
    ['side, wide', 'side', 1080, 'wide'],
    ['side, at 760 px', 'side', 760, 'wide'],
    ['side, under 760 px', 'side', 759, 'narrow'],
    ['stacked, a phone', 'stacked', 390, 'narrow'],
    ['stacked, a tablet', 'stacked', 768, 'wide'],
    ['floating at any width', 'floating', 1400, 'overlay'],
  ] as const)('the dock’s arrangement: %s', (_, layout, width, expected) => {
    expect(dockArrangement(layout, width)).toBe(expected);
  });

  it.each([
    ['iPhone Pro Max in Safari', 440, 760, true],
    ['iPhone Pro Max Home Screen', 440, 956, true],
    ['6.1-inch phone in Safari', 390, 664, true],
    ['390 × 844 phone portrait', 390, 844, true],
    ['320 × 640 small phone', 320, 640, true],
    ['just under 600 and taller', 599, 600, true],
    ['square under 600 is not taller than wide', 500, 500, false],
    ['600 px wide is not a phone', 600, 800, false],
    ['tablet portrait', 768, 1024, false],
    ['phone landscape', 844, 390, false],
    ['desktop', 1440, 900, false],
  ] as const)('phone held upright: %s (%i × %i) -> %s', (_, width, height, expected) => {
    expect(isPhonePortrait(width, height)).toBe(expected);
  });
});

describe('whether an open camera is always whole', () => {
  it.each([
    ['a phone held upright', 390, 844, true, true],
    ['a tablet held upright', 820, 1180, true, true],
    ['the largest tablet held upright', 1032, 1376, true, true],
    ['a tablet on its side', 1180, 820, true, false],
    ['a tall window on a computer', 820, 1180, false, false],
  ] as const)('%s', (_, width, height, touch, expected) => {
    expect(alwaysWhole(width, height, touch)).toBe(expected);
  });
});

describe('a tap on the picture, not a drag or a swipe', () => {
  const p = (id: number, x: number, y: number, t: number, button = 0) => ({ id, x, y, t, button });
  const run = (steps: ((w: TapWatch) => boolean | void)[]): boolean | void => {
    const watch = new TapWatch();
    let result: boolean | void = undefined;
    for (const step of steps) result = step(watch);
    return result;
  };
  it.each([
    ['down and up in the same place', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 100, 100, 120))], true],
    ['a little wobble within the slop', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.move(p(1, 105, 104, 50)), (w: TapWatch) => w.up(p(1, 106, 105, 120))], true],
    ['exactly the slop away', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 100 + TAP_SLOP_PX, 100, 120))], true],
    ['a drag further than the slop', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 100 + TAP_SLOP_PX + 1, 100, 120))], false],
    ['a swipe out and back again', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.move(p(1, 160, 100, 60)), (w: TapWatch) => w.up(p(1, 100, 100, 120))], false],
    ['held as long as a tap may be', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 100, 100, TAP_MAX_MS))], true],
    ['held too long', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 100, 100, TAP_MAX_MS + 1))], false],
    ['the right button', [(w: TapWatch) => w.down(p(1, 100, 100, 0, 2)), (w: TapWatch) => w.up(p(1, 100, 100, 100, 2))], false],
    ['two fingers (a pinch)', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.down(p(2, 200, 100, 10)), (w: TapWatch) => w.up(p(1, 100, 100, 100))], false],
    ['cancelled by the browser', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.cancel(1), (w: TapWatch) => w.up(p(1, 100, 100, 100))], false],
    ['up with no down first', [(w: TapWatch) => w.up(p(1, 100, 100, 100))], false],
    ['another pointer’s up', [(w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(2, 100, 100, 100))], false],
    ['a fresh tap after a drag', [
      (w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.up(p(1, 300, 100, 100)),
      (w: TapWatch) => w.down(p(2, 100, 100, 200)), (w: TapWatch) => w.up(p(2, 100, 100, 300)),
    ], true],
    ['a fresh tap after a pinch', [
      (w: TapWatch) => w.down(p(1, 100, 100, 0)), (w: TapWatch) => w.down(p(2, 200, 100, 10)), (w: TapWatch) => w.up(p(1, 100, 100, 100)),
      (w: TapWatch) => w.down(p(3, 100, 100, 200)), (w: TapWatch) => w.up(p(3, 100, 100, 300)),
    ], true],
  ] as const)('%s: %s', (_, steps, expected) => {
    expect(run([...steps]) === true).toBe(expected);
  });

  it('takes a press’s own slop: a mouse press 10 px off is a tap within the selection’s 12 px, a finger’s is not', () => {
    const mouse = (id: number, x: number, t: number) => ({ id, x, y: 100, t, button: 0, slop: 12 });
    expect(run([(w) => w.down(mouse(1, 100, 0)), (w) => w.up(mouse(1, 110, 100))])).toBe(true);
    expect(run([(w) => w.down(mouse(1, 100, 0)), (w) => w.up(mouse(1, 113, 100))])).toBe(false);
    expect(run([(w) => w.down(p(1, 100, 100, 0)), (w) => w.up(p(1, 110, 100, 100))])).toBe(false);
  });
});

describe('what a tap, the panel and the overlay do together', () => {
  it.each([
    ['the buttons shown', true, null, 'toggle'],
    ['the buttons faded: only wakes', false, null, 'wake'],
    ['recorded with the timeline off, the play bar hidden', true, 'hidden', 'show-bar'],
    ['the same with the buttons faded too', false, 'hidden', 'show-bar'],
    ['the play bar shown', true, 'shown', 'hide-bar'],
  ] as const)('a tap, %s: %s', (_, chromeShown, bar, expected) => {
    expect(tapAction({ chromeShown, bar, mouse: false })).toBe(expected);
    // A click with a mouse does nothing, whatever is up, as in the Mac app.
    expect(tapAction({ chromeShown, bar, mouse: true })).toBe('none');
  });

  it.each([
    ['side, panel up', 'side', true, true],
    ['stacked, panel up', 'stacked', true, true],
    ['floating, panel up', 'floating', true, false],
    ['side, panel down', 'side', false, false],
    ['floating, panel down', 'floating', false, false],
  ] as const)('the overlay stays up: %s', (_, layout, panelUp, expected) => {
    expect(overlayPinned(layout, panelUp)).toBe(expected);
  });
});

describe('the panel coming up and going down', () => {
  function motion(up = false, reduced = false) {
    const clock = new FakeClock();
    const seen: PanelPhase[] = [];
    const panel = new PanelMotion((phase) => seen.push(phase), up, reduced, clock);
    return { clock, seen, panel };
  }

  it('comes up over 260 ms and goes down over 180 ms', () => {
    const { clock, seen, panel } = motion();
    expect(panel.phase).toBe('down');
    panel.open();
    expect(panel.phase).toBe('opening');
    expect(panel.up).toBe(true);
    clock.advance(PANEL_IN_MS - 1);
    expect(panel.phase).toBe('opening');
    clock.advance(1);
    expect(panel.phase).toBe('up');
    panel.close();
    expect(panel.phase).toBe('closing');
    expect(panel.up).toBe(false);
    clock.advance(PANEL_OUT_MS - 1);
    expect(panel.phase).toBe('closing');
    clock.advance(1);
    expect(panel.phase).toBe('down');
    expect(seen).toEqual(['opening', 'up', 'closing', 'down']);
    expect(clock.pending).toBe(0);
  });

  it('changes at once under reduced motion', () => {
    const { clock, seen, panel } = motion(false, true);
    panel.open();
    expect(panel.phase).toBe('up');
    panel.close();
    expect(panel.phase).toBe('down');
    expect(seen).toEqual(['up', 'down']);
    expect(clock.pending).toBe(0);
  });

  it('starts up, with no motion, for an address that asks for it', () => {
    const { clock, seen, panel } = motion(true);
    expect(panel.phase).toBe('up');
    expect(seen).toEqual([]);
    expect(clock.pending).toBe(0);
  });

  it('turns at once when asked the other way while moving', () => {
    const { clock, seen, panel } = motion();
    panel.open();
    clock.advance(100);
    panel.close();
    expect(panel.phase).toBe('closing');
    clock.advance(PANEL_IN_MS);
    expect(panel.phase).toBe('down');
    expect(seen).toEqual(['opening', 'closing', 'down']);
    expect(clock.pending).toBe(0);
  });

  it('ignores asking for what it already is', () => {
    const { clock, seen, panel } = motion();
    panel.close();
    panel.open();
    panel.open();
    clock.advance(PANEL_IN_MS);
    panel.open();
    expect(seen).toEqual(['opening', 'up']);
  });

  it('ends a move at once when reduced motion comes on', () => {
    const { clock, seen, panel } = motion();
    panel.open();
    panel.setReducedMotion(true);
    expect(panel.phase).toBe('up');
    expect(clock.pending).toBe(0);
    panel.setReducedMotion(false);
    panel.close();
    expect(panel.phase).toBe('closing');
    panel.setReducedMotion(true);
    expect(panel.phase).toBe('down');
    expect(seen).toEqual(['opening', 'up', 'closing', 'down']);
  });

  it('leaves no timer behind and does nothing once disposed', () => {
    const { clock, seen, panel } = motion();
    panel.open();
    expect(panel.moving).toBe(true);
    panel.dispose();
    expect(clock.pending).toBe(0);
    expect(panel.moving).toBe(false);
    panel.close();
    clock.advance(1_000);
    expect(seen).toEqual(['opening']);
  });
});

describe('the panel in the address', () => {
  const route = (address: string): Route => parseRoute(address);
  it.each([
    ['/camera/garage?panel=1', 'garage', true],
    ['/camera/garage', 'garage', false],
    ['/camera/garage?panel=0', 'garage', false],
    ['/camera/garage?panel=1', 'porch', false],
    ['/?panel=1', 'garage', false],
  ] as const)('%s for %s: %s', (address, id, expected) => {
    expect(panelInRoute(route(address), id)).toBe(expected);
  });

  it.each([
    ['up, nothing else there', '/camera/garage', true, '/camera/garage?panel=1'],
    ['down', '/camera/garage?panel=1', false, '/camera/garage'],
    ['up keeps the time', '/camera/garage?t=2026-12-14T10:00:00Z', true, '/camera/garage?t=2026-12-14T10:00:00Z&panel=1'],
    ['down keeps the event', '/camera/garage?ev=abc&panel=1', false, '/camera/garage?ev=abc'],
    ['keeps what it does not know', '/camera/garage?x=1', true, '/camera/garage?panel=1&x=1'],
  ] as const)('written %s', (_, address, up, expected) => {
    const written = addressWithPanel(route(address), up);
    expect(written).not.toBeNull();
    expect(parseRoute(written!)).toEqual(parseRoute(expected));
  });

  it('writes nothing for a screen that is not a camera’s', () => {
    expect(addressWithPanel(route('/'), true)).toBeNull();
    expect(addressWithPanel(route('/events'), true)).toBeNull();
    expect(addressWithEvents(route('/'), true)).toBeNull();
  });

  it('keeps the events apart from the timeline: an older link with panel=1 is the timeline alone', () => {
    const older = route('/camera/garage?panel=1');
    expect([panelInRoute(older, 'garage'), eventsInRoute(older, 'garage')]).toEqual([true, false]);
    const events = route('/camera/garage?events=1');
    expect([panelInRoute(events, 'garage'), eventsInRoute(events, 'garage')]).toEqual([false, true]);
    expect(eventsInRoute(events, 'porch')).toBe(false);
    // Each is written without touching the other, or anything else there.
    expect(addressWithEvents(route('/camera/garage?t=5&panel=1&x=1'), true)).toBe('/camera/garage?t=5&panel=1&events=1&x=1');
    expect(addressWithEvents(route('/camera/garage?panel=1&events=1'), false)).toBe('/camera/garage?panel=1');
    expect(addressWithPanel(route('/camera/garage?panel=1&events=1'), false)).toBe('/camera/garage?events=1');
  });
});

describe('the timeline as a camera opens', () => {
  const plain = parseRoute('/camera/garage'), asked = parseRoute('/camera/garage?panel=1');

  it('is up on a phone held upright, and anywhere else as the address says', () => {
    expect(panelOnOpening(plain, 'garage', true)).toBe(true);
    expect(panelOnOpening(plain, 'garage', false)).toBe(false);
    expect(panelOnOpening(asked, 'garage', false)).toBe(true);
  });

  it('stays down after a switch from a camera where it was down, once, and only for that camera', () => {
    switchedWithPanel('garage', false);
    expect(panelOnOpening(plain, 'garage', true)).toBe(false);
    expect(panelOnOpening(plain, 'garage', true)).toBe(true);
    switchedWithPanel('garage', false);
    expect(panelOnOpening(plain, 'porch', true)).toBe(true);
    switchedWithPanel('garage', true);
    expect(panelOnOpening(plain, 'garage', true)).toBe(true);
  });
});

describe('phone-portrait events drawer decision and handle text', () => {
  it('follows the window for phone portrait and never applies to the embedded player', () => {
    expect(phonePortraitFor(440, 760, false)).toBe(true);
    expect(phonePortraitFor(390, 664, false)).toBe(true);
    expect(phonePortraitFor(1024, 900, false)).toBe(false);
    expect(phonePortraitFor(1440, 900, false)).toBe(false);
    expect(phonePortraitFor(844, 390, false)).toBe(false);
    // Embedded player keeps desktop/tablet layout even if the window is phone portrait.
    expect(phonePortraitFor(440, 760, true)).toBe(false);
    expect(phonePortraitFor(390, 664, true)).toBe(false);
  });

  it('uses the inline list when space under the dock holds at least two full rows, and the drawer otherwise', () => {
    // 440 × 760 with ~208 px dock: 760 - 247.5 - 208 = 304.5 px >= EVENTS_MIN_INLINE_PX -> inline
    expect(inlineEventsSpacePx(440, 760, 208)).toBeCloseTo(304.5, 1);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 440, screenHeight: 760, dockHeight: 208 })).toBe(false);
    // 390 × 664 with ~208 px dock: 664 - 219.375 - 208 = 236.625 px >= EVENTS_MIN_INLINE_PX -> inline
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: 664, dockHeight: 208 })).toBe(false);
    // Short portrait viewport where fewer than two full rows fit under the dock -> drawer
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: 560, dockHeight: 208 })).toBe(true);
    // Exact boundary
    const boundaryHeight = (390 * 9) / 16 + 190 + EVENTS_MIN_INLINE_PX;
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: boundaryHeight - 1, dockHeight: 190 })).toBe(true);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: boundaryHeight, dockHeight: 190 })).toBe(false);
    // Never outside phone portrait, without events mounted, or before the dock is measured
    expect(useEventsDrawer({ phonePortrait: false, eventsMounted: true, screenWidth: 1440, screenHeight: 560, dockHeight: 208 })).toBe(false);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: false, screenWidth: 390, screenHeight: 560, dockHeight: 208 })).toBe(false);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: 560, dockHeight: 0 })).toBe(false);
  });

  it('uses the measured two-row height when given and applies ±8 px hysteresis around the threshold', () => {
    expect(EVENTS_DRAWER_HYSTERESIS_PX).toBe(8);
    // 390 × 650 with 208 px dock leaves 222.625 px: enough for the 209 px constant, but not for two rows across a day boundary (234 px).
    const space = inlineEventsSpacePx(390, 650, 208);
    expect(space).toBeCloseTo(222.625, 2);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: 650, dockHeight: 208, minInlineHeight: null })).toBe(false);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: 650, dockHeight: 208, minInlineHeight: 234 })).toBe(true);

    // Hysteresis: starting inline (current: false), space must fall at least 8 px below need before switching to drawer.
    const need = 234;
    const atNeed = (390 * 9) / 16 + 208 + need;
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed - 4, dockHeight: 208, minInlineHeight: need, current: false })).toBe(false);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed - 7.9, dockHeight: 208, minInlineHeight: need, current: false })).toBe(false);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed - 8, dockHeight: 208, minInlineHeight: need, current: false })).toBe(true);

    // Starting in drawer (current: true), space must exceed need by at least 8 px before switching back to inline.
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed + 4, dockHeight: 208, minInlineHeight: need, current: true })).toBe(true);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed + 7.9, dockHeight: 208, minInlineHeight: need, current: true })).toBe(true);
    expect(useEventsDrawer({ phonePortrait: true, eventsMounted: true, screenWidth: 390, screenHeight: atNeed + 8, dockHeight: 208, minInlineHeight: need, current: true })).toBe(false);
  });

  it('ignores stale measurements from another width and keeps the current layout until the current width is measured', () => {
    // Drawer open at 550 px (wideNeed = 210), resized to 320 px where space (230) exceeds wideNeed + 8.
    expect(useEventsDrawer({
      phonePortrait: true,
      eventsMounted: true,
      screenWidth: 320,
      screenHeight: 320 * 9 / 16 + 208 + 230,
      dockHeight: 208,
      minInlineHeight: 210,
      measuredWidthPx: 550,
      current: true,
    })).toBe(true);
    // Inline at 320 px, resized to 550 px where narrowNeed (260) still exceeds space (230) by > 8 px.
    expect(useEventsDrawer({
      phonePortrait: true,
      eventsMounted: true,
      screenWidth: 550,
      screenHeight: 550 * 9 / 16 + 208 + 230,
      dockHeight: 208,
      minInlineHeight: 260,
      measuredWidthPx: 320,
      current: false,
    })).toBe(false);
    // Waiting for measurement at current width (measuredWidthPx: null) keeps the current layout.
    expect(useEventsDrawer({
      phonePortrait: true,
      eventsMounted: true,
      screenWidth: 320,
      screenHeight: 320 * 9 / 16 + 208 + 230,
      dockHeight: 208,
      minInlineHeight: null,
      measuredWidthPx: null,
      current: true,
    })).toBe(true);
    // Once a matching width arrives (within 0.5 px rounding tolerance), the decision uses it.
    expect(useEventsDrawer({
      phonePortrait: true,
      eventsMounted: true,
      screenWidth: 550,
      screenHeight: 550 * 9 / 16 + 208 + 230,
      dockHeight: 208,
      minInlineHeight: 210,
      measuredWidthPx: 549.7,
      current: true,
    })).toBe(false);
  });

  it('formats the drawer handle with today’s event count', () => {
    expect(eventsDrawerHandleText([], true)).toBe('Events');
    expect(eventsDrawerHandleText([], false)).toBe('Events · 0 today');
    expect(eventsDrawerHandleText([{ label: 'Yesterday', count: 5 }], false)).toBe('Events · 0 today');
    expect(eventsDrawerHandleText([{ label: 'Today', count: 22 }, { label: 'Yesterday', count: 5 }], false)).toBe('Events · 22 today');
  });
});
