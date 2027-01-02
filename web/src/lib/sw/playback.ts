import type { Direction, MediaReply, Playback, Range } from './api';
import type { FrameInfo } from './decoder';
import { MAX_RECORD } from './wire';

export const ARCHIVE_BYTES_MAX = 64 * 1024 * 1024;

/** 1×, in the quarters speed is counted in. */
const NORMAL_QUARTERS = 4;

type Position = Extract<MediaReply, { type: 'positioned' }>;
type Gap = Extract<MediaReply, { type: 'gap' }>;
type PositionAction = Extract<Playback, { op: 'play' | 'seek' | 'step' | 'scrub' }>;
type Active = {
  position: Position;
  action: PositionAction;
  credit: number;
  pictures: number;
  reached: boolean;
  presented: boolean;
  suppress?: number;
  /** A play sent in place of a seek (`seek` with a rate): it holds on its first picture until told to play. */
  primed?: boolean;
  /** The caller's ask this answers (`answer`). */
  ask: number;
};
const continuous = (active: Active) => active.action.op === 'play' && active.position.precision !== 'decode_limit';

type Pending = { request: number; action: PositionAction | { op: 'pause' }; suppress?: number; primed?: boolean; ask: number };
type Preview = { op: 'seek' | 'scrub'; at_us: number };
/** Credit sent along with a play in place of a seek, before the server says how long its lead-in is: about what most need. */
const FIRST_CREDIT = 32;
/** A play in place of a seek that starts this much after the time asked for has crossed a gap: a seek shows the picture before it. */
const PAST_GAP_US = 500_000;
type Credit = { request: number; forRequest: number; pictures: number; sentAt: number; first?: boolean };
type PictureWait = 'play' | 'position';

export type PlayPhase = 'opening' | 'paused' | 'positioning' | 'playing' | 'held' | 'buffering' | 'closed';
/** The picture on screen: its time and sequence, and its size when known (the stream chip names it). */
export type Displayed = Pick<FrameInfo, 'ptsUs' | 'sequence'> & { readonly width?: number; readonly height?: number };
/** One paint of a recorded picture, for the specs: its time and each box drawn, by track ID and whether it was faint. */
export type Paint = { ptsUs: number; boxes: { id: string; faint: boolean }[] };

export type PlaybackStatus = {
  phase: PlayPhase;
  displayed: Displayed | null;
  target: Position | null;
  gap: Gap | null;
  gaps: Gap[];
  error: string;
  rateQuarters: number;
  achieved: number;
  decoded: number;
  preroll: number;
  /** The picture on screen was sent as the newest recorded picture of a following binding (`live_edge`). */
  liveEdge: boolean;
  /** How many times the picture on screen was painted again because its boxes arrived after it was painted. */
  repaints: number;
  /** Detection boxes drawn on the picture on screen when it was last painted (0 before any). */
  boxes: number;
  /** Of those, the ones drawn faint: tracks that were not moving at the picture. */
  faint: number;
  /**
   * Test build only: the paints since the last status the media worker sent, each as it was made: the picture's time
   * and every box drawn on it, by track ID, faint or not. The page keeps them for the specs (`swRecordedPaints`).
   */
  paints?: Paint[];
  /** Test build only: how many paints since the last status were let go to keep the log within its bound. */
  paintsDropped?: number;
  /**
   * Since the last pause's Accepted: the Tracks records of the paused epoch that arrived after it,
   * and the boxes the picture on screen had from everything that arrived before the first of them; null until one
   * comes, and again after any barrier.
   */
  afterPause: { records: number; boxesBefore: number } | null;
  /**
   * The time asked for by the seek, scrub or play that `target` answers (its `at_us`), or null for a step or before
   * any: a caller that sent several tells its own answer from an older one by it.
   */
  asked: number | null;
  /** Positioned answers received over this lane's whole life; never reset by `open()`. */
  positioned: number;
  /** Play stopped by itself at the time it was told to (`ArchiveEngine.stopAt`), until something else is asked. */
  stopped?: boolean;
  /**
   * The last seek, scrub or play the server refused, by the time it asked for and the refusal's code (`range_gap`: no
   * footage of this stream there, sent without a Gap notice); null once another is sent. Absent before any.
   */
  refused?: { readonly asked: number; readonly code: string } | null;
  /**
   * A grid tile's lane: the number of the newest `place` message (0 for what it was opened with) the picture on the canvas
   * is drawn for, said once the page has the drawing. Absent before a picture.
   */
  placed?: number;
  /**
   * The number of the newest `place` message the canvas follows without the picture being drawn for it: its frame was gone,
   * so what the canvas held was moved and scaled, and the rest is black.
   */
  scaled?: number;
};

