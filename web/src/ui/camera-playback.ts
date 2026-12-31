// What the camera screen's picture plays: the live view, or the camera's recorded footage on one recorded lane
// of the main stream, moved by the timeline. Plain TypeScript, so its states are tested with a fake lane and clock.
//
// The states (`PlaybackKind`):
// - `live`: the live view is on screen, and asked for pictures.
// - `seeking`: a release (or Go to the oldest) asked the recorded lane for the picture at a time; the picture already
//   on screen stays, dimmed, and after LOADING_AFTER_MS the screen says what it is loading. A new drag cancels it.
// - `paused`: a recorded picture is on screen and stays (after a seek, a step, a pause).
// - `playing`: the recorded lane plays at 1×; the playhead and the status follow the picture on screen.
// - `gap`: in a gap: a seek landed in one (paused there; play goes on to the next footage), or play reached one (the
//   message shows for GAP_NOTICE_MS over the held picture, then play goes on). A gap that runs to the end of the lane's
//   range or past now has no next footage: the message says so and play does not start from it (Go live is the way
//   on); play that reaches one far from now pauses there, and near now follows into live.
// - `following`: play reached the newest recorded picture (its pictures carry `live_edge`) or came within
//   FOLLOW_NEAR_US of now; the live view is asked for pictures again, under the recorded one, and the screen turns
//   live at the first live picture later than the recorded picture on screen.
// - `before-oldest`: released before the oldest footage: a message and Go to the oldest; nothing is asked.
// - `failed`: the recorded lane stopped with an error; the message says it and Go live stays. A connection that fails is
//   no such error: a seek or a play is asked for again by itself (`askAgain`), and a picture that stands stays.
//
// Lanes for the camera's main stream: `live` one live lane; `seeking` from live, the live lane and the recorded one
// until the first recorded picture is on screen; `paused`, `playing`, `gap` one recorded lane (none while the server
// has closed it after a long pause; it opens again on the next action) and no live lane; `following` both, until the
// switch; Go live keeps the recorded picture on screen until the live view draws (at most LIVE_SWITCH_WAIT_MS), then
// closes the recorded lane. The lane's own engine reopens bindings after the idle close and across a binding's end;
// a lane that ends while playing far from now is played on from a new binding (or a new lane past its range), and
// pauses on its last picture when that brings nothing newer.
//
// A clip's end (`stopAt`): the lane itself stops play before the first picture at that time, so
// none after it is ever drawn. Until then play never follows into live, and a gap or an end of the recording that
// reaches past it is the clip's end too, with no message. `paused` then, and `stopped` is told.
import type { Direction } from '../lib/sw/api';
import type { PlaybackStatus } from '../lib/sw/playback';
import { MEDIA_LOST, MEDIA_TIMED_OUT } from '../lib/sw/retry';
import type { Clock } from './grid-pictures';
import { NOT_REACHED } from './link-status';
import { formatDayLabel, formatTime } from './timeline/timezone';

/** A seek pending this long says what it is loading. */
export const LOADING_AFTER_MS = 250;
/** How long play holds on the picture before a gap while the gap message shows. */
export const GAP_NOTICE_MS = 1_500;
/** A view opened to play a recording asks for no live pictures, unless nothing has been asked of it by then. */
export const LIVE_HOLD_MS = 4_000;
/** Go live leaves the recorded picture on screen until the live view draws, at most this long. */
export const LIVE_SWITCH_WAIT_MS = 3_000;
/**
 * A seek that lands this little before the next footage shows that picture, paused, as any other seek: a release at
 * the oldest footage's edge (where the track stops a drag) is a hair before its first picture.
 */
export const GAP_EDGE_US = 1_000_000;
/**
 * Playing at 1× or faster with the picture on screen this near the server's now follows into live, as reaching the
 * newest recorded picture does (the design's catching up). At 1× a play never gains on now, and Space while live
 * pauses 1.5 s back, so a tighter threshold would be reached only at the faster speeds; this lets a 1× play that is
 * close behind join live. The switch itself waits for the live lane's first key picture anyway.
 */
export const FOLLOW_NEAR_US = 3_000_000;
/** Without following bindings: a play that ends this near now turns live. */
export const ENDED_NEAR_NOW_US = 10_000_000;

/**
 * So long after a moment the recording has it, or never will: until then a gap there isn't the last word while the camera
 * records. The server says that a stream records until 5 s after its last picture.
 */
export const RECORDER_LAG_US = 10_000_000;
/** The wait before such a moment is asked for again. */
export const RECORDER_WAIT_MS = 1_000;

/** The waits before a recording is asked for again after its connection failed, the last one from then on. The same in the apps. */
export const ASK_AGAIN_MS = [500, 1_000, 2_000, 4_000, 5_000] as const;
/** How long the connection may be missed before the screen says so. */
export const LOST_WORDS_MS = 3_000;
/** So long after the lane was asked, a status can still be from before it. */
const ANSWER_MS = 300;
/** `PlaybackView.error` while the connection fails and is tried again. */
export const CONNECTION = 'connection';

const DAY_US = 86_400_000_000;

/**
 * The range a new recorded lane is made with, for a first request at `atUs`. The engine binds windows of `limitUs`
 * counted from the range's start, and binds the first window as it opens, so the range starts at the window holding
 * `atUs`. It ends after now by half a window (at most six days), so the window holding now reaches the range's end and
 * follows recording, and later times stay inside the range for that long; a release outside it makes a new lane.
 */
export function laneRange(atUs: number, nowUs: number, limitUs: number): { start_us: number; end_us: number } {
  const end = Math.round(nowUs) + Math.min(6 * DAY_US, Math.floor(limitUs / 2));
  const windows = Math.max(1, Math.ceil((end - Math.round(atUs)) / limitUs));
  return { start_us: end - windows * limitUs, end_us: end };
}

