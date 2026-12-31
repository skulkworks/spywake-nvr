// The camera screen's two panels, the timeline and the events ("Timeline and events"), as plain
// functions and one small state machine on a clock, so they are tested without a browser: which layout a window gets,
// what a tap on the picture is, how a panel comes up and goes down over time, and how each is read from and written to
// the address.
//
// The screen's CSS grid lays them out from the layout named here (`data-layout` on its root). The events are a column of
// their own on the right in the side layout, up or down whatever the timeline is; in the stacked layout they are the list under the dock,
// part of the timeline's panel.
import { realClock, type Clock } from './grid-pictures';
import { BREAKPOINTS, layoutForSize } from './layout';
import { formatRoute, isValidSegment, type Route } from './router';
import { timelineLayout, type TimelineLayout } from './timeline/view';

/**
 * side: a desktop or a tablet held sideways: the picture top left, the dock under it, the events column on the right.
 * stacked: a phone or a tablet held upright: the picture on top, the dock under it, the events list under that.
 * floating: a phone held sideways (500 px high or less): the picture fills the screen and the dock floats over its
 * lower edge as a glass panel, hiding with the overlay when idle; no events list.
 */
export type PanelLayout = 'side' | 'stacked' | 'floating';

/** The layout for a window of `width × height` CSS pixels (the breakpoints). */
export function panelLayoutFor(width: number, height: number): PanelLayout {
  const layout = layoutForSize(width, height);
  if (layout.short) return 'floating';
  if (layout.wide || (width >= BREAKPOINTS.mediumMinWidth && layout.landscape)) return 'side';
  return 'stacked';
}

/**
 * Whether the camera screen has the Mac app's bar over its picture (the tabs and the tools): in a window at least 700 px
 * wide and not a phone held sideways. Narrower, the tools are in the overlay's row, as on the iPhone.
 */
export function titleBarFor(width: number, height: number): boolean {
  return width >= BREAKPOINTS.mediumMinWidth && !layoutForSize(width, height).short;
}

/** A phone held upright: narrower than 600 px and taller than wide (design's phone portrait). */
export function isPhonePortrait(width: number, height: number): boolean {
  return width < BREAKPOINTS.tabBarBelowWidth && height > width;
}

/**
 * Whether an open camera is always shown whole: on a phone or tablet held upright, where filling the tall screen would cut
 * off more than half of the picture. A tall window on a computer keeps the choice, as in the Mac app.
 */
export function alwaysWhole(width: number, height: number, touch: boolean): boolean {
  return isPhonePortrait(width, height) || (touch && height > width);
}

/** Phone portrait follows the window size and never applies to the embedded Events player. */
export function phonePortraitFor(windowWidth: number, windowHeight: number, embedded = false): boolean {
  return !embedded && isPhonePortrait(windowWidth, windowHeight);
}

/** Fallback space required under the dock on phone portrait until two rendered rows are measured. */
export const EVENTS_CHIPS_ROW_PX = 44;
export const EVENTS_DAY_HEAD_PX = 26;
export const EVENTS_ROW_COMPACT_PX = 69;
export const EVENTS_MIN_INLINE_ROWS = 2;
export const EVENTS_MIN_INLINE_PX = 1 + EVENTS_CHIPS_ROW_PX + EVENTS_DAY_HEAD_PX + EVENTS_MIN_INLINE_ROWS * EVENTS_ROW_COMPACT_PX;
/** Hysteresis band (CSS px) so sizes near the two-row threshold never flip back and forth between inline and drawer. */
export const EVENTS_DRAWER_HYSTERESIS_PX = 8;
/** Rounding tolerance (CSS px) when matching a two-row measurement width to the current list width. */
export const EVENTS_WIDTH_TOLERANCE_PX = 0.5;
/** Vertical drag distance on the open drawer's handle to close it (CSS px). */
export const EVENTS_DRAWER_CLOSE_PX = 48;

/** Height left under the dock when a 16:9 picture sits above it on phone portrait. */
export function inlineEventsSpacePx(screenWidth: number, screenHeight: number, dockHeight: number): number {
  return Math.max(0, screenHeight - (screenWidth * 9) / 16 - dockHeight);
}

