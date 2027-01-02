// When the camera screen's overlay (the bar, back, name, state, stream, the tools) shows and when it fades: a small state
// machine on a clock, so it is tested without a browser. It fades after `OVERLAY_IDLE_MS` with no pointer movement, key
// press or touch, and returns on any of them. It never fades while the screen shows anything other than live pictures or,
// with the timeline down, recorded ones playing; while the panel holds it up (`pinned`: the panel up on a desktop or a
// phone held upright), while a gesture on the timeline is under way (`busy`), or while its controls are in use: the
// keyboard's focus or the pointer on one, or something one of them opened still open. When one of those ends, the idle
// time starts again. Only a tap off the play bar takes it away whatever holds it (`hide`).
//
// Whether the controls are in use is read from the page (`controlsInUse`), here and nowhere else, at the moment the
// overlay would fade: never remembered from an event. An element taken away while it had the focus, the pointer or a
// menu open sends no event to say so, and a flag waiting for one would hold the overlay up for good.
import { realClock, type Clock } from './grid-pictures';

/** The design's `--sw-t-idle-hide`. */
export const OVERLAY_IDLE_MS = 4_000;

export type OverlayHolds = {
  /**
   * The screen shows live pictures, or recorded ones playing with the timeline down; anything else (connecting,
   * offline, a missing camera, paused) keeps the overlay.
   */
  readonly live: boolean;
  /** The panel is up where the overlay stays with it (a desktop, a phone held upright). */
  readonly pinned?: boolean;
  /** A gesture on the timeline (a press, a drag, a glide, a pinch, a wheel pan) is under way. */
  readonly busy?: boolean;
};

/** The controls that show and fade together; on a phone held sideways the floating dock is one of them. */
const CONTROLS = '[data-camera-bar], .overlay, .dock';
/** What they open that is laid on the page's body: the camera list, the Boxes menu, the sound's panel, a phone's stream choice; and the talk bar. */
const LAYERS = '[data-switcher], [data-boxes-menu], [data-sound-menu], [data-stream-layer], [data-talk-bar]';

/**
 * Whether the person is using one of the screen's controls now: the keyboard's focus is on one that can be seen (a
 * focus put there by a click does not count), the pointer rests on one, or what one opened is open. `pointer` is false
 * after a touch: a finger rests on nothing, though the browser goes on calling what it last tapped hovered.
 */
export function controlsInUse(root: Element, pointer: boolean): boolean {
  const focused = root.ownerDocument.activeElement;
  if (focused && root.contains(focused) && focused.closest(CONTROLS) && !focused.closest('[inert]')
    && focused.matches(':focus-visible:not(:disabled)') && focused.getClientRects().length > 0) return true;
  if (pointer && root.querySelector(`:is(${CONTROLS}):hover`)) return true;
  return root.querySelector(`:is(${CONTROLS}, [data-play-bar]) [aria-expanded="true"]`) !== null || root.ownerDocument.querySelector(LAYERS) !== null;
}

/** A usable idle time: a finite number of milliseconds above 0. */
const usableIdle = (value: unknown): value is number => typeof value === 'number' && Number.isFinite(value) && value > 0;

/**
 * The idle time the camera screen uses, from its test switch (`window.swTestOverlayIdleMs`): the switch only when it
 * is a finite number above 0 and no more than the real idle time, which anything else means.
 */
export function overlayIdleMs(testSwitch: unknown): number {
  return usableIdle(testSwitch) && testSwitch <= OVERLAY_IDLE_MS ? testSwitch : OVERLAY_IDLE_MS;
}

/** Whether the overlay shows by what the screen itself is doing, `idleMs` after the last activity at `lastActivity`, seen at `now`. */
export function overlayShown(holds: OverlayHolds, now: number, lastActivity: number, idleMs = OVERLAY_IDLE_MS): boolean {
  return !holds.live || holds.pinned === true || holds.busy === true || now - lastActivity < idleMs;
}

export type OverlayView = {
  readonly shown: boolean;
  /** How it changes: a fade, or at once under `prefers-reduced-motion`. */
  readonly motion: 'fade' | 'none';
};

/** The overlay's state over time. Tell it what happens; it tells `changed` when what is drawn must change. */
export class OverlayIdle {
  private holds: OverlayHolds = { live: false, pinned: false, busy: false };
  private lastActivity: number;
  private cancel?: () => void;
  private view: OverlayView;
  private disposed = false;
  /** The controls were in use when last looked at: only for counting the idle time from the end of it. */
  private used = false;
  /** Taken away by a tap, whatever holds it, until the next activity or until play stops. */
  private away = false;
  private readonly idleMs: number;