export type PlaybackMessage = {
  readonly kind: 'loading' | 'gap' | 'before-oldest' | 'failed';
  readonly headline: string;
  readonly detail: string;
};

/** What the picture area says in each state away from live, or null for nothing. */
export function playbackMessage(view: PlaybackView, nowUs: number, timeZone: string): PlaybackMessage | null {
  // The picture that was paused on is there, whatever the recording has.
  if (view.heldUs !== null) return null;
  if (view.error === CONNECTION) return { kind: 'failed', headline: NOT_REACHED, detail: 'Trying again…' };
  const at = (us: number) => formatTime(us, timeZone, true);
  switch (view.kind) {
    case 'seeking':
      return view.slow && view.seekUs !== null
        ? { kind: 'loading', headline: `Loading the picture at ${at(view.seekUs)}…`, detail: '' } : null;
    case 'gap': {
      const gap = view.gap;
      if (!gap) return null;
      let next = 'No later footage';
      if (gap.nextUs !== null) {
        const day = formatDayLabel(gap.nextUs, nowUs, timeZone);
        const sameDay = day === formatDayLabel(gap.atUs, nowUs, timeZone);
        next = `Next footage ${sameDay ? '' : `${day} `}${at(gap.nextUs)}${gap.playing ? '' : ' · press play'}`;
      }
      return { kind: 'gap', headline: `No recording at ${at(gap.atUs)}`, detail: next };
    }
    case 'before-oldest':
      return {
        kind: 'before-oldest', headline: 'Nothing this far back.',
        detail: view.oldestUs === null ? '' : `Oldest footage: ${formatDayLabel(view.oldestUs, nowUs, timeZone)} ${formatTime(view.oldestUs, timeZone)}.`,
      };
    case 'failed':
      return { kind: 'failed', headline: 'This recording could not be played.', detail: recordedClosedWords(view.error) };
    default:
      return null;
  }
}

/** A recorded lane's closing reason as the failed message says it: the camera disabled or removed, or the right to it taken away, in words, any other of the server's codes as one it couldn't open, and a sentence as it came. */
export function recordedClosedWords(reason: string): string {
  if (reason === 'disabled') return 'This camera was disabled.';
  if (reason === 'removed') return 'This camera was removed.';
  // Also for a person who may still watch it live.
  if (reason === 'forbidden') return 'You no longer have access to this camera’s recordings.';
  return reason.includes(' ') ? reason : 'The server couldn’t open it.';
}

export type PlaybackKind = 'live' | 'seeking' | 'paused' | 'playing' | 'gap' | 'following' | 'before-oldest' | 'failed';

export type PlaybackView = {
  readonly kind: PlaybackKind;
  /** The recorded lane wanted: a new number asks for a new canvas and lane, null for none. */
  readonly lane: number | null;
  /** The recorded canvas has this lane's picture and is on screen over the live one. */
  readonly recordedShown: boolean;
  /** The time of the recorded picture on screen, or null. */
  readonly pictureUs: number | null;
  /** Where the timeline's playhead stands in this state, or null while live. */
  readonly playheadUs: number | null;
  /** The time a seek is fetching, while seeking. */
  readonly seekUs: number | null;
  /** The seek has taken longer than LOADING_AFTER_MS. */
  readonly slow: boolean;
  /**
   * The gap at the playhead: the time in it, the next footage (null when not known) and whether play goes on; and for
   * the stills shown in it, the lane's exact gap [startUs, endUs) from the server's Gap notice and `id`, a new
   * number each time the playhead comes to a gap (a seek into one, or play reaching one).
   */
  readonly gap: {
    readonly atUs: number; readonly nextUs: number | null; readonly playing: boolean;
    readonly startUs?: number; readonly endUs?: number; readonly id?: number;
  } | null;
  /** The oldest footage, before it. */
  readonly oldestUs: number | null;
  /** Why it failed, or `CONNECTION` in any state that is waiting for its connection. */
  readonly error: string;
  /**
   * The time of the live picture that was paused on (`hold`), while that is what is on the screen: over the recorded one, which
   * may be there under it (`recordedShown`) and is what play, a step or a seek goes on from.
   */
  readonly heldUs: number | null;
};

/** The recorded lane as the controller uses it: ArchiveClient's transport and its status reports. */
export type RecordedLane = {
  /** The times the lane can be asked for; a release outside them makes a new lane. */
  readonly range: { readonly start_us: number; readonly end_us: number };
  /** The stream the lane plays (main or sub), when the screen chose one; a seek that needs the other makes a new lane. */
  readonly profile?: string;
  readonly status: PlaybackStatus;
  onStatus(listener: (status: PlaybackStatus) => void): () => void;
  /** Plays at `rate` quarters of normal speed (4 is 1×; above 16 the server sends key pictures only). */
  play(rate?: number): void;
  pause(): void;
  shortPause(): void;
  step(direction: Direction): void;
  /** `rate`: `play` at it follows once the picture is there, so the lane can have what comes after it on its way. */
  seek(at: number, rate?: number): void;
  /** The key picture nearest a time, for a drag on the play bar. */
  scrub?(at: number): void;
  /** Play stops by itself before the first picture at this time (`status.stopped`); null: nowhere. */
  stopAt?(at: number | null): void;
};

/** The screen's live view, as the controller needs it. */
export type LiveSide = {
  /** Asks for pictures (true) or pauses the view (false). */
  setInUse(inUse: boolean): void;
  /** Pictures drawn so far and the time of the last, or null before the view exists. */
  stats(): { readonly drawn: number; readonly lastPtsUs: number | null } | null;
};