/** Whether phone portrait switches to the events drawer because fewer than two full event rows fit under the dock. */
export function useEventsDrawer(input: {
  readonly phonePortrait: boolean;
  readonly eventsMounted: boolean;
  readonly screenWidth: number;
  readonly screenHeight: number;
  readonly dockHeight: number;
  readonly minInlineHeight?: number | null;
  readonly measuredWidthPx?: number | null;
  readonly current?: boolean;
}): boolean {
  if (!input.phonePortrait || !input.eventsMounted || !(input.screenWidth > 0) || !(input.screenHeight > 0) || !(input.dockHeight > 0)) {
    return false;
  }
  const widthMatches = input.measuredWidthPx === undefined
    || (input.measuredWidthPx != null && Math.abs(input.measuredWidthPx - input.screenWidth) <= EVENTS_WIDTH_TOLERANCE_PX);
  if (!widthMatches && input.current !== undefined) {
    return input.current;
  }
  const space = inlineEventsSpacePx(input.screenWidth, input.screenHeight, input.dockHeight);
  const need = widthMatches && input.minInlineHeight != null && input.minInlineHeight > 0 ? input.minInlineHeight : EVENTS_MIN_INLINE_PX;
  if (input.current === undefined) return space < need;
  return input.current ? !(space - need >= EVENTS_DRAWER_HYSTERESIS_PX) : (need - space >= EVENTS_DRAWER_HYSTERESIS_PX);
}

/** Label on the phone-portrait events drawer handle ("Events · 22 today", or "Events" before the first load settles). */
export function eventsDrawerHandleText(sections: readonly { readonly label: string; readonly count: number }[], loading: boolean): string {
  if (loading && sections.length === 0) return 'Events';
  const today = sections.find((section) => section.label === 'Today');
  return `Events · ${today?.count ?? 0} today`;
}

/** The dock's arrangement ("Layouts"): the glass overlay when floating, else wide or narrow by its own width. */
export function dockArrangement(layout: PanelLayout, dockWidth: number): TimelineLayout {
  return timelineLayout(dockWidth, layout === 'floating');
}

/** A press that moves no further than this from where it went down, in CSS pixels, is still a tap. */
export const TAP_SLOP_PX = 8;
/** A press held longer than this is not a tap. */
export const TAP_MAX_MS = 500;

export type TapPointer = {
  readonly id: number;
  readonly x: number;
  readonly y: number;
  /** In milliseconds, as the event's timeStamp. */
  readonly t: number;
  /** 0 for the main button (and any touch or pen contact). */
  readonly button: number;
  /** How far the press may move and still be a tap, if not `TAP_SLOP_PX` (a mouse or pen: the selection's threshold). */
  readonly slop?: number;
};

/**
 * Tells a tap on the picture from a drag or a swipe: one pointer, the main button, never further than `TAP_SLOP_PX`
 * (or the press's own `slop`) from where it went down at any moment, let go within `TAP_MAX_MS`. A second pointer, a cancel, or leaving the
 * picture makes the press no tap.
 */
export class TapWatch {
  private press: { id: number; x: number; y: number; t: number; far: boolean; slop: number } | null = null;
  private spoiled = false;

  down(p: TapPointer): void {
    if (this.press) {
      // A second finger: neither is a tap.
      this.spoiled = true;
      return;
    }
    this.spoiled = p.button !== 0;
    this.press = { id: p.id, x: p.x, y: p.y, t: p.t, far: false, slop: p.slop ?? TAP_SLOP_PX };
  }

  move(p: TapPointer): void {
    const press = this.press;
    if (!press || p.id !== press.id) return;
    if (Math.hypot(p.x - press.x, p.y - press.y) > press.slop) press.far = true;
  }

  /** The pointer let go: true when the press was a tap. */
  up(p: TapPointer): boolean {
    const press = this.press;
    if (!press || p.id !== press.id) return false;
    this.move(p);
    const tap = !this.spoiled && !press.far && p.t - press.t <= TAP_MAX_MS;
    this.press = null;
    this.spoiled = false;
    return tap;
  }

  /** The press was cancelled or the pointer left: no tap. */
  cancel(id?: number): void {
    if (id !== undefined && this.press && this.press.id !== id) return;
    this.press = null;
    this.spoiled = false;
  }
}

/**
 * What a tap on the picture does: a finger's (or a pen's) brings the timeline up or takes it down, or with the buttons
 * faded only brings them back (and the floating dock with them). `bar`: recorded footage is on the picture with the
 * timeline off, and whether the play bar shows; the tap then shows or hides the bar and the buttons, and leaves the
 * timeline alone. A mouse's click does nothing, as in the Mac app: a press may be the start of a drag that zooms.
 */
export function tapAction(input: { chromeShown: boolean; mouse: boolean; bar?: 'shown' | 'hidden' | null }): 'toggle' | 'wake' | 'show-bar' | 'hide-bar' | 'none' {
  if (input.mouse) return 'none';
  if (input.bar) return input.bar === 'shown' ? 'hide-bar' : 'show-bar';
  return input.chromeShown ? 'toggle' : 'wake';
}

/** The overlay stays up while the timeline or the events are up on a desktop and a phone held upright; floating, it fades with the dock. */
export function overlayPinned(layout: PanelLayout, panelUp: boolean): boolean {
  return panelUp && layout !== 'floating';
}

