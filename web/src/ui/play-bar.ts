// The play bar over a camera's recorded picture while the timeline is off: when it is there,
// when it shows, where the clip is in time and whether it stops at its end. Plain functions and one small class on a
// clock, so they are tested without a browser. The numbers and words are shared with the apps
// (`shared-fixtures/play-bar.json`). PlayBar.svelte draws it; the camera screen says what happens.
import type { Clock } from './grid-pictures';
import { MARK_CLASS_ORDER, type EventClass } from './timeline/events';

export const BAR_HEIGHT_PX = 46;
export const BAR_TOUCH_HEIGHT_PX = 52;
export const BAR_INSET_PX = 12;
export const BAR_CORNER_PX = 12;
export const BAR_MAX_WIDTH_PX = 760;
/** Go live gives up its words before the line is shorter than this. */
export const BAR_MIN_LINE_PX = 80;
/** One press of an arrow key on the line, in seconds. */
export const BAR_KEY_STEP_S = 1;
export const BAR_WORDS = { play: 'Play', pause: 'Pause', again: 'Play again', line: 'Clip position', live: 'Go live' } as const;
/** While footage plays, the bar goes this long after the last movement, tap or key. */
export const BAR_IDLE_MS = 4_000;

/** Seconds as the bar writes them: "0:06", "10:05", "1:01:01". */
export function clipTime(seconds: number): string {
  const whole = Math.floor(Math.max(0, seconds));
  const two = (n: number) => String(n).padStart(2, '0');
  const hours = Math.floor(whole / 3_600), minutes = Math.floor(whole / 60) % 60;
  return hours > 0 ? `${hours}:${two(minutes)}:${two(whole % 60)}` : `${minutes}:${two(whole % 60)}`;
}

/** Where a clip of `length` seconds is with the playhead `at` seconds from its start. */
export function clipPosition(at: number, length: number): { readonly elapsed: number; readonly fraction: number; readonly value: string } {
  const elapsed = Math.min(length, Math.max(0, at));
  return { elapsed, fraction: length > 0 ? elapsed / length : 1, get value() { return `${clipTime(elapsed)} of ${clipTime(length)}`; } };
}

/** Whether the bar has a place on the picture: recorded footage on it and the timeline off, and never for a still alone. */
export function barHere(on: { readonly recorded: boolean; readonly timeline: boolean; readonly still: boolean }): boolean {
  return on.recorded && !on.timeline && !on.still;
}

/** Whether a clip stops at its end: always in Events, in the camera view while the timeline is off. */
export const stopsAtEnd = (on: { readonly events: boolean; readonly timeline: boolean }): boolean => on.events || !on.timeline;

/** Whether play stops with the playhead `at` seconds into a clip of `length` seconds (null: no end yet). */
export function clipStops(on: { readonly events: boolean; readonly timeline: boolean; readonly at: number; readonly length: number | null }): boolean {
  return on.length !== null && on.at >= on.length && stopsAtEnd(on);
}

/** Whether Go live keeps its words: without them the line may be longer, never shorter than `BAR_MIN_LINE_PX` for them. */
export function liveWordsFit(linePx: number, wordsPx: number, shown: boolean): boolean {
  return (shown ? linePx : linePx - wordsPx) >= BAR_MIN_LINE_PX;
}

/**
 * The playhead between two pictures' times, which come every 100 ms or so: `heardUs` at `heardMs`, playing on at
 * `rate`. It waits when nothing more is heard, and never steps back over what is only a late report.
 */
export function smoothUs(from: { readonly heardUs: number; readonly heardMs: number; readonly nowMs: number; readonly rate: number; readonly drawnUs: number }): number {
  const { heardUs, heardMs, nowMs, rate, drawnUs } = from;
  const at = heardUs + Math.min(250, Math.max(0, nowMs - heardMs)) * 1_000 * rate;
  return drawnUs > at && drawnUs - at < 500_000 * rate ? drawnUs : at;
}

/** The colour an event of these classes has on the timeline. */
export function clipColour(classes: readonly EventClass[]): string {
  const cls = MARK_CLASS_ORDER.find((each) => classes.includes(each)) ?? (classes.includes('motion') ? 'motion' : 'unknown');
  return `var(--sw-${cls.replace('_', '-')})`;
}

// The clip -------------------------------------------------------------------------------------------------------------

/** The event opened, all of a group's together, for as long as the playhead is in it. */
export type Clip = {
  readonly id: string;
  readonly startUs: number;
  /** Null while it is still going on. */
  readonly endUs: number | null;
  /** Where opening it began, which is where Play again begins. */
  readonly openUs: number;
  readonly classes: readonly EventClass[];
};
type ClipBounds = { readonly startUs: number; readonly endUs: number | null; readonly active?: boolean };

const SEC_US = 1_000_000;
/** An event of no length is a second long, as on the timeline. */
const endOf = (bounds: ClipBounds) => (bounds.active || bounds.endUs === null ? null : Math.max(bounds.endUs, bounds.startUs + SEC_US));

export function openClip(id: string, bounds: ClipBounds, openUs: number, classes: readonly EventClass[] = []): Clip {
  return { id, startUs: bounds.startUs, endUs: endOf(bounds), openUs, classes };
}