export type PlaybackHooks = {
  send: (action: Playback) => number | null;
  /**
   * Pictures in flight are dropped. `paused` when the view stays on the picture it shows: a pause, and a lane the
   * server closed or lost without draining (its idle close of a pause, a disconnect). The picture on screen stays there
   * in every case until a new one is drawn, and is drawn again for a zoom or a new size.
   */
  barrier: (paused?: boolean) => void;
  finish: () => void;
  clockReset: () => void;
};

export class PlaybackState {
  readonly status: PlaybackStatus = {
    phase: 'opening', displayed: null, target: null, gap: null, gaps: [], error: '',
    rateQuarters: 4, achieved: 0, decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null,
    positioned: 0, afterPause: null,
  };
  private pending?: Pending;
  private active?: Active;
  private credit?: Credit;
  private deferred?: { action: Preview; rate?: number; ask: number };
  private controls: { run: () => boolean; wait?: PictureWait; ask: number }[] = [];
  /** The caller's ask being made (`answer`), carried by what it issues, now or once it waits its turn. */
  private asking = 0;
  private held = false;
  private closed = false;
  private finishing = false;
  private accepted = false;
  private creditAfter = 0;
  private actionAfter = 0;
  /** The most the lane may have in credit now (`grant`): 0 while it takes none. */
  private frameLimit: number;
  private rttKnown = false;
  rttMs = 10;

  constructor(private range: Range, readonly windowLimit: number, private readonly hooks: PlaybackHooks) { this.frameLimit = windowLimit; }

  open(range?: Range) {
    if (range) {
      this.range = range;
      this.pending = this.credit = this.deferred = this.active = undefined;
      this.controls = [];
      this.held = false;
      this.creditAfter = this.actionAfter = 0;
      this.status.target = this.status.gap = null;
      this.status.asked = null;
      this.status.stopped = false;
      this.status.gaps = [];
      this.status.preroll = 0;
      this.hooks.barrier();
    }
    this.closed = false;
    this.finishing = false;
    this.accepted = true;
    this.status.phase = 'paused';
    this.status.error = '';
  }

  disconnected(reason: string) {
    this.close(reason, false);
  }

  private close(reason: string, drain: boolean) {
    this.accepted = false;
    this.closed = true;
    this.finishing = drain;
    this.pending = this.credit = this.deferred = undefined;
    this.controls = [];
    if (!drain) this.held = false;
    this.status.error = reason;
    if (drain) this.hooks.finish();
    else {
      this.active = undefined;
      this.hooks.barrier(true);
      this.status.phase = 'closed';
      this.status.achieved = 0;
    }
  }

  drained() {
    if (!this.finishing) return;
    this.finishing = false;
    this.active = undefined;
    this.status.phase = 'closed';
    this.status.achieved = 0;
  }

  get rate() { return this.status.rateQuarters / 4; }

  /**
   * Makes `run` (play, step, seek or scrub) on behalf of the caller's ask `ask`: what it issues, now or after waiting
   * its turn, answers that ask, and the pictures decoded for it say so (`answering`).
   */
  answer<T>(ask: number, run: () => T): T {
    const before = this.asking;
    this.asking = ask;
    try { return run(); } finally { this.asking = before; }
  }

  /** The caller's ask that the pictures now decoded answer (0 when none was given). */
  get answering() { return this.active?.ask ?? 0; }
  /** Plays, or will: not while its pictures are still on their way to a seek's place (`primed`). */
  get isPlay() { return !!this.active && continuous(this.active) && !this.active.primed; }
  get onHold() { return this.held; }
  acceptsGap(message: Gap) {
    const position = this.active?.position;
    return !!position && position.request === message.request && position.lane === message.lane;
  }
  get mayPresent() { return !this.pending && !this.held; }
  get keyOnly() { return this.isPlay && this.active?.action.op === 'play' && this.active.action.rate_quarters > 16; }
  /** It plays at 1×, where its sound goes with it: not with another command on its way, held, or at another speed. */
  get sounds() { return this.isPlay && this.mayPresent && this.status.rateQuarters === NORMAL_QUARTERS; }
  get remainingCredit() { return this.active?.credit ?? 0; }
  get terminal() { return this.closed; }
  get draining() { return this.finishing; }
  get needsPreviewDrain() {
    const active = this.active;
    return !!active && !continuous(active) && !active.reached &&
      active.pictures === active.position.preroll_pictures + 1;
  }

