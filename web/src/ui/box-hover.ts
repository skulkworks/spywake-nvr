// The box under a mouse or pen on the camera screen's picture: it is drawn with a
// 10 % fill and its full label, and the pointer shows it can be pressed. The media worker knows where it drew each
// box, so the point is asked of it, at most once per animation frame (the latest point wins), and again every
// `RECHECK_MS` while the pointer rests, since boxes move under a still pointer. One hit is out at a time:
// a point that comes while one is out is asked when its answer comes. A reply is applied only while the view
// it came from is still the one drawing boxes; the screen also calls `redrawn` when the view that
// draws boxes changes (a still between events taking over, another lane), so a resting pointer is asked about again.
// Plain TypeScript.
import { boxTier, HIT_UNANSWERED, sharedNow, type BoxFocus, type BoxHit, type HitAnswer } from '../lib/sw/box-paint';

/** What decides whether the renderer draws any box on the camera screen's picture. */
export type BoxesDrawnInput = {
  /** The Boxes switch. */
  readonly on: boolean;
  /** At least one class is on (People, Vehicles, Animals, Other). */
  readonly classes: boolean;
  /** The whole picture's drawn width in CSS px: the picture's box times the zoom level. */
  readonly drawnWidth: number;
  /** Recorded playback that sends key pictures only (faster than 4×), where no box is drawn. */
  readonly keyPicturesOnly: boolean;
};

/**
 * Whether the renderer draws boxes on the picture, so that a press or a hover is worth asking the media worker about:
 * the same rules the worker paints by, a tier (320 CSS px) included.
 */
export function boxesDrawable(input: BoxesDrawnInput): boolean {
  return input.on && input.classes && boxTier(input.drawnWidth) !== null && !input.keyPicturesOnly;
}

/** The view on screen as the hover uses it: which box a point is on, and the box to draw focused. */
export type BoxLane = {
  /** What a press at `x`, `y` (fractions of the picture's box) made at `at` (`sharedNow`'s clock) is on. */
  hit(x: number, y: number, touch: boolean, at: number | null): Promise<HitAnswer>;
  setFocus(focus: BoxFocus | null): void;
};

/** How often the box under a resting pointer is asked again. */
export const RECHECK_MS = 250;

export type BoxHoverOptions = {
  /** The view on screen that draws boxes now, or null (boxes off, no detection, no picture). */
  lane(): BoxLane | null;
  /** Told when the pointer comes onto a box or leaves every box. */
  changed(over: boolean): void;
  /** Runs `run` at the next animation frame; returns what cancels it. */
  frame?(run: () => void): () => void;
  /** Runs `run` after `ms`; returns what cancels it. */
  after?(ms: number, run: () => void): () => void;
  /** The clock a question is stamped with (`sharedNow`). */
  now?(): number;
};

export class BoxHover {
  private point: { x: number; y: number } | null = null;
  private cancelFrame: (() => void) | null = null;
  private cancelRecheck: (() => void) | null = null;
  private asking = 0;
  /** A hit is out; `again`: a newer point came meanwhile. */
  private out = false;
  private again = false;
  private focused: { lane: BoxLane; identity: string } | null = null;
  private over = false;
  private disposed = false;
  private readonly frame: (run: () => void) => () => void;
  private readonly after: (ms: number, run: () => void) => () => void;

  constructor(private readonly options: BoxHoverOptions) {
    this.frame = options.frame ?? ((run) => { const id = requestAnimationFrame(run); return () => cancelAnimationFrame(id); });
    this.after = options.after ?? ((ms, run) => { const id = setTimeout(run, ms); return () => clearTimeout(id); });
  }

  /** The pointer at `x`, `y` (fractions of the picture's box), with no button down. */
  move(x: number, y: number) {
    if (this.disposed) return;
    this.point = { x, y };
    this.cancelFrame ??= this.frame(() => {
      this.cancelFrame = null;
      this.ask();
    });
  }

  /** The pointer left the picture, a button went down, or boxes went away: no box is focused. */
  leave() {
    this.point = null;
    this.again = false;
    this.asking++;
    this.cancelFrame?.();
    this.cancelFrame = null;
    this.cancelRecheck?.();
    this.cancelRecheck = null;
    this.focus(null, null);
  }

  /**
   * What is drawn changed under the pointer (another view, another lane, the box settings): no box is focused and a
   * reply on its way is dropped, and the view on screen now is asked about the pointer, which may rest and never move.
   */
  redrawn() {
    const point = this.point;
    this.leave();
    if (point) this.move(point.x, point.y);
  }

  dispose() {
    this.leave();
    this.disposed = true;
  }

  private ask() {
    const point = this.point;
    const lane = this.options.lane();
    if (!point || !lane) {
      this.focus(null, null);
      return;
    }
    if (this.out) {
      this.again = true;
      return;
    }
    this.out = true;
    this.again = false;
    const asked = ++this.asking;
    void lane.hit(point.x, point.y, false, (this.options.now ?? sharedNow)()).catch(() => HIT_UNANSWERED).then((answer) => {
      this.out = false;
      if (this.disposed) return;
      if (asked === this.asking) {
        // The view it came from no longer draws boxes here (a still took over, another lane): it is not applied.
        if (this.options.lane() !== lane) this.focus(null, null);
        else if (answer.kind !== 'unanswered') this.focus(lane, answer.kind === 'box' ? answer.hit : null);
      }
      this.cancelRecheck?.();
      this.cancelRecheck = null;
      if (!this.point) return;
      // A newer point came while this one was out: ask it now, with no resting wait.
      if (this.again) {
        if (!this.cancelFrame) this.ask();
        return;
      }
      this.cancelRecheck = this.after(RECHECK_MS, () => {
        this.cancelRecheck = null;
        if (this.point && !this.cancelFrame) this.ask();
      });
    });
  }

  private focus(lane: BoxLane | null, hit: BoxHit | null) {
    const before = this.focused;
    const next = lane && hit ? { lane, identity: hit.identity } : null;
    if (before && (!next || before.lane !== next.lane)) before.lane.setFocus(null);
    if (next && (!before || before.lane !== next.lane || before.identity !== next.identity)) next.lane.setFocus({ identity: next.identity, selected: false });
    this.focused = next;
    const over = next !== null;
    if (over !== this.over) {
      this.over = over;
      this.options.changed(over);
    }
  }
}