/** The clip as its event is known now (it ended, or is one of a group): the same one when nothing changed. */
export function clipWith(clip: Clip, bounds: ClipBounds): Clip {
  const endUs = endOf(bounds);
  return clip.startUs === bounds.startUs && clip.endUs === endUs ? clip : { ...clip, startUs: bounds.startUs, endUs };
}

/** The picture an event opens on can be a little before its start; where only key pictures can be sought, further. */
const ASKED_LEAD_US = 3 * SEC_US;
const SHOWN_LEAD_US = 10 * SEC_US;

/** Whether the playhead at `atUs` is out of the clip; `asked` for a time being sought, not yet a picture's. */
export function outOfClip(clip: Clip, atUs: number, asked: boolean): boolean {
  return atUs < clip.startUs - (asked ? ASKED_LEAD_US : SHOWN_LEAD_US) || (clip.endUs !== null && atUs >= clip.endUs);
}

// When it shows --------------------------------------------------------------------------------------------------------

/** What brought the bar up. Times are the clock's, in milliseconds. */
export type Showing = {
  /** The mouse is over the picture and has moved there since the last click or gesture. */
  readonly over: boolean;
  /** A tap showed it, or a clip ended under a finger. */
  readonly tapped: boolean;
  /** While footage plays, those two last until then. */
  readonly untilMs: number;
  /** A key that did something to playback shows it until then, wherever the pointer is. */
  readonly keyUntilMs: number;
};
export const NOT_SHOWING: Showing = { over: false, tapped: false, untilMs: 0, keyUntilMs: 0 };

/**
 * move: the mouse moved over the picture or the bar with no button held. leave: it left the picture. press: a button or
 * a finger went down on the picture, or a zoom with the wheel or a trackpad began. tap-on, tap-off: that finger tapped,
 * with the bar hidden or shown before. use: a control over the picture was pressed. key: a key did something to
 * playback. ended: a clip ended with no mouse about.
 */
export type ShowingEvent = 'move' | 'leave' | 'press' | 'tap-on' | 'tap-off' | 'use' | 'key' | 'ended';

export function showingAfter(was: Showing, event: ShowingEvent, nowMs: number): Showing {
  const untilMs = nowMs + BAR_IDLE_MS;
  switch (event) {
    case 'move': return { ...was, over: true, untilMs };
    case 'leave': return { ...was, over: false };
    case 'press': case 'tap-off': return NOT_SHOWING;
    case 'tap-on': case 'ended': return { ...was, tapped: true, untilMs };
    case 'use': return { ...was, untilMs };
    case 'key': return { ...was, keyUntilMs: untilMs };
  }
}

/** `playing`: footage plays (not paused, not ended). `held`: a drag on the bar, or the keyboard's focus in it. */
export function barShows(showing: Showing, on: { readonly playing: boolean; readonly held: boolean }, nowMs: number): boolean {
  return on.held || nowMs < showing.keyUntilMs || ((showing.over || showing.tapped) && (!on.playing || nowMs < showing.untilMs));
}

/** Whether the bar shows, over time. Tell it what happens; it tells `changed`. */
export class BarShowing {
  private state = NOT_SHOWING;
  private playing = false;
  private here = false;
  private up = false;
  private cancel?: () => void;
  private point: { x: number; y: number } | null = null;

  constructor(private readonly clock: Clock, private readonly changed: (shown: boolean) => void, private readonly held: () => boolean) {}

  get shown(): boolean { return this.up; }

  tell(event: ShowingEvent): void {
    this.state = showingAfter(this.state, event, this.clock.now());
    this.look();
  }

  /** The mouse at a point with no button held: only a real movement counts, not the one a browser reports for a page that changed under it. */
  move(x: number, y: number): void {
    if (this.point?.x === x && this.point.y === y) return;
    this.point = { x, y };
    this.tell('move');
  }

  /** The mouse is at this point as its button goes down or comes up. */
  at(x: number, y: number): void { this.point = { x, y }; }

  /** Whether footage plays, and whether the bar has a place at all: when it loses it, what brought it up is over. */
  set(on: { readonly playing: boolean; readonly here: boolean; readonly touch?: boolean }): void {
    if (this.here && !on.here) this.state = { ...NOT_SHOWING, over: this.state.over };
    // A finger that turned the timeline off, or opened the event, sees it with the buttons.
    if (!this.here && on.here && on.touch) this.state = showingAfter(this.state, 'ended', this.clock.now());
    this.playing = on.playing;
    this.here = on.here;
    this.look();
  }

  /** What holds it (a drag, the focus) may have changed. */
  look(): void {
    this.cancel?.();
    this.cancel = undefined;
    const now = this.clock.now();
    const shown = barShows(this.state, { playing: this.playing, held: this.held() }, now);
    const next = [this.state.keyUntilMs, this.state.untilMs].filter((at) => at > now);
    if (shown && next.length > 0) {
      this.cancel = this.clock.after(Math.min(...next) - now, () => {
        this.cancel = undefined;
        this.look();
      });
    }
    if (shown === this.up) return;
    this.up = shown;
    this.changed(shown);
  }

  dispose(): void {
    this.cancel?.();
    this.cancel = undefined;
  }
}
