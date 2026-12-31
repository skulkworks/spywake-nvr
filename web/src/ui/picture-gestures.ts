// What the hands do to the camera picture's zoom, as a class with no DOM of its own, so it is
// tested without a browser. The camera screen gives it pointer, wheel and Safari gesture events (already in CSS
// pixels of the window) and the picture's box, and it tells the screen the zoom to show and the selection to draw.
// Taps are not its business: the screen's TapWatch tells a tap from a drag on the same events.
import {
  clampZoom, dragBy, isZoomed, pinchZoom, scrollBy, selectionBetween, wheelFactor, wheelPixels, zoomAround,
  takenAt, zoomToSelection, type BoxPoint, type PicturePart, type Selection, type Zoom,
} from './picture-zoom';

/** The picture's box on the screen, in CSS pixels of the window. */
export type PictureBox = { readonly left: number; readonly top: number; readonly width: number; readonly height: number };

export type GesturePointer = {
  readonly id: number;
  readonly x: number;
  readonly y: number;
  readonly kind: string;
  readonly button: number;
  /** The modifier that moves a zoomed picture by hand held: ⌘ on a Mac, Ctrl or ⌘ elsewhere (`pressModifiers`). */
  readonly modifier: boolean;
  /** A secondary click made with the main button (Ctrl-click on a Mac): no gesture and no tap. */
  readonly secondary?: boolean;
};

/** Whether this browser runs on Apple's systems, where Ctrl with the main button is a secondary click. */
export function applePlatform(nav: { platform?: string; userAgentData?: { platform?: string } } = navigator): boolean {
  return /mac|iphone|ipad|ipod/i.test(nav.userAgentData?.platform || nav.platform || '');
}

/**
 * A press's modifiers as the gestures read them: on a Mac ⌘ moves a zoomed picture and Ctrl with the main button is
 * a secondary click (the system's own right click); elsewhere Ctrl or ⌘ moves it.
 */
export function pressModifiers(event: { metaKey: boolean; ctrlKey: boolean; button: number }, apple: boolean) {
  return apple
    ? { modifier: event.metaKey, secondary: event.ctrlKey && event.button === 0 }
    : { modifier: event.ctrlKey || event.metaKey, secondary: false };
}

export type GestureWheel = {
  readonly x: number;
  readonly y: number;
  readonly dx: number;
  readonly dy: number;
  readonly mode: number;
  /** ⌘ or Ctrl held (a trackpad pinch comes with Ctrl). */
  readonly zoomKey: boolean;
  readonly shift: boolean;
};

export type GestureHost = {
  /** The picture's box now, or null while there is none. */
  box(): PictureBox | null;
  /** The zoom shown now, inside its limits. */
  zoom(): Zoom;
  /** The largest level now. */
  max(): number;
  /** The area the picture is in, as fractions of its box (`PicturePart`); left out, the box. */
  part?(): PicturePart | undefined;
  /** A new zoom, shown at once. */
  set(zoom: Zoom): void;
  /** The selection to draw, in CSS pixels from the box's top left, or null for none. */
  selection(selection: Selection | null): void;
  /** An outline is drawn on the picture (area-search.ts): one pointer's drag is for that, and neither selects nor moves. */
  drawing?(): boolean;
  /** A hand is moving the picture (for the cursor), or has stopped. */
  moving?(moving: boolean): void;
};

/** A finger moves this far, in CSS pixels, before it moves a zoomed picture (a tap's slop, `TAP_SLOP_PX`). */
export const TOUCH_MOVE_PX = 8;

type Press =
  | { kind: 'select'; id: number; start: BoxPoint; selection: Selection | null }
  | { kind: 'cancelled'; id: number }
  | { kind: 'hand'; id: number; last: { x: number; y: number } };
type Finger = { x: number; y: number; startX: number; startY: number };
type Pinch = { start: Zoom; from: BoxPoint; distance: number; ids: [number, number] };

export class PictureGestures {
  private press: Press | null = null;
  private readonly fingers = new Map<number, Finger>();
  private pinch: Pinch | null = null;
  /** The finger moving a zoomed picture, and where it was last. */
  private hand: { id: number; x: number; y: number } | null = null;
  private safari: { start: Zoom; at: BoxPoint } | null = null;

  constructor(private readonly host: GestureHost) {}

  /**
   * A selection is being dragged (Esc's first step cancels it): only once the press has moved past the selection's
   * threshold and the dashed selection shows; a press held still is not one yet.
   */
  get selecting(): boolean {
    return this.press?.kind === 'select' && this.press.selection !== null;
  }

  /** Any gesture is under way. */
  get busy(): boolean {
    return this.press !== null || this.fingers.size > 0 || this.safari !== null;
  }