  play(rateQuarters = this.status.rateQuarters, fromUs?: number, sequence?: number) {
    if (this.closed && this.held && rateQuarters === this.status.rateQuarters && fromUs === undefined) {
      return this.playNow(rateQuarters, fromUs, sequence);
    }
    return this.control(() => this.playNow(rateQuarters, fromUs, sequence));
  }

  private playNow(rateQuarters: number, fromUs?: number, sequence?: number) {
    if (this.pending) return false;
    if (this.held && this.isPlay && fromUs === undefined && rateQuarters === this.status.rateQuarters) {
      this.held = false;
      this.status.phase = 'playing';
      this.hooks.clockReset();
      return true;
    }
    if (!this.accepted) return false;
    const displayed = this.status.displayed;
    const exact = rateQuarters <= 16 ? sequence ?? (fromUs === undefined ? displayed?.sequence : undefined) : undefined;
    const at = fromUs ?? (displayed ? displayed.ptsUs + (rateQuarters > 16 ? 1 : 0) : this.range.start_us);
    return this.issue({
      op: 'play', at_us: at, rate_quarters: rateQuarters,
      ...(exact !== undefined ? { exact_start: true, sequence: exact } : {}),
    }, fromUs === undefined ? exact : undefined);
  }

  shortPause() {
    return this.finishing ? this.holdNow() : this.control(() => this.holdNow(), 'play');
  }

  private holdNow() {
    if (!this.isPlay || this.pending || this.held) return false;
    this.held = true;
    this.status.phase = 'held';
    this.status.achieved = 0;
    this.hooks.clockReset();
    return true;
  }

  pause(afterPicture = true) {
    if (this.finishing) {
      this.finishing = this.held = false;
      this.active = undefined;
      this.hooks.barrier(true);
      this.status.phase = 'paused';
      this.status.achieved = 0;
      this.status.error = '';
      return true;
    }
    if (!afterPicture) this.controls = [];
    return this.control(() => this.issue({ op: 'pause' }), afterPicture ? 'play' : undefined);
  }

  /**
   * Play has come to where it was told to stop: paused on the picture on screen, unless something else already asked
   * is about to take its place. Asked again each frame until the server can be told.
   */
  stop() {
    if (!this.isPlay || this.deferred || this.controls.length) return;
    if (this.finishing ? this.pause(false) : this.issue({ op: 'pause' })) this.status.stopped = true;
  }

  step(direction: Direction) {
    return this.control(() => this.stepNow(direction), 'position');
  }

  private stepNow(direction: Direction) {
    const displayed = this.status.displayed;
    if (!displayed) return false;
    return this.issue({ op: 'step', direction, from_us: displayed.ptsUs, sequence: displayed.sequence });
  }

  /**
   * `rate`: play at it is to follow at once. The server is then asked for that play rather than for the picture alone,
   * and the lane holds, paused, on its first picture: the play that follows goes on from what has come, where asking
   * again would have the whole lead-in sent twice.
   */
  seek(atUs: number, rate?: number) { return this.preview({ op: 'seek', at_us: atUs }, rate !== undefined && rate <= 16 ? rate : undefined); }
  scrub(atUs: number) { return this.preview({ op: 'scrub', at_us: atUs }); }

  private preview(action: Preview, rate?: number) {
    if (!this.accepted) return false;
    if (performance.now() < this.actionAfter || this.pending || this.controls.length ||
        (this.active?.action.op === 'scrub' && this.status.phase === 'positioning')) {
      this.deferred = { action, rate, ask: this.asking };
      return true;
    }
    return this.issuePreview(action, rate);
  }

  private issuePreview(action: Preview, rate?: number) {
    return rate === undefined ? this.issue(action)
      : this.issue({ op: 'play', at_us: action.at_us, rate_quarters: rate }, undefined, true);
  }

  private waitingForPicture(wait?: PictureWait) {
    return wait && this.active && !this.active.presented && (wait === 'position' || (this.active.action.op === 'play' && !this.active.primed));
  }

  private control(action: () => boolean, wait?: PictureWait) {
    this.deferred = undefined;
    if (!this.accepted) return false;
    if (this.pending || this.controls.length || this.waitingForPicture(wait) || performance.now() < this.actionAfter) {
      this.controls.push({ run: action, wait, ask: this.asking });
      return true;
    }
    return action();
  }

