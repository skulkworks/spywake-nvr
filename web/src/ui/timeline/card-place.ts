/**
 * Where the preview card goes and when it shows ("The preview card keeps one size"):
 * plain functions and small state machines with no DOM in them, so they can be tested as tables. PreviewTrack.svelte
 * feeds them the gestures' reports, the clock and animation frames.
 */

import type { PreviewCardData } from './card';

/** The two sizes of the card; the phone landscape overlay picks the compact one. Their boxes are tokens in tokens.css. */
export type CardSize = 'normal' | 'compact';

/**
 * What the card's `picture` snippet is given. `frameTimeUs` is the time of the frame the picture slot is showing, and
 * null whenever the slot shows anything else (a message, the spinner) or nothing has been shown yet; `up`
 * says whether the card is up; `size` is the card's size, which sets the slot's (172 × 97, or 144 × 81 compact).
 */
export interface CardPicture {
  readonly frameTimeUs: number | null;
  readonly up: boolean;
  readonly size: CardSize;
  /** The card has a class's icon where its picture goes, which already says that there is none. */
  readonly icon?: true;
  /**
   * The slot shows a stored still over a gap: its time, or null while the first is on its way; undefined for
   * anything else. The snippet draws the still then, not the frame.
   */
  readonly stillUs?: number | null;
}

/** The snippet's input for what the model says the slot shows. */
export function cardPicture(picture: PreviewCardData['picture'], up: boolean, size: CardSize, icon = false): CardPicture {
  if (picture.kind === 'still') return { frameTimeUs: null, up, size, stillUs: picture.stillUs };
  return { frameTimeUs: picture.kind === 'frame' ? picture.frameTimeUs : null, up, size, ...(icon ? { icon } : {}) };
}

/** A mouse must rest this long on the track before the card shows ("Picking and opening events"). */
export const CARD_HOVER_REST_MS = 120;

/**
 * The card's left edge, in CSS pixels from the track's left edge, for a card `cardWidth` wide centred over `anchorX`
 * and kept inside a track `trackWidth` wide by half its own width. A track narrower than the card centres it on the
 * track, overhanging both ends equally.
 */
export function cardLeft(anchorX: number, trackWidth: number, cardWidth: number): number {
  if (trackWidth <= cardWidth) return (trackWidth - cardWidth) / 2;
  const half = cardWidth / 2;
  return Math.min(Math.max(anchorX, half), trackWidth - half) - half;
}

/**
 * The rest before a hovering mouse shows the card. The card shows once the pointer has stayed at one x for
 * CARD_HOVER_REST_MS; after that it follows the pointer without delay until the hover ends. A new time under a pointer
 * that has not moved (the view or now moving under it) is not movement.
 */
export class HoverRest {
  private x: number | null = null;
  private due: number | null = null;
  private up = false;

  /** True once the pointer has rested, until the hover ends. */
  get shown(): boolean {
    return this.up;
  }

  /** When `timer` must be called, or null when nothing is waiting. */
  get dueAtMs(): number | null {
    return this.due;
  }

  /** The hovering pointer is at `x` at time `t` (milliseconds). */
  move(x: number, t: number): void {
    if (x === this.x) return;
    this.x = x;
    if (!this.up) this.due = t + CARD_HOVER_REST_MS;
  }

  /** The timer at `t`. */
  timer(t: number): void {
    if (this.due !== null && t >= this.due) {
      this.due = null;
      this.up = true;
    }
  }

  /** The hover is over: the next one waits for a rest again. */
  end(): void {
    this.x = null;
    this.due = null;
    this.up = false;
  }
}

/**
 * Lets a value through at most once an animation frame. Each offer comes with the id of the frame it is offered in
 * (the document timeline's current time, which every callback and event between two frames shares): a value offered
 * in a frame that has had nothing applied yet is applied at once; one offered in a frame that already has is kept, and
 * only the newest kept value is applied at the next animation frame whose id has had nothing applied, unless a value
 * applied at once there replaces it. So no frame id ever has two values applied, whichever of several frame callbacks
 * runs first. A value `immediate` picks (taking the card down) is applied at once whatever the frame, and drops
 * anything kept: it waits for no frame, so it holds in a tab that runs no animation frames. Nothing is asked for while
 * nothing is kept, so a follower that stops moving stops asking for frames.
 */
export class FrameGate<T> {
  private pending: { value: T } | null = null;
  private appliedIn: unknown = undefined;

  constructor(
    private readonly apply: (value: T) => void,
    private readonly immediate: (value: T) => boolean = () => false,
  ) {}

  /** True while a value is kept for the next animation frame. */
  get wantsFrame(): boolean {
    return this.pending !== null;
  }

  offer(value: T, frameId: unknown): void {
    if (this.immediate(value)) {
      this.pending = null;
      this.apply(value);
      return;
    }
    if (frameId !== this.appliedIn || frameId === undefined) {
      this.pending = null;
      this.appliedIn = frameId;
      this.apply(value);
      return;
    }
    this.pending = { value };
  }

  /**
   * An animation frame, with its id: applies the newest value kept, if any, unless something was already applied
   * with this id (an offer that came first in the same frame); then the value waits for the next frame.
   */
  frame(frameId: unknown): void {
    const p = this.pending;
    if (!p) return;
    if (frameId !== undefined && frameId === this.appliedIn) return;
    this.pending = null;
    this.appliedIn = frameId;
    this.apply(p.value);
  }

  /** Drops anything kept (the follower is going away). */
  reset(): void {
    this.pending = null;
    this.appliedIn = undefined;
  }
}