  /**
   * A pointer went down on the picture (not on a control). True when a gesture takes it (the screen captures the
   * pointer then), false when it is left alone.
   */
  down(p: GesturePointer): boolean {
    if (p.kind === 'touch') return this.fingerDown(p);
    if (this.press || p.secondary) return false;
    const box = this.host.box();
    if (!box) return false;
    if (p.modifier && p.button === 0 && isZoomed(this.host.zoom())) {
      this.press = { kind: 'hand', id: p.id, last: { x: p.x, y: p.y } };
      this.host.moving?.(true);
      return true;
    }
    if (p.button !== 0 || p.modifier || this.host.drawing?.()) return false;
    const at = { x: p.x - box.left, y: p.y - box.top };
    // A zoomed picture reaches past its box at 1×, into the room beside it.
    const { w, h } = this.taken();
    const outside = (from: number, length: number, side: number) => Math.abs(from / length - 0.5) > Math.max(1, side) / 2;
    if (outside(at.x, box.width, w) || outside(at.y, box.height, h)) return false;
    this.press = { kind: 'select', id: p.id, start: at, selection: null };
    return true;
  }

  move(p: GesturePointer): void {
    if (p.kind === 'touch') {
      this.fingerMove(p);
      return;
    }
    const press = this.press;
    if (!press || press.id !== p.id) return;
    const box = this.host.box();
    if (!box) return;
    if (press.kind === 'hand') {
      const dx = (p.x - press.last.x) / box.width, dy = (p.y - press.last.y) / box.height;
      press.last = { x: p.x, y: p.y };
      this.host.set(dragBy(this.host.zoom(), dx, dy, this.host.max(), this.host.part?.()));
    } else if (press.kind === 'select') {
      const selection = selectionBetween(press.start, { x: p.x - box.left, y: p.y - box.top }, box.width, box.height, this.taken());
      if (selection || press.selection) {
        press.selection = selection;
        this.host.selection(selection);
      }
    }
  }

  up(p: GesturePointer): void {
    if (p.kind === 'touch') {
      this.fingerUp(p.id);
      return;
    }
    const press = this.press;
    if (!press || press.id !== p.id) return;
    this.move(p);
    this.press = null;
    if (press.kind === 'hand') {
      this.host.moving?.(false);
      return;
    }
    if (press.kind !== 'select' || !press.selection) return;
    this.host.selection(null);
    const box = this.host.box();
    const { left, top, width, height } = press.selection;
    if (!box || Math.max(width, height) <= 0) return;
    this.host.set(zoomToSelection(this.host.zoom(), {
      x0: left / box.width, y0: top / box.height, x1: (left + width) / box.width, y1: (top + height) / box.height,
    }, this.host.max(), this.host.part?.()));
  }

  /** The pointer was cancelled (or `id` absent: everything is). Nothing it did is committed past where it is. */
  cancel(id?: number): void {
    if (id === undefined || this.press?.id === id) {
      if (this.press?.kind === 'select' && this.press.selection) this.host.selection(null);
      if (this.press?.kind === 'hand') this.host.moving?.(false);
      this.press = null;
    }
    if (id === undefined) {
      this.fingers.clear();
      this.pinch = null;
      this.hand = null;
      this.safari = null;
    } else this.fingerUp(id);
  }

  /**
   * Esc: cancels a press that selects, whether its selection shows yet or it is held still before the threshold (true),
   * else does nothing (false). The release then does nothing.
   */
  escape(): boolean {
    const press = this.press;
    if (press?.kind !== 'select') return false;
    if (press.selection) this.host.selection(null);
    this.press = { kind: 'cancelled', id: press.id };
    return true;
  }

  /**
   * The wheel over the picture: with ⌘ or Ctrl (a trackpad pinch comes with Ctrl) it zooms around the pointer; plain,
   * it moves a zoomed picture (Shift turns an up-and-down wheel sideways) and leaves the whole picture alone. True when
   * it took the event (the screen then stops the page from scrolling or zooming).
   */
  wheel(w: GestureWheel): boolean {
    const box = this.host.box();
    if (!box) return false;
    const zoom = this.host.zoom();
    if (w.zoomKey) {
      // Safari sends its own gesture events for a pinch; a wheel during one is not counted twice.
      if (this.safari) return true;
      const at = this.boxPointInView(box, w.x, w.y);
      this.host.set(zoomAround(zoom, wheelFactor(wheelPixels(w.dy, w.mode, box.height)), at, this.host.max(), this.host.part?.()));
      return true;
    }
    if (!isZoomed(zoom)) return false;
    let dx = wheelPixels(w.dx, w.mode, box.width), dy = wheelPixels(w.dy, w.mode, box.height);
    if (w.shift && dx === 0) {
      dx = dy;
      dy = 0;
    }
    this.host.set(scrollBy(zoom, dx, dy, box.width, box.height, this.host.max(), this.host.part?.()));
    return true;
  }