export type PlaybackOptions = {
  live: LiveSide;
  clock: Clock;
  serverNowUs(): number;
  /** The view is opened for a recording (an event, a time): live pictures would only hold it up. */
  opensRecorded?: boolean;
  /** Told each time the view changes. */
  changed(view: PlaybackView): void;
  /** Told when the screen turns live by itself (caught up while following). */
  turnedLive(): void;
  /** Told when play comes to where nothing is recorded: until the time given, or at all for null (play has stopped). */
  ranOut?(untilUs: number | null): void;
  /** Told when play has stopped at the time given to `stopAt`, or where the recording ended before it. */
  stopped?(): void;
  /** Whether the sub stream's footage reaches a time, for a clip, or a moment ago, that main has none of. */
  subCovers?(timeUs: number): boolean;
  /** Whether any footage reaches a time as far as is known, so a gap found there a moment ago may still fill. */
  footageCovers?(timeUs: number): boolean;
  /**
   * The stream the footage at a time needs (main, else sub where only sub's footage reaches it, or where loaded
   * coverage marks a clip start sub-only or a real main run shorter than LATE_MAIN_US with sub covering): the one place
   * that decides, for every seek. Without it every lane is taken to fit.
   */
  streamAt?(timeUs: number, forClip?: boolean): string;
  /** Told each time a seek is sent to the recorded lane (counted for tests). */
  seekSent?(timeUs: number): void;
  /**
   * Told when a call moves the playhead: a release, jump or play from (any seek), a drag beginning, a step of a
   * picture, a move in a gap, Go live. The screen drops a [ or ] still being answered.
   */
  moved?(): void;
};

const LIVE: PlaybackView = {
  kind: 'live', lane: null, recordedShown: false, pictureUs: null, playheadUs: null, seekUs: null, slow: false,
  gap: null, oldestUs: null, error: '', heldUs: null,
};

/** Errors that are no error to the owner: the server closed a paused lane, or a binding ended. */
const quiet = (error: string) => error === '' || error === 'idle' || error === 'ended';

/** 1×, in the quarters the media session counts speed in. */
export const NORMAL_RATE = 4;

export class CameraPlayback {
  private state: PlaybackView = LIVE;
  /** The speed play uses, in quarters of normal speed (the speed menu, J K L). */
  private rate = NORMAL_RATE;
  private lanes = 0;
  private lane?: RecordedLane;
  private stopListening?: () => void;
  private queued?: (lane: RecordedLane) => void;
  private playAfterSeek = false;
  /** While seeking on an existing lane, ignore paused statuses whose lane-lifetime `positioned` count has not advanced. */
  private stalePositioned?: number;
  private errorAtSeek = '';
  private gapsSeen = 0;
  /** The last gap's `id`. */
  private gapIds = 0;
  /** Play from a paused gap: the end of that gap, whose Gap the server sends again as play crosses it. */
  private crossingTo?: number;
  /**
   * Playing, the lane ended far from now: the picture it ended on, and whether its new binding is still to answer. A
   * binding sees only the footage recorded before it opened when the server does not follow, so one opened now may
   * have more; one that ends again on the same picture has none, and play pauses there.
   */
  private reopened?: { fromUs: number; waiting: boolean };
  private liveDrawnAt = 0;
  private switching = false;
  private cancelLoading?: () => void;
  private cancelAgain?: () => void;
  /** Set while the lane waits to be asked again, with how often it failed and since when the connection has been missed. */
  private cancelRetry?: () => void;
  private losses = 0;
  private refusals = 0;
  private lostAt?: number;
  private askedAt = -Infinity;
  private cancelGap?: () => void;
  private cancelSwitch?: () => void;
  private cancelHold?: () => void;
  private liveInUse = true;
  private disposed = false;
  private wanted?: string;
  /** The clip start that main turned out to have nothing at, asked of sub instead. */
  private subAt: number | null = null;
  /** Where play stops, and the lane's `positioned` count of a stop already told. */
  private stopUs: number | null = null;
  private stopTold = -1;
  /** Asked to play from a moment where nothing may be recorded: then it stands there. */
  private staysInGap = false;
  /** A drag on the play bar's line: whether it plays on afterwards. */
  private dragging: { readonly plays: boolean } | null = null;

  constructor(private readonly options: PlaybackOptions) {
    if (!options.opensRecorded) return;
    this.useLive(false);
    this.cancelHold = options.clock.after(LIVE_HOLD_MS, () => this.nothingToOpen());
  }

  /** What the view was opened for isn't there (`opensRecorded`): it is live after all. */
  nothingToOpen() {
    if (!this.cancelHold) return;
    this.cancelHold();
    this.cancelHold = undefined;
    if (this.state.kind === 'live') this.useLive(true);
  }

  get view(): PlaybackView { return this.state; }
  /** The speed play uses, in quarters of normal speed. */
  get speed(): number { return this.rate; }
  /** Timers pending: the loading message, the gap message and the switch to live. */
  get timers(): number { return (this.cancelLoading ? 1 : 0) + (this.cancelGap ? 1 : 0) + (this.cancelSwitch ? 1 : 0); }
  get usesLive(): boolean { return this.liveInUse; }
  /** The recorded lane's last status, or null with no lane: for the screen's readout. */
  get laneStatus(): PlaybackStatus | null { return this.lane?.status ?? null; }
  /** The stream the lane asked for (by a new `lane` number) is to play, when `streamAt` is given. */
  get wantedStream(): string | undefined { return this.wanted; }