  private issue(action: Pending['action'], suppress?: number, primed = false) {
    if (!this.accepted || this.pending || performance.now() < this.actionAfter) return false;
    const request = this.hooks.send(action);
    if (request === null) return false;
    this.pending = { request, action, suppress, primed, ask: this.asking };
    this.status.phase = 'positioning';
    this.status.error = '';
    this.status.refused = null;
    this.status.achieved = 0;
    // Its first credit goes with it, so its pictures come with the answer and not a round trip later.
    if (primed && !this.credit) {
      const pictures = Math.min(FIRST_CREDIT, this.frameLimit, this.windowLimit);
      const credit = pictures > 0 ? this.hooks.send({ op: 'credit', for_request: request, pictures }) : null;
      if (credit !== null) this.credit = { request: credit, forRequest: request, pictures, sentAt: performance.now(), first: true };
    }
    return true;
  }

  reply(message: MediaReply, now = performance.now()) {
    if (message.type === 'positioned' && this.pending?.request === message.request && this.pending.action.op !== 'pause') {
      const { action, suppress, primed, ask } = this.pending;
      this.pending = undefined;
      this.hooks.barrier();
      this.active = { position: message, action, credit: action.op === 'scrub' ? 1 : 0, pictures: 0,
        reached: false, presented: false, suppress, ask };
      if (primed && continuous(this.active)) this.active.primed = true;
      if (this.credit?.forRequest !== message.request) this.credit = undefined;
      this.held = false;
      this.status.target = message;
      this.status.asked = action.op === 'step' ? null : action.at_us;
      this.status.positioned++;
      this.status.stopped = false;
      this.status.gap = null;
      this.status.gaps = [];
      this.status.preroll = message.preroll_pictures;
      this.status.phase = continuous(this.active) && !this.active.primed ? 'buffering' : 'positioning';
      if (action.op === 'play') this.status.rateQuarters = action.rate_quarters;
      if (this.active.primed && 'at_us' in action && message.target_us - action.at_us > PAST_GAP_US) {
        this.answer(ask, () => this.issue({ op: 'seek', at_us: action.at_us }));
      }
      return;
    }
    if (message.type === 'gap' && this.acceptsGap(message)) {
      // Too short to have been asked about again (`PAST_GAP_US`): as for a seek, it is not said.
      if (this.active?.primed) return;
      this.status.gap = message;
      this.status.gaps = [...this.status.gaps, message];
      return;
    }
    if (message.type === 'closed') {
      this.close(message.reason, message.reason === 'ended' || (message.reason === 'idle' && this.keyOnly));
      return;
    }
    if (message.type !== 'accepted' && message.type !== 'rejected') return;
    if (this.credit?.request === message.request) {
      const { forRequest, pictures, sentAt, first } = this.credit;
      this.credit = undefined;
      if (this.active?.position.request !== forRequest) return;
      if (message.type === 'accepted') {
        // One sent with its command waited for that command's work too: no measure of the way there and back.
        if (!first) {
          const rtt = Math.max(0, now - sentAt);
          this.rttMs = this.rttKnown ? 0.8 * this.rttMs + 0.2 * rtt : Math.max(this.rttMs, rtt);
          this.rttKnown = true;
        }
        this.active.credit += pictures;
      } else {
        this.creditAfter = now + (message.error.code === 'rate_limited' || message.error.code === 'unavailable' ? 1_000 : 200);
        if (!this.active.reached || this.isPlay) this.status.error = message.error.message;
      }
      return;
    }
    if (this.pending?.request !== message.request) return;
    const { action, primed, ask } = this.pending;
    this.pending = undefined;
    if (message.type === 'accepted' && action.op === 'pause') {
      this.active = this.credit = undefined;
      this.held = false;
      this.hooks.barrier(true);
      this.status.phase = 'paused';
    } else if (message.type === 'rejected') {
      if (primed && action.op === 'play' && (message.error.code === 'range_end' || message.error.code === 'range_gap') && this.answer(ask, () => this.issue({ op: 'seek', at_us: action.at_us }))) return;
      this.status.error = message.error.message;
      if ('at_us' in action) this.status.refused = { asked: action.at_us, code: message.error.code };
      if (message.error.code === 'unavailable') this.actionAfter = now + 500;
      this.status.phase = this.held ? 'held' : this.isPlay ? 'playing' : 'paused';
      this.hooks.clockReset();
      this.advanceControls();
    }
  }