  /**
   * Safari's pinch (`gesturestart`), at a point of the window. On a touch screen Safari sends these as well as the
   * fingers' pointer events, which already zoom: then they are left alone.
   */
  gestureStart(x: number, y: number): boolean {
    const box = this.host.box();
    if (!box || this.fingers.size > 0) return false;
    this.safari = { start: this.host.zoom(), at: this.boxPointInView(box, x, y) };
    return true;
  }

  /** Safari's pinch moving (`gesturechange`): `scale` since it started. */
  gestureChange(scale: number): boolean {
    if (!this.safari) return false;
    this.host.set(pinchZoom(this.safari.start, scale, this.safari.at, this.safari.at, this.host.max(), this.host.part?.()));
    return true;
  }

  gestureEnd(): void {
    this.safari = null;
  }

  private fingerDown(p: GesturePointer): boolean {
    this.fingers.set(p.id, { x: p.x, y: p.y, startX: p.x, startY: p.y });
    if (this.fingers.size === 2) {
      this.hand = null;
      this.startPinch();
    }
    return true;
  }

  private fingerMove(p: GesturePointer): void {
    const finger = this.fingers.get(p.id);
    if (!finger) return;
    finger.x = p.x;
    finger.y = p.y;
    const box = this.host.box();
    if (!box) return;
    const pinch = this.pinch;
    if (pinch) {
      if (!pinch.ids.includes(p.id)) return;
      const [a, b] = pinch.ids.map((id) => this.fingers.get(id)!);
      const distance = Math.hypot(a.x - b.x, a.y - b.y);
      const to = this.boxPoint(box, (a.x + b.x) / 2, (a.y + b.y) / 2);
      this.host.set(pinchZoom(pinch.start, pinch.distance > 0 ? distance / pinch.distance : 1, pinch.from, to, this.host.max(), this.host.part?.()));
      return;
    }
    if (this.fingers.size !== 1 || !isZoomed(this.host.zoom()) || this.host.drawing?.()) return;
    if (!this.hand) {
      if (Math.hypot(p.x - finger.startX, p.y - finger.startY) <= TOUCH_MOVE_PX) return;
      this.hand = { id: p.id, x: finger.startX, y: finger.startY };
    }
    if (this.hand.id !== p.id) return;
    const dx = (p.x - this.hand.x) / box.width, dy = (p.y - this.hand.y) / box.height;
    this.hand = { id: p.id, x: p.x, y: p.y };
    this.host.set(dragBy(this.host.zoom(), dx, dy, this.host.max(), this.host.part?.()));
  }

  private fingerUp(id: number): void {
    if (!this.fingers.delete(id)) return;
    if (this.hand?.id === id) this.hand = null;
    if (this.pinch?.ids.includes(id)) {
      this.pinch = null;
      if (this.fingers.size >= 2) this.startPinch();
      else if (this.fingers.size === 1) {
        // The finger left on the glass carries on moving the picture from where it is, with no slop to cross again.
        const [[rest, finger]] = this.fingers;
        this.hand = { id: rest, x: finger.x, y: finger.y };
      }
    }
  }

  private startPinch(): void {
    const box = this.host.box();
    const [[ia, a], [ib, b]] = [...this.fingers].slice(0, 2);
    if (!box) return;
    this.pinch = {
      start: clampZoom(this.host.zoom(), this.host.max(), this.host.part?.()),
      from: this.boxPoint(box, (a.x + b.x) / 2, (a.y + b.y) / 2),
      distance: Math.hypot(a.x - b.x, a.y - b.y),
      ids: [ia, ib],
    };
  }

  private taken(): PicturePart {
    return takenAt(this.host.part?.() ?? { w: 1, h: 1 }, this.host.zoom().level);
  }

  /** Kept to the picture as it shows now. */
  private boxPointInView(box: PictureBox, x: number, y: number): BoxPoint {
    const { w, h } = this.taken(), at = this.boxPoint(box, x, y);
    const kept = (value: number, side: number) => {
      const past = Math.max(0, side - 1) / 2;
      return Math.min(1 + past, Math.max(-past, Number.isFinite(value) ? value : 0.5));
    };
    return { x: kept(at.x, w), y: kept(at.y, h) };
  }

  private boxPoint(box: PictureBox, x: number, y: number): BoxPoint {
    return { x: (x - box.left) / box.width, y: (y - box.top) / box.height };
  }
}