  /** The playhead let go at a recorded time (or a jump to one). Before the oldest footage nothing is asked. */
  release(timeUs: number, oldestUs: number | null, forClip = false, plays = false) {
    if (this.disposed) return;
    this.options.moved?.();
    this.endSwitch();
    this.stopGapNotice();
    if (oldestUs !== null && timeUs < oldestUs) {
      this.stopLoading();
      // Nothing more is asked: a seek still to be sent is dropped, and one pending is paused behind (as a drag does).
      if (this.isPlaying || this.state.kind === 'seeking') this.lane?.pause();
      this.queued = undefined;
      this.playAfterSeek = false;
      this.stalePositioned = undefined;
      this.set({ kind: 'before-oldest', playheadUs: timeUs, seekUs: null, slow: false, gap: null, oldestUs, error: '' });
      this.useLive(!this.state.recordedShown);
      return;
    }
    this.playAfterSeek = plays;
    this.staysInGap = false;
    this.set({ heldUs: null });
    this.subAt = null;
    this.stalePositioned = this.lane ? this.lane.status.positioned : undefined;
    this.errorAtSeek = this.lane?.status.error ?? '';
    this.set({ kind: 'seeking', playheadUs: timeUs, seekUs: timeUs, slow: false, gap: null, oldestUs: null, error: '' });
    this.withLane(timeUs, (lane) => {
      this.options.seekSent?.(timeUs);
      lane.seek(timeUs, this.playAfterSeek ? this.rate : undefined);
    }, forClip);
    this.stopLoading();
    this.asked();
    this.cancelLoading = this.options.clock.after(LOADING_AFTER_MS, () => {
      this.cancelLoading = undefined;
      if (this.state.kind === 'seeking') this.set({ slow: true });
    });
  }

  /**
   * Paused on the live picture of `timeUs`, which stays on the screen for as long as the pause lasts: the main stream's, where
   * the recording has only the small one of that moment, or nothing. The recording is found there all the same.
   */
  hold(timeUs: number, oldestUs: number | null) {
    this.release(timeUs, oldestUs);
    if (this.state.kind !== 'seeking') return;
    this.useLive(false);
    this.set({ heldUs: timeUs });
  }

  /** The live picture that was paused on is gone from the screen: the recorded one is shown. */
  letGo() {
    this.set({ heldUs: null });
  }

  /**
   * Seeks to the event's first available picture (no padding) and plays once its picture lands: picking an event
   * from the list or a track mark. When `timeUs < oldestUs`, an event that runs on into kept footage (`endUs === null`
   * for active, or `endUs > oldestUs`) plays from `oldestUs`; one that ended at or before `oldestUs` enters
   * `before-oldest` and does not play.
   */
  playFrom(timeUs: number, oldestUs: number | null, endUs?: number | null) {
    const startUs = oldestUs !== null && timeUs < oldestUs && (endUs === null || (endUs !== undefined && endUs > oldestUs))
      ? oldestUs
      : timeUs;
    this.release(startUs, oldestUs, true, true);
  }

  /** Plays from a moment, or stands there and says that nothing is recorded: what comes next has nothing to do with it. */
  playAt(timeUs: number, oldestUs: number | null) {
    this.release(timeUs, oldestUs, true, true);
    this.staysInGap = true;
  }

  /**
   * A jump (the 30 s buttons, their hold menu, the day control and calendar, the keys): seeks there as a release does,
   * and goes on playing from there when it was playing.
   */
  jump(timeUs: number, oldestUs: number | null) {
    const playing = this.willPlay;
    this.release(timeUs, oldestUs, playing, playing);
  }

  /**
   * A new speed (the speed menu, J K L). Playing, play goes on at it; paused on a recorded picture, play starts at it
   * (choosing a speed is asking to play); anywhere else it is kept for the next play.
   */
  setSpeed(rate: number) {
    if (!(rate > 0)) return;
    const changed = rate !== this.rate;
    this.rate = rate;
    const kind = this.state.kind;
    if (kind === 'following' && rate < NORMAL_RATE) {
      // Slower than 1× never catches up: the switch to live is called off and play goes on at the new speed.
      this.useLive(false);
      this.set({ kind: 'playing' });
      this.lane?.play(rate);
    } else if (kind === 'playing' || kind === 'following') {
      if (changed) this.lane?.play(rate);
    } else if (kind === 'paused' || (kind === 'gap' && !this.state.gap?.playing)) this.play();
    else if (kind === 'seeking') this.playAfterSeek = true;
  }

  /** Play stops at this time from now on (a clip's end), or nowhere for null. */
  stopAt(timeUs: number | null) {
    if (this.disposed || timeUs === this.stopUs) return;
    this.stopUs = timeUs;
    this.lane?.stopAt?.(timeUs);
    // On its way into live: the clip has turned out to have an end, and play stays with it.
    if (timeUs !== null && this.state.kind === 'following') {
      this.useLive(false);
      this.set({ kind: 'playing' });
    }
  }

  /** The play bar's line under a drag at `timeUs`: the pictures there while it moves, until `settle`. */
  scrub(timeUs: number) {
    if (this.disposed) return;
    if (!this.dragging) {
      const plays = this.willPlay;
      this.endSwitch();
      this.stopGapNotice();
      this.dragStart();
      this.dragging = { plays };
    }
    this.set({ kind: 'paused', playheadUs: timeUs, seekUs: null, slow: false, gap: null, oldestUs: null, error: '', heldUs: null });
    this.withLane(timeUs, (lane) => lane.scrub?.(timeUs), true);
  }

  /** The line let go at `timeUs`, or moved there by a key: that picture, playing on if it was playing and `mayPlay`. */
  settle(timeUs: number, oldestUs: number | null, mayPlay: boolean) {
    const dragged = this.dragging, plays = mayPlay && (dragged?.plays ?? this.willPlay);
    this.dragging = null;
    // A microsecond on from the last scrub, whose own answer, a key picture near it, is then never taken for this one.
    this.release(dragged ? timeUs + 1 : timeUs, oldestUs, true, plays);
  }