  /**
   * Credits more pictures when fewer than the window are buffered or credited. `boxAhead`: the pictures the lane reads
   * ahead for its boxes (`ArchiveEngine`: one sample interval at the stream's own cadence and the picture after it,
   * while it draws boxes; 0 otherwise), so the sample after a picture is sent before the picture is shown.
   */
  grant(buffered: number, bytes: number, averageBytes: number, fps: number, now = performance.now(), frameLimit = this.windowLimit,
    boxAhead = 0) {
    this.frameLimit = frameLimit;
    this.advanceControls();
    if (!this.active || this.credit || this.held || this.closed || this.pending?.action.op === 'pause' ||
        now < this.creditAfter) return;
    const { credit, position, pictures, reached } = this.active;
    if (!continuous(this.active) && reached) return;
    // Reserve one maximum record even when observed average records have been small.
    const room = Math.floor((ARCHIVE_BYTES_MAX - MAX_RECORD - bytes) / Math.max(1, averageBytes * 1.5));
    const fpsNeeded = this.keyOnly ? 0 : fps * this.rate;
    // A decoder can retain a group of pictures before returning its first output.
    const practical = this.keyOnly ? 4 : Math.ceil(this.rttMs * fpsNeeded / 1000 + 16);
    const ahead = this.keyOnly ? 0 : boxAhead;
    // The pictures before the target are decoded and never shown: all of them are asked for at once.
    const leadIn = reached ? 0 : Math.max(0, position.preroll_pictures - pictures);
    const limit = Math.min(this.windowLimit, frameLimit, Math.max(4, practical, ahead) + leadIn);
    const needed = continuous(this.active) ? limit : Math.max(0, position.preroll_pictures + 1 - pictures);
    const count = Math.min(room, needed - credit, limit - buffered - credit);
    if (count <= 0) return;
    const request = this.hooks.send({ op: 'credit', for_request: position.request, pictures: count });
    if (request !== null) this.credit = { request, forRequest: position.request, pictures: count, sentAt: now };
  }

  picture() {
    if (!this.active || this.active.credit <= 0) return false;
    this.active.credit--;
    this.active.pictures++;
    this.status.preroll = Math.max(0, this.active.position.preroll_pictures + 1 - this.active.pictures);
    return true;
  }

  /** Ignore compressed prerequisites after decoding them, using the exact target identity. */
  decoded(info: Displayed): 'skip' | 'hold' | 'once' {
    this.status.decoded++;
    const active = this.active;
    if (!active || (active.reached && !continuous(active))) return 'skip';
    if (!active.reached) {
      if (info.ptsUs !== active.position.target_us || info.sequence !== active.position.sequence) return 'skip';
      active.reached = true;
      this.status.preroll = 0;
      if (!continuous(active)) {
        active.credit = 0;
        return 'once';
      }
      if (active.suppress === info.sequence) return 'skip';
    }
    return 'hold';
  }

  presented(info: Displayed & { liveEdge?: boolean }, once: boolean) {
    this.status.displayed = info.width && info.height
      ? { ptsUs: info.ptsUs, sequence: info.sequence, width: info.width, height: info.height }
      : { ptsUs: info.ptsUs, sequence: info.sequence };
    this.status.liveEdge = !!info.liveEdge;
    const primed = !once && !!this.active?.primed;
    if (primed) {
      this.active!.primed = false;
      this.held = true;
    }
    this.status.phase = once || primed ? 'paused' : this.held ? 'held' : 'playing';
    if (this.active && !this.active.presented) {
      this.active.presented = true;
      this.advanceControls();
    }
  }

  buffering() {
    if (this.mayPresent && !this.closed && this.isPlay) {
      this.status.phase = 'buffering';
      this.status.achieved = 0;
    }
  }

  private advanceControls() {
    if (!this.accepted || this.pending || performance.now() < this.actionAfter) return;
    while (this.controls.length && !this.pending) {
      if (this.waitingForPicture(this.controls[0].wait)) return;
      const { run, ask } = this.controls.shift()!;
      this.answer(ask, run);
    }
    if (!this.pending && this.status.phase !== 'positioning') this.nextPreview();
  }

  private nextPreview() {
    const deferred = this.deferred;
    if (deferred && this.answer(deferred.ask, () => this.issuePreview(deferred.action, deferred.rate))) this.deferred = undefined;
  }
}