  constructor(
    private readonly changed: (view: OverlayView) => void,
    reducedMotion = false,
    private readonly clock: Clock = realClock,
    idleMs: number = OVERLAY_IDLE_MS,
    /** Whether the overlay's controls are in use now (`controlsInUse`): asked each time it matters. */
    private readonly inUse: () => boolean = () => false,
  ) {
    // A time that is not finite or not above 0 would hide the overlay for good, or time out at once over and over:
    // refused, for the real idle time.
    this.idleMs = usableIdle(idleMs) ? idleMs : OVERLAY_IDLE_MS;
    this.lastActivity = clock.now();
    this.view = { shown: true, motion: reducedMotion ? 'none' : 'fade' };
  }

  get current(): OverlayView { return this.view; }

  /** Pointer movement, a key press or a touch: the overlay shows, and the idle time starts again. */
  activity() {
    if (this.disposed) return;
    this.lastActivity = this.clock.now();
    this.away = false;
    this.update();
  }

  /** A tap off the play bar: it goes at once, paused too. */
  hide() {
    if (this.disposed) return;
    this.away = true;
    this.update();
  }

  /** The focus has moved, or the controls have changed under it: controls in use show, and one let go starts the idle time again. */
  look() {
    if (this.disposed) return;
    const was = this.used;
    this.used = this.inUse();
    if (was || this.used) this.lastActivity = this.clock.now();
    if (this.used) this.away = false;
    this.update();
  }

  /** Something the screen does that holds the overlay up has changed. A hold that ends starts the idle time again. */
  set(change: Partial<OverlayHolds>) {
    if (this.disposed) return;
    const next = { ...this.holds, ...change };
    const released = (!this.holds.live && next.live)
      || (this.holds.pinned === true && !next.pinned) || (this.holds.busy === true && !next.busy);
    if (this.holds.live && !next.live) this.away = false;
    this.holds = next;
    if (released) this.lastActivity = this.clock.now();
    this.update();
  }

  setReducedMotion(reduced: boolean) {
    if (this.disposed) return;
    this.publish({ shown: this.view.shown, motion: reduced ? 'none' : 'fade' });
  }

  dispose() {
    this.disposed = true;
    this.stopTimer();
  }

  private stopTimer() {
    this.cancel?.();
    this.cancel = undefined;
  }

  private update() {
    if (this.away) {
      this.stopTimer();
      this.publish({ shown: false, motion: this.view.motion });
      return;
    }
    const now = this.clock.now();
    let shown = overlayShown(this.holds, now, this.lastActivity, this.idleMs);
    // About to fade: not while a control is in use. It is looked at again an idle time from now, since nothing may say
    // that it has been let go.
    if (!shown && this.view.shown && (this.used = this.inUse())) {
      this.lastActivity = now;
      shown = true;
    }
    // Only a countdown is ever pending: nothing runs while the screen itself keeps the overlay up or once it has faded.
    // A countdown already pending is kept as it is (pointer movement does not set a new timer each time): when it
    // runs, it looks again and waits out what is left.
    if (shown && this.holds.live && !this.holds.pinned && !this.holds.busy) {
      this.cancel ??= this.clock.after(Math.max(0, this.lastActivity + this.idleMs - now), () => {
        this.cancel = undefined;
        this.update();
      });
    } else this.stopTimer();
    this.publish({ shown, motion: this.view.motion });
  }

  private publish(view: OverlayView) {
    if (view.shown === this.view.shown && view.motion === this.view.motion) return;
    this.view = view;
    this.changed(view);
  }

  /** A countdown is pending (for tests). */
  get counting() { return this.cancel !== undefined; }
}

/**
 * What the state over a camera's picture is drawn as. A phone held upright has little room beside the name: Live, and
 * waiting to be, is an icon in its colour and a recording its time alone. Anything else keeps its word. The apps have
 * the same (`CameraStateBadge`).
 */
export function stateBadge(text: string, recorded: boolean, phonePortrait: boolean): 'icon' | 'time' | 'words' {
  if (!phonePortrait) return 'words';
  if (recorded) return 'time';
  return ['Live', 'Connecting', 'Waiting for pictures'].includes(text) ? 'icon' : 'words';
}