  /** A drag began on the track: a pending seek is cancelled, and the picture on screen stays as it is. */
  dragStart() {
    this.options.moved?.();
    if (this.state.kind !== 'seeking') return;
    this.stopLoading();
    this.playAfterSeek = false;
    this.stalePositioned = undefined;
    this.queued = undefined;
    // A pause sent behind the pending seek resolves it with no picture shown (the lane's pause discards it). The lane
    // is kept, even with nothing shown: the release that ends this drag seeks on it, and one let go now could close
    // its socket while it is still connecting.
    this.lane?.pause();
    this.set({ kind: 'paused', seekUs: null, slow: false, playheadUs: this.state.pictureUs ?? this.state.playheadUs });
  }

  /** Space and the play button. */
  toggle() {
    switch (this.state.kind) {
      case 'paused': this.play(); break;
      case 'gap': if (this.state.gap?.playing) this.pause(); else this.play(); break;
      case 'playing': case 'following': this.pause(); break;
      case 'seeking': this.playAfterSeek = !this.playAfterSeek; break;
      default: break;
    }
  }

  play() {
    if (!this.lane || !this.state.recordedShown) return;
    if (this.state.kind !== 'paused' && !(this.state.kind === 'gap' && !this.state.gap?.playing)) return;
    if (this.state.kind === 'gap' && this.state.gap?.nextUs === null) {
      // Paused on a live picture, with nothing recorded since: what comes after it is live. The same in the apps.
      if (this.state.heldUs !== null) {
        this.goLive();
        this.options.turnedLive();
      }
      return;
    }
    this.gapsSeen = 0;
    const fromGap = this.state.kind === 'gap';
    this.crossingTo = fromGap ? this.state.gap?.nextUs ?? undefined : undefined;
    this.reopened = undefined;
    this.stopTold = this.lane.status.stopped ? this.lane.status.positioned : -1;
    this.asked();
    this.lane.play(this.rate);
    // Out of a gap the held picture is on screen again (a still over it goes): the clock shows its time.
    this.set({ kind: 'playing', gap: null, ...(fromGap ? { playheadUs: this.state.pictureUs ?? this.state.playheadUs } : {}) });
  }

  pause() {
    if (!this.lane) return;
    const kind = this.state.kind;
    if (kind !== 'playing' && kind !== 'following' && !(kind === 'gap' && this.state.gap?.playing)) return;
    this.stopGapNotice();
    this.lane.pause();
    this.useLive(false);
    this.set({ kind: 'paused', gap: null });
  }

  /**
   * `,` and `.`: one picture back or forward, while paused. Out of a gap the clock shows the held picture's time until
   * the step's picture comes, as for play; `stillShown`: a still is on screen and stays until then, and the
   * playhead with it, on the still's time.
   */
  step(direction: Direction, stillShown = false) {
    if (!this.lane || !this.state.recordedShown) return;
    if (this.state.kind !== 'paused' && !(this.state.kind === 'gap' && !this.state.gap?.playing)) return;
    const fromGap = this.state.kind === 'gap' && !stillShown;
    this.options.moved?.();
    this.lane.step(direction);
    this.set({ kind: 'paused', gap: null, heldUs: null, ...(fromGap ? { playheadUs: this.state.pictureUs ?? this.state.playheadUs } : {}) });
  }

  /**
   * Paused in a gap, the playhead moves to `atUs` in the same gap (onto the still shown there, or a step to the
   * next still): nothing is asked of the lane, and play still goes on to the gap's next footage. Only while paused in a
   * gap, and only to a time inside its exact edges and before that footage; anything else is ignored.
   */
  moveInGap(atUs: number) {
    const gap = this.state.gap;
    if (this.state.kind !== 'gap' || !gap || gap.playing) return;
    if (gap.startUs === undefined || gap.endUs === undefined || atUs < gap.startUs || atUs >= gap.endUs) return;
    if ((gap.nextUs !== null && atUs >= gap.nextUs) || (gap.atUs === atUs && this.state.playheadUs === atUs)) return;
    this.options.moved?.();
    this.set({ playheadUs: atUs, gap: { ...gap, atUs }, heldUs: null });
  }

  /**
   * Go live (the button, or a release at the live edge): live at once. A recorded lane is kept (its picture on screen,
   * if it has one and no live one was paused on) until the live view draws and the lane's socket has answered, at most LIVE_SWITCH_WAIT_MS: a lane
   * let go at once could close its socket while it is still connecting.
   */
  goLive() {
    if (this.disposed) return;
    this.options.moved?.();
    this.stopLoading();
    this.stopGapNotice();
    this.playAfterSeek = false;
    this.stalePositioned = undefined;
    this.queued = undefined;
    this.dragging = null;
    const keep = this.state.lane !== null;
    this.lane?.pause();
    this.useLive(true);
    if (keep) {
      if (!this.switching) this.set({ ...LIVE, lane: this.state.lane, recordedShown: this.state.recordedShown && this.state.heldUs === null });
      this.beginSwitch();
    } else this.set(LIVE);
  }

  /**
   * The session ended (the page's media worker stops with it): the recorded lane goes and nothing pending is kept.
   * Away from live the state is left paused with no picture, for the screen to seek again once signed in.
   */
  suspend() {
    this.stopLoading();
    this.stopGapNotice();
    this.endSwitch();
    this.queued = undefined;
    this.playAfterSeek = false;
    this.stalePositioned = undefined;
    this.dragging = null;
    this.detach(this.lane);
    if (this.state.kind === 'live') this.set(LIVE);
    else this.set({ kind: 'paused', lane: null, recordedShown: false, seekUs: null, slow: false, gap: null, error: '', heldUs: null });
  }

  /** The recorded canvas is placed and its lane made (the screen makes one for each new `lane` number). */
  attach(lane: RecordedLane) {
    if (this.disposed) return;
    this.detach(this.lane);
    this.lane = lane;
    this.gapsSeen = 0;
    this.stopTold = -1;
    if (this.stopUs !== null) lane.stopAt?.(this.stopUs);
    this.stopListening = lane.onStatus((status) => this.update(status));
    const queued = this.queued;
    this.queued = undefined;
    queued?.(lane);
  }