/** The panel comes up over this long and goes down over this long (`--sw-t-panel-in`, `--sw-t-panel-out`). */
export const PANEL_IN_MS = 260;
export const PANEL_OUT_MS = 180;

/** down: no dock. opening: the dock is coming up. up: the dock is in place. closing: the dock is going down. */
export type PanelPhase = 'down' | 'opening' | 'up' | 'closing';

/**
 * The panel over time. It comes up over `PANEL_IN_MS` and goes down over `PANEL_OUT_MS`, and under reduced motion
 * changes at once. Asked the other way while moving, it turns at once and takes its whole time again. Tell it what
 * is asked; it tells `changed` each new phase. The dock is in place in every phase but `down`.
 */
export class PanelMotion {
  private current: PanelPhase;
  private cancel?: () => void;
  private disposed = false;

  constructor(
    private readonly changed: (phase: PanelPhase) => void,
    up: boolean,
    private reducedMotion = false,
    private readonly clock: Clock = realClock,
  ) {
    this.current = up ? 'up' : 'down';
  }

  get phase(): PanelPhase { return this.current; }

  /** Whether the panel is asked to be up: up, or coming up. */
  get up(): boolean { return this.current === 'up' || this.current === 'opening'; }

  open(): void {
    if (this.disposed || this.up) return;
    this.go(this.reducedMotion ? 'up' : 'opening', 'up', PANEL_IN_MS);
  }

  close(): void {
    if (this.disposed || !this.up) return;
    this.go(this.reducedMotion ? 'down' : 'closing', 'down', PANEL_OUT_MS);
  }

  /** Under reduced motion from now on, a panel still moving ends its move at once. */
  setReducedMotion(reduced: boolean): void {
    if (this.disposed) return;
    this.reducedMotion = reduced;
    if (!reduced) return;
    if (this.current === 'opening') this.settle('up');
    else if (this.current === 'closing') this.settle('down');
  }

  dispose(): void {
    this.disposed = true;
    this.cancel?.();
    this.cancel = undefined;
  }

  /** A move is under way (for tests). */
  get moving(): boolean { return this.cancel !== undefined; }

  private go(next: PanelPhase, end: 'up' | 'down', ms: number): void {
    this.cancel?.();
    this.cancel = undefined;
    this.publish(next);
    if (next === end) return;
    this.cancel = this.clock.after(ms, () => {
      this.cancel = undefined;
      this.publish(end);
    });
  }

  private settle(end: 'up' | 'down'): void {
    this.cancel?.();
    this.cancel = undefined;
    this.publish(end);
  }

  private publish(phase: PanelPhase): void {
    if (phase === this.current) return;
    this.current = phase;
    this.changed(phase);
  }
}

/** Whether the address asks for the timeline: `panel=1` on this camera's route. */
export function panelInRoute(route: Route, cameraId: string): boolean {
  return route.screen === 'camera' && route.id === cameraId && route.query.panel === true;
}

/** The camera last switched to from one whose timeline was down, until its screen opens. */
let switchedDown: string | null = null;

/** The screen switching to `cameraId` says whether its own timeline was up. */
export function switchedWithPanel(cameraId: string, up: boolean) {
  switchedDown = up ? null : cameraId;
}

/**
 * Whether a camera opens with the timeline up: where the address asks for it, and always on a phone held upright, where
 * the space under the picture is free and the timeline is what people come for. Not for a camera switched to from one
 * whose timeline had been taken down: a switch keeps it as it is. Asked once, as the screen opens.
 */
export function panelOnOpening(route: Route, cameraId: string, phonePortrait: boolean): boolean {
  const down = switchedDown === cameraId;
  switchedDown = null;
  return panelInRoute(route, cameraId) || (phonePortrait && !down);
}

/** Whether the address asks for the events: `events=1` on this camera's route. */
export function eventsInRoute(route: Route, cameraId: string): boolean {
  return route.screen === 'camera' && route.id === cameraId && route.query.events === true;
}

/** The address with one of the two flags on or off, everything else in it kept, or null when the route is not a camera's. */
function addressWith(route: Route, flag: 'panel' | 'events', on: boolean): string | null {
  if (route.screen !== 'camera' || !isValidSegment(route.id)) return null;
  const query = { ...route.query };
  if (on) query[flag] = true;
  else delete query[flag];
  return formatRoute({ ...route, query });
}

/** The address with the timeline up or down, everything else in it kept (`t`, `ev`, `events` and anything unknown). */
export const addressWithPanel = (route: Route, up: boolean): string | null => addressWith(route, 'panel', up);
/** The address with the events shown or not, everything else in it kept. */
export const addressWithEvents = (route: Route, up: boolean): string | null => addressWith(route, 'events', up);
