// The play bar over a camera's picture while the timeline is off: what is in it, when it shows, where the clip is in time
// and whether it stops at its end. On a live picture it has Snapshot, Save and Send a link alone. Plain functions and one small class on a
// clock, so they are tested without a browser. The numbers and words are shared with the apps
// (`shared-fixtures/play-bar.json`). PlayBar.svelte draws it; the camera screen says what happens.
import type { Clock } from './grid-pictures';
import { MARK_CLASS_ORDER, type EventClass } from './timeline/events';

export const BAR_HEIGHT_PX = 46;
export const BAR_TOUCH_HEIGHT_PX = 52;
export const BAR_INSET_PX = 12;
export const BAR_CORNER_PX = 12;
export const BAR_MAX_WIDTH_PX = 760;
/** What the bar can do without goes (`barGivesUp`) before the line is shorter than this. */
export const BAR_MIN_LINE_PX = 80;
/** One press of an arrow key on the line, in seconds. */
export const BAR_KEY_STEP_S = 1;
export const BAR_WORDS = { play: 'Play', pause: 'Pause', again: 'Play again', line: 'Clip position', live: 'Go live', snapshot: 'Snapshot', save: 'Save', link: 'Send a link' } as const;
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

/** Whether the bar has a place on the picture, recorded or live: the timeline is off, and it is not for a still alone. */
export function barHere(on: { readonly timeline: boolean; readonly still: boolean }): boolean {
  return !on.timeline && !on.still;
}

export type BarPart = 'play' | 'time' | 'line' | 'length' | 'snapshot' | 'save' | 'link' | 'live';

/**
 * What is in the bar, in its order. `playable`: there is footage to play here. `clip`: an event was opened and its end is
 * known. `snapshot`, `save`, `link`: the timeline would have them for this person and this camera.
 */
export function barParts(on: {
  readonly recorded: boolean; readonly timeline: boolean; readonly playable: boolean; readonly clip: boolean;
  readonly snapshot: boolean; readonly save: boolean; readonly link?: boolean;
}): BarPart[] {
  if (on.timeline) return [];
  // Nothing to play: Go live stays alone, as the way back.
  if (on.recorded && !on.playable) return ['live'];
  const there: Record<BarPart, boolean> = {
    play: on.recorded, time: on.recorded && on.clip, line: on.recorded && on.clip, length: on.recorded && on.clip,
    snapshot: on.snapshot, save: on.save, link: on.link === true, live: on.recorded,
  };
  return (Object.keys(there) as BarPart[]).filter((part) => there[part]);
}

/** Whether a clip stops at its end: always in Events, in the camera view while the timeline is off. */
export const stopsAtEnd = (on: { readonly events: boolean; readonly timeline: boolean }): boolean => on.events || !on.timeline;

/** Whether play stops with the playhead `at` seconds into a clip of `length` seconds (null: no end yet). */
export function clipStops(on: { readonly events: boolean; readonly timeline: boolean; readonly at: number; readonly length: number | null }): boolean {
  return on.length !== null && on.at >= on.length && stopsAtEnd(on);
}

/** What the bar gives up when it is short of room, first to last: Go live's words, then two buttons the Save menu has as well, and on the smallest phones, for a long clip, its length. */
export const BAR_GIVES_UP = ['words', 'link', 'snapshot', 'length'] as const;
export type BarRoom = Readonly<Record<(typeof BAR_GIVES_UP)[number], number>>;

/** How many of those go for the line to keep `BAR_MIN_LINE_PX`, which has `linePx` with all of them there. `room`: what the line gains by each, 0 for one that is not in the bar. */
export function barGivesUp(linePx: number, room: BarRoom): number {
  let line = linePx, gone = 0;
  while (gone < BAR_GIVES_UP.length && line < BAR_MIN_LINE_PX) line += room[BAR_GIVES_UP[gone++]!];
  return gone;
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
  /** A button or a finger is down on the picture. */
  readonly pressed: boolean;
  /** What one of its buttons did is being said over it. */
  readonly message: boolean;
};
export const NOT_SHOWING: Showing = { over: false, tapped: false, untilMs: 0, keyUntilMs: 0, pressed: false, message: false };