  /** The recorded canvas and its lane went. */
  detach(lane: RecordedLane | undefined) {
    if (!lane || lane !== this.lane) return;
    this.stopListening?.();
    this.stopListening = undefined;
    this.lane = undefined;
    this.stalePositioned = undefined;
  }

  dispose() {
    this.disposed = true;
    this.stopLoading();
    this.stopGapNotice();
    this.endSwitch();
    this.cancelHold?.();
    this.cancelHold = undefined;
    this.detach(this.lane);
    this.queued = undefined;
  }

  private get isPlaying() {
    const kind = this.state.kind;
    return kind === 'playing' || kind === 'following' || (kind === 'gap' && !!this.state.gap?.playing);
  }

  /** It plays, or will once the picture sought is on screen. */
  private get willPlay() {
    return this.isPlaying || (this.state.kind === 'seeking' && this.playAfterSeek);
  }

  private withLane(timeUs: number, action: (lane: RecordedLane) => void, forClip = false) {
    const lane = this.lane;
    const stream = this.subAt === timeUs ? 'sub' : this.options.streamAt?.(timeUs, forClip);
    const covers = lane !== undefined && lane.range.start_us <= timeUs && timeUs < lane.range.end_us
      && (stream === undefined || lane.profile === undefined || lane.profile === stream);
    if (lane && this.state.lane !== null && covers) {
      action(lane);
      return;
    }
    this.queued = action;
    // No lane yet, or one made for other times (one older than its range, a range made long enough ago that now has
    // passed its end, or one of the other stream): a new one, whose canvas takes the place of the old.
    if (this.state.lane === null || (lane && !covers)) {
      this.detach(lane);
      this.wanted = stream;
      this.set({ lane: ++this.lanes, recordedShown: false });
    } else if (stream !== undefined) {
      // A lane asked for and not yet attached: the one it brings is made for the latest ask.
      this.wanted = stream;
    }
  }

  /** A status from the recorded lane (every 100 ms while it is open). */
  private update(status: PlaybackStatus) {
    if (this.disposed) return;
    const kind = this.state.kind;
    if (this.switching) {
      this.checkSwitch();
      return;
    }
    if (kind === 'live' || kind === 'before-oldest' || kind === 'failed') return;
    const lost = status.phase === 'closed' && (status.error === MEDIA_LOST || status.error === MEDIA_TIMED_OUT);
    if (lost || (status.phase === 'closed' && status.error === 'unavailable')
      || (kind === 'seeking' && status.refused?.code === 'unavailable' && status.refused.asked === this.state.seekUs)) {
      this.askAgain(lost);
      return;
    }
    if (status.phase === 'closed' && !quiet(status.error) && (kind !== 'seeking' || status.error !== this.errorAtSeek)) {
      this.fail(status.error);
      return;
    }
    if (kind === 'seeking') {
      if (status.error && status.error !== this.errorAtSeek && !quiet(status.error) && status.phase !== 'positioning') {
        this.fail(status.error);
        return;
      }
      const displayed = status.displayed;
      const seekUs = this.state.seekUs;
      if (seekUs === null || status.asked !== seekUs || !displayed || status.phase !== 'paused') return;
      if (this.stalePositioned !== undefined && status.positioned <= this.stalePositioned) return;
      if (this.cancelAgain) return;
      this.stalePositioned = undefined;
      const gap = status.gap;
      const inGap = gap !== null && gap.start_us <= seekUs && seekUs < gap.end_us && gap.end_us - seekUs >= GAP_EDGE_US;
      const recent = inGap && this.options.serverNowUs() - seekUs < RECORDER_LAG_US;
      // Main has nothing there, and wasn't known to have nothing: sub may have it all, on a camera that keeps main only
      // around events, for a clip whose main is gone, or a moment ago, just after main stopped.
      if (inGap && this.subAt === null && this.lane?.profile === 'main' && this.options.subCovers?.(seekUs)) {
        this.subAt = seekUs;
        this.errorAtSeek = '';
        this.withLane(seekUs, (lane) => lane.seek(seekUs, this.playAfterSeek ? this.rate : undefined), true);
        return;
      }
      // Paused live, and its picture isn't in the recording yet: the live one stays until it is.
      if (recent && !this.state.recordedShown && this.options.footageCovers?.(seekUs)) {
        this.cancelAgain = this.options.clock.after(RECORDER_WAIT_MS, () => {
          this.cancelAgain = undefined;
          this.stalePositioned = this.lane?.status.positioned;
          this.lane?.seek(seekUs, this.playAfterSeek ? this.rate : undefined);
        });
        return;
      }
      this.stopLoading();
      this.gapsSeen = status.gaps.length;
      this.set(inGap
        ? { kind: 'gap', recordedShown: true, pictureUs: displayed.ptsUs, playheadUs: seekUs, seekUs: null, slow: false,
          gap: { atUs: seekUs, nextUs: this.nextFootage(gap.end_us), playing: false, startUs: gap.start_us, endUs: gap.end_us, id: ++this.gapIds } }
        : { kind: 'paused', recordedShown: true, pictureUs: displayed.ptsUs, playheadUs: this.state.heldUs ?? displayed.ptsUs, seekUs: null, slow: false });
      this.useLive(false);
      if (this.playAfterSeek) {
        this.playAfterSeek = false;
        // A clip with no footage from here to its end stays here, saying so: what comes next is not the clip.
        if (!inGap || (!this.staysInGap && (this.stopUs === null || gap.end_us < this.stopUs))) this.play();
      }
      return;
    }
    const displayed = status.displayed;
    if (displayed && displayed.ptsUs !== this.state.pictureUs) {
      const holdPlayhead = this.dragging !== null || (this.state.kind === 'gap' && !this.state.gap?.playing);
      this.asked();
      this.set({ pictureUs: displayed.ptsUs, playheadUs: holdPlayhead ? this.state.playheadUs : displayed.ptsUs, error: '' });
    }
    if (this.dragging) {
      if (displayed) {
        this.set({ recordedShown: true });
        this.useLive(false);
      }
      return;
    }
    if (this.state.kind === 'playing' && this.stopUs !== null) {
      const end = this.endReached(status, this.stopUs);
      if (end !== null) {
        this.stopHere(end, status.stopped === true);
        return;
      }
    }
    if (status.gaps.length < this.gapsSeen) this.gapsSeen = status.gaps.length;
    if (this.state.kind === 'playing' && status.gaps.length > this.gapsSeen) {
      const gap = status.gaps[status.gaps.length - 1];
      this.gapsSeen = status.gaps.length;
      const crossing = gap.end_us === this.crossingTo;
      this.crossingTo = undefined;
      // The gap play was asked to go on from is not shown again, nor one the clip ends in (`endReached`).
      if (!crossing && !(this.stopUs !== null && gap.end_us >= this.stopUs)) {
        this.gapNotice(gap.start_us, gap.end_us);
        return;
      }
    }
    if (this.crossingTo !== undefined && displayed && displayed.ptsUs >= this.crossingTo) this.crossingTo = undefined;
    if (this.state.kind === 'playing') {
      const ended = status.phase === 'closed' && status.error === 'ended' && displayed !== null;
      if (this.reopened && status.phase !== 'closed') this.reopened.waiting = false;
      // Slower than 1× play falls further behind now and never catches up (so 1× or faster): nothing below 1×
      // switches to live by itself. A lane ending near now then binds again and plays on (`endedFar`).
      // Nor does a clip that ends.
      const catchesUp = this.rate >= NORMAL_RATE && this.stopUs === null;
      const endedNearNow = catchesUp && ended && this.options.serverNowUs() - displayed.ptsUs < ENDED_NEAR_NOW_US;
      const nearNow = catchesUp && displayed !== null && this.options.serverNowUs() - displayed.ptsUs <= FOLLOW_NEAR_US;
      if ((catchesUp && status.liveEdge) || endedNearNow || nearNow) this.follow();
      else if (ended && !this.reopened?.waiting) this.endedFar(displayed.ptsUs);
    }
    if (this.state.kind === 'following') this.checkFollow();
  }

  /** The end of a gap, or null when no footage follows it: it runs to the end of the lane's range or past now. */
  private nextFootage(endUs: number) {
    const lane = this.lane;
    return (lane && endUs >= lane.range.end_us) || endUs > this.options.serverNowUs() ? null : endUs;
  }

  /** Playing, the lane ended on the picture at `atUs`, far from now: a newer binding plays on, or play pauses there. */
  private endedFar(atUs: number) {
    const lane = this.lane;
    if (!lane) return;
    if (this.reopened?.fromUs === atUs) {
      // The new binding had nothing after it either.
      this.reopened = undefined;
      if (this.stopUs !== null) {
        this.stopHere(this.stopUs, true);
        return;
      }
      this.set({ kind: 'paused', gap: null });
      this.options.ranOut?.(null);
      return;
    }
    if (lane.range.end_us > this.options.serverNowUs()) {
      // The lane's range reaches past now: footage recorded since its binding opened is in it.
      this.reopened = { fromUs: atUs, waiting: true };
      // The ended lane opens a new binding and plays on from the picture on screen.
      lane.play(this.rate);
      return;
    }
    // Now is past the lane's range (a screen open for days): a new lane from the range's end, playing once shown.
    this.release(Math.max(atUs + 1, lane.range.end_us), null, false, true);
  }

  /**
   * Playing towards `stopUs`, whether the clip is over: the end of its footage, or null while there is more. The lane
   * stopped there; or the last picture before a gap that reaches past it is on screen; or the newest picture recorded
   * is, and the time for more has long passed (the camera stopped sending before the end).
   */
  private endReached(status: PlaybackStatus, stopUs: number): number | null {
    if (status.stopped && status.positioned > this.stopTold) return stopUs;
    const gap = status.gaps.at(-1), at = status.displayed?.ptsUs ?? null;
    if (at === null) return null;
    const drained = status.phase === 'buffering' || status.phase === 'closed';
    if (gap && drained && gap.end_us >= stopUs && at < stopUs && at >= gap.start_us - GAP_EDGE_US) return Math.min(stopUs, gap.start_us);
    return status.liveEdge && this.options.serverNowUs() - stopUs > ENDED_NEAR_NOW_US ? stopUs : null;
  }

  /** The clip is over: paused on its last picture. `quietly`: the lane has stopped already. */
  private stopHere(endUs: number, quietly: boolean) {
    this.reopened = undefined;
    if (!quietly) this.lane?.pause();
    this.useLive(false);
    this.set({ kind: 'paused', gap: null });
    // Key pictures only: the last one can be seconds before the end, so the last picture itself is asked for.
    if (this.rate > 4 * NORMAL_RATE) this.release(endUs - 1, null, true);
    this.options.stopped?.();
  }

  private gapNotice(startUs: number, endUs: number) {
    if (this.nextFootage(endUs) === null) {
      // Nothing after it: near now the live view is next (at 1× or faster), otherwise play stops in the gap.
      if (this.rate >= NORMAL_RATE && this.options.serverNowUs() - startUs < ENDED_NEAR_NOW_US) this.follow();
      else {
        this.lane?.pause();
        this.set({ kind: 'gap', gap: { atUs: startUs, nextUs: null, playing: false, startUs, endUs, id: ++this.gapIds } });
        this.options.ranOut?.(null);
      }
      return;
    }
    this.lane?.shortPause();
    this.set({ kind: 'gap', gap: { atUs: startUs, nextUs: endUs, playing: true, startUs, endUs, id: ++this.gapIds } });
    this.options.ranOut?.(endUs);
    this.stopGapNotice();
    this.cancelGap = this.options.clock.after(GAP_NOTICE_MS, () => {
      this.cancelGap = undefined;
      if (this.state.kind !== 'gap' || !this.state.gap?.playing) return;
      this.lane?.play(this.rate);
      this.set({ kind: 'playing', gap: null });
    });
  }