/**
 * move: the mouse moved over the picture or the bar with no button held. leave: it left the picture. press: a button or
 * a finger went down on the picture, or a zoom with the wheel or a trackpad began. tap-on, tap-off: that finger tapped,
 * with the bar hidden or shown before. use: a control over the picture was pressed. key: a key did something to
 * playback. ended: a clip ended with no mouse about. release: that button or finger is up again. message, message-over:
 * a snapshot or a save is under way or said over the bar, and no longer.
 */
export type ShowingEvent = 'move' | 'leave' | 'press' | 'release' | 'tap-on' | 'tap-off' | 'use' | 'key' | 'ended' | 'message' | 'message-over';

export function showingAfter(was: Showing, event: ShowingEvent, nowMs: number): Showing {
  const untilMs = nowMs + BAR_IDLE_MS;
  switch (event) {
    case 'move': return { ...was, over: true, pressed: false, untilMs };
    case 'leave': return { ...was, over: false };
    case 'press': return { ...NOT_SHOWING, pressed: true };
    case 'release': return { ...was, pressed: false };
    case 'tap-off': return NOT_SHOWING;
    case 'tap-on': case 'ended': return { ...was, tapped: true, untilMs };
    case 'use': return { ...was, untilMs };
    case 'key': return { ...was, keyUntilMs: untilMs };
    case 'message': case 'message-over': return { ...was, message: event === 'message' };
  }
}

/**
 * `playing`: footage plays (not paused, not ended), or the picture is live. `held`: a drag on the bar, the keyboard's
 * focus in it, or its menu or that one's sheet open. `buttons`: it comes and goes with the buttons over the picture, which
 * show or don't: on a live picture under a finger (`touch`), and wherever a mouse is over the picture. Null where it has
 * its own time.
 */
export function barShows(showing: Showing, on: { readonly playing: boolean; readonly held: boolean; readonly buttons?: boolean | null; readonly touch?: boolean }, nowMs: number): boolean {
  if (on.held || showing.message || nowMs < showing.keyUntilMs) return true;
  if (on.buttons != null && on.touch) return on.buttons && !showing.pressed;
  if (on.buttons != null && showing.over) return on.buttons;
  return (showing.over || showing.tapped) && (!on.playing || nowMs < showing.untilMs);
}

/** Whether the bar shows, over time. Tell it what happens; it tells `changed`. */
export class BarShowing {
  private state = NOT_SHOWING;
  private playing = false;
  /** The picture it has a place on, or null. */
  private place: 'recorded' | 'live' | null = null;
  private buttons: boolean | null = null;
  private touch = false;
  private up = false;
  private cancel?: () => void;
  private point: { x: number; y: number } | null = null;

  constructor(private readonly clock: Clock, private readonly changed: (shown: boolean) => void, private readonly held: () => boolean) {}

  get shown(): boolean { return this.up; }

  tell(event: ShowingEvent): void {
    // A message keeps the bar up, and doesn't bring it up.
    if (event === 'message' && !this.up) return;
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

  /** Whether footage plays, and the bar's place, if any: when it loses it, what brought it up is over. */
  set(on: { readonly playing: boolean; readonly here: boolean; readonly live?: boolean; readonly buttons?: boolean | null; readonly touch?: boolean }): void {
    const place = on.here ? (on.live ? 'live' : 'recorded') : null;
    if (this.place && !place) this.state = { ...NOT_SHOWING, over: this.state.over };
    else if (this.place !== place) this.state = { ...this.state, tapped: false };
    // A finger that turned the timeline off, or opened the event, sees it with the buttons.
    if (place === 'recorded' && this.place !== place && on.touch) this.state = showingAfter(this.state, 'ended', this.clock.now());
    this.playing = on.playing;
    this.place = place;
    this.buttons = on.buttons ?? null;
    this.touch = on.touch ?? false;
    this.look();
  }

  /** What holds it (a drag, the focus) may have changed. */
  look(): void {
    this.cancel?.();
    this.cancel = undefined;
    const now = this.clock.now();
    const shown = barShows(this.state, { playing: this.playing, held: this.held(), buttons: this.buttons, touch: this.touch }, now);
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