  private follow() {
    this.liveDrawnAt = this.options.live.stats()?.drawn ?? 0;
    this.useLive(true);
    this.set({ kind: 'following' });
  }

  /** While following: the live view has drawn a picture later than the recorded one on screen. */
  private checkFollow() {
    const stats = this.options.live.stats();
    if (!stats || stats.drawn <= this.liveDrawnAt || stats.lastPtsUs === null) return;
    if (this.state.pictureUs !== null && stats.lastPtsUs <= this.state.pictureUs) return;
    this.set(LIVE);
    this.options.turnedLive();
  }

  private beginSwitch() {
    if (this.switching) return;
    this.switching = true;
    this.liveDrawnAt = this.options.live.stats()?.drawn ?? 0;
    this.cancelSwitch = this.options.clock.after(LIVE_SWITCH_WAIT_MS, () => {
      this.cancelSwitch = undefined;
      this.finishSwitch();
    });
  }

  private checkSwitch() {
    const stats = this.options.live.stats();
    // The lane's socket has answered once its status has left `opening`.
    const settled = this.lane !== undefined && this.lane.status.phase !== 'opening';
    if (stats && stats.drawn > this.liveDrawnAt && settled) this.finishSwitch();
  }

  private finishSwitch() {
    if (!this.switching) return;
    this.endSwitch();
    if (this.state.kind === 'live') this.set(LIVE);
  }

  private endSwitch() {
    this.switching = false;
    this.cancelSwitch?.();
    this.cancelSwitch = undefined;
  }

  /**
   * The lane lost its connection (`lost`), or the server couldn't read the recording. What was asked for is asked for again
   * after a wait: for as long as it takes for the connection, and twice for the server, which a slow drive gets over. A
   * picture that stands stays as it is, and the next action opens the lane again.
   */
  private askAgain(lost: boolean) {
    if (!this.waitsForLane(this.state.kind)) return;
    const { clock } = this.options, now = clock.now();
    if (this.lostAt !== undefined && now - this.lostAt >= LOST_WORDS_MS) this.set({ error: CONNECTION });
    if (this.cancelRetry || now - this.askedAt < ANSWER_MS) return;
    if (lost) this.lostAt ??= this.state.kind === 'seeking' ? this.askedAt : now;
    else if (this.refusals === 2) {
      this.fail('unavailable');
      return;
    }
    const failures = lost ? this.losses++ : this.refusals++;
    this.cancelRetry = clock.after(ASK_AGAIN_MS[Math.min(failures, ASK_AGAIN_MS.length - 1)], () => {
      this.cancelRetry = undefined;
      const { kind, seekUs } = this.state;
      // Something else may have opened it by now.
      if (!this.lane || !this.waitsForLane(kind) || (kind !== 'seeking' && this.lane.status.phase !== 'closed')) return;
      this.askedAt = clock.now();
      if (kind !== 'seeking') this.lane.play(this.rate);
      else if (seekUs !== null) this.lane.seek(seekUs, this.playAfterSeek ? this.rate : undefined);
    });
  }

  /** Whether there is something to ask the lane for again: in the other states a picture stands, or nothing is wanted. */
  private waitsForLane(kind: PlaybackKind) { return kind === 'seeking' || kind === 'playing' || kind === 'following'; }

  /** Something new was asked of the lane, or a picture came: failures are counted from here. */
  private asked() {
    this.stopAsking();
    this.askedAt = this.options.clock.now();
  }

  private stopAsking() {
    this.cancelRetry?.();
    this.cancelRetry = undefined;
    this.losses = this.refusals = 0;
    this.lostAt = undefined;
  }

  private fail(error: string) {
    this.stopLoading();
    this.stopGapNotice();
    this.playAfterSeek = false;
    this.dragging = null;
    // The live view is not asked for pictures behind the message (from following, or a seek from live).
    this.useLive(false);
    // The next release makes a new lane (with a new range: one made days ago can no longer follow).
    this.set({ kind: 'failed', lane: null, recordedShown: false, seekUs: null, slow: false, gap: null, error });
  }

  private useLive(inUse: boolean) {
    if (inUse === this.liveInUse) return;
    this.liveInUse = inUse;
    this.options.live.setInUse(inUse);
  }

  private stopLoading() {
    this.cancelLoading?.();
    this.cancelLoading = undefined;
    this.cancelAgain?.();
    this.cancelAgain = undefined;
    this.stopAsking();
  }

  private stopGapNotice() {
    this.cancelGap?.();
    this.cancelGap = undefined;
  }

  private set(change: Partial<PlaybackView>) {
    const wanted = { ...this.state, ...change };
    // Only what still waits for its connection says that it does.
    if (wanted.error === CONNECTION && !this.waitsForLane(wanted.kind)) wanted.error = '';
    // The live picture that was paused on goes with the pause; finding its place in the recording, or nothing there, leaves it.
    const pause = wanted.kind === 'seeking' || wanted.kind === 'paused' || (wanted.kind === 'gap' && !wanted.gap?.playing);
    const next = pause ? wanted : { ...wanted, heldUs: null };
    if (next.kind !== 'playing') this.crossingTo = undefined;
    if (Object.keys(next).every((key) => this.state[key as keyof PlaybackView] === next[key as keyof PlaybackView])) return;
    this.state = next;
    this.options.changed(next);
  }
}
