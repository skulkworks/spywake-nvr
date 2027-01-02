import type { Codec, Info, Lane, MediaReply, Profile, StreamHealth } from './api';
import { monotonicUs } from './clock';
import type { ClockReading } from './clock';
import { copyCanvas, Decoder, DecoderSetupError, heldAlone, LIVE_BYTES_MAX, LIVE_QUEUE_MAX, paint, pictureAlone, pictureAspectOf, pictureRatio, redrawHeld, reducedPicture, sameView, UnsupportedCodec, WHOLE } from './decoder';
import type { CanvasContext, DecoderDiagnostic, FrameInfo, PictureView, TilePlace } from './decoder';
import { HIDDEN_RELEASE_MS } from './media';
import type { MediaChannel, MediaSession } from './media';
import type { LastPicture } from './media-protocol';
import { BoxPainter, NO_BOXES, probeBoxes, sameFocus, type BoxFocus, type HitAnswer, type HitGeometry, HIT_UNANSWERED } from './box-paint';
import type { BoxCounts, BoxProbe, DrawnBoxPlace } from './box-paint';
import { Overlays, boxesAt, type DrawnBox } from './overlays';
import { Backoff } from './retry';
import { DEFAULT_GRID_DELAY_US, estimatePeriod, frameBytes, handoffFloor, holdRoomUs, LIVE_DELAY_BUDGET_US, liveDecodedPool, LiveReadyQueue, readyLimit } from './live-scheduler';
import { HOLD_CAP_US, HoldNeed, LiveHold, PictureNeed } from './live-hold';
import { fontsComing } from './text-font';
import { cameraText, liveRecording, type TextFrame } from './text-overlay-format';
import { paintText, textFor, type TextInsets } from './text-overlays';
import { anyBoxes, boxSettings, shownBoxes } from './box-settings';
import { mergeRegionBoxes, regionBoxesAt, sameEventRegions, type EventRegion } from './event-regions';
import { Arrivals, chooseStream, DecoderPressure, LINE } from './stream-choice';
import type { DeviceSize, LinePressure, LineTile, SelectionReason } from './stream-choice';
import { SoundFeed, type SoundFault } from './sound-feed';
import type { Picture, SoundBlock, SoundEnd, WireRecord } from './wire';
import { cutOut, PendingSnapshots, snapshotOf, type HeldPicture, type Snapshot, type SnapshotPart } from './snapshot';

const SILENT_US = 250_000;
/** Samples of moving tracks older than this say nothing about how late the view's boxes are. */
const LATE_LIMIT_US = 10_000_000;
/** The longest side of a tile's last picture (`lastPicture`), in pixels: the width the apps reduce theirs to. */
const LAST_PICTURE_SIDE = 960;
const HANDOFF_OVERLAP_US = 500_000;
const HANDOFF_LIMIT_US = 3_000_000;
/**
 * While live is held for the line, its pictures wait for the decoder compressed: a 4K picture is 12 MB once it is decoded, and some
 * KB before. Each is given to it this long before it is due, where the view's decoded memory has the room.
 */
const DECODE_LEAD_US = 150_000;
/** The most of them a view keeps waiting. Two seconds of a line of 30 Mbit/s are 8 MB. */
const WAITING_BYTES_MAX = LIVE_BYTES_MAX / 2;
/** How long a main live lane waits for its first live keyframe before opening a temporary SD bridge alongside it. */
const KEY_WAIT_MS = 1_500;

export type LiveDecoderDiagnostic = DecoderDiagnostic & { profile: Profile };

/**
 * Where a view stands, for a screen to draw. `live`: a picture of the stream in use has been drawn. `starting`: a
 * stream is asked for and no picture of it has come yet. `waiting`: held back for now, and the view will try again by
 * itself, at `retryAtMs` or when the camera comes back. `stopped`: it will not try again until asked (`retry`) or
 * until the camera's stream settings change. `paused`: out of view or in a hidden tab, asking for nothing.
 */
export type LivePhase = 'starting' | 'live' | 'waiting' | 'stopped' | 'paused';

/**
 * Why a view shows a stream other than the one it would choose, for the camera view's notes:
 * `stepped-down` to sub because pictures fell behind, with the share of them late or dropped over the seconds that
 * decided it; `slow`: they fell behind on main with no sub stream to step down to; `codec`: `stream` cannot be played
 * in this browser (its codec and size as health gives them), and `other` plays instead.
 */
export type StreamNote =
  | { readonly kind: 'stepped-down' | 'slow'; readonly latePercent: number | null }
  | { readonly kind: 'codec'; readonly stream: Profile; readonly codec: string; readonly width: number | null; readonly height: number | null;
      readonly other: Profile; readonly otherCodec: string | null; readonly cause: UnplayableCause }
  | { readonly kind: 'unplayable'; readonly streams: readonly UnplayableStream[] };

/**
 * Why a stream cannot be played here: `browser`, its codec is not one this browser decodes (the support check said
 * no); `decoder`, the browser took its settings and then failed on its first key picture;
 * `setup`, the support check said yes and the decoder could not be set up for it.
 */
export type UnplayableCause = 'browser' | 'decoder' | 'setup';
/**
 * A stream that cannot be played, with its codec and size (the decoder's, else health's): here (`UnplayableCause`),
 * or anywhere for now, `off` when turned off and `offline` when health says so.
 */
export type UnplayableStream = {
  readonly stream: Profile; readonly codec: string | null; readonly width: number | null; readonly height: number | null;
  readonly cause: UnplayableCause | 'off' | 'offline';
};

export type LiveStats = {
  firstMs: number | null;
  reconnectMs: number | null;
  drawn: number;
  /**
   * When the last picture was drawn, on the wall clock (`Date.now()`, which the page shares), or null before the
   * first: a tile out of reach says how long ago.
   */
  lastDrawnAtMs: number | null;
  scoredDrawn: number;
  unclocked: number;
  late: number;
  dropped: number;
  decoded: number;
  decodeQueue: number;
  decoderErrors: number;
  /**
   * Pictures left out for damage while the rest of the stream carried on (`Decoder.repair`): each damaged one and any in the
   * decoder with it. Counted as excluded, not as dropped or among `decoderErrors`.
   */
  decoderRepairs: number;
  decoderDiagnostics: LiveDecoderDiagnostic[];
  workerMs: number;
  latenessUs: number;
  playoutDelayUs: number;
  codec: Codec | null;
  width: number;
  height: number;
  /** Pictures a second in the stream on screen, from their own times, once measured: what a camera's text says. */
  sourceFps?: number;
  profile: Profile;
  clock: ClockReading | null;
  /** Which of the window's live connections it comes on, 1 to 4 (`LiveSpread`); null while it has none. */
  connection: number | null;
  status: string;
  received: number;
  /** Media bytes (picture data and parameter sets) of every picture taken from the socket for the view, cumulative. */
  receivedBytes: number;
  excluded: number;
  /** Pictures not decoded yet. */
  compressedBytes: number;
  /** Compressed pictures since the last good key, kept to carry on past a damaged one (`Decoder.keptBytes`). */
  keptBytes: number;
  decodedBytes: number;
  canvasBytes: number;
  reason: SelectionReason;
  sampledAtMs: number;
  decoderBytesSum: number;
  decoderPicturesSum: number;
  decoderSamples: number;
  stepDowns: number;
  /**
   * Detection boxes on the last picture drawn (`ptsUs`, null before the first): how many, how many faint (not moving)
   * and dashed, labelled, with a stub or a notch, and their tier; and the time of the last picture that had any box.
   */
  boxes: BoxCounts & { ptsUs: number | null; lastBoxPtsUs: number | null };
  /**
   * The live hold for boxes: the hold now, where it is going, what the boxes need (one period plus the
   * analysis delay, uncapped) and the most the view can hold now (0.4 s, or what its queue carries); and how far behind
   * the boxes are, or null when they are not (17.4), all in µs. `lineUs`: what the pictures need to play evenly on a slow line,
   * 0 once they need nothing more and the hold is on its way back, or null while live isn't held for that.
   */
  boxHold: { us: number; targetUs: number; neededUs: number; capUs: number; behindUs: number | null; measured: boolean; lineUs: number | null };
  phase: LivePhase;
  /**
   * What holds the view back, or null: a code from the server (`unavailable`, `rate_limited`, `not_found`,
   * `invalid_value`, `forbidden`, …), `camera-off` (health says the streams it could use are turned off),
   * `disconnected` (the media connection is down), `decoder` (both streams failed in the decoder), `unsupported` (no
   * stream in a codec this browser decodes) or `signed-out`. Set on a live view when a change of stream is held back.
   */
  heldBy: string | null;
  /** When the view tries again by itself, in milliseconds since 1970 (as `Date.now()`), or null when not on a timer. */
  retryAtMs: number | null;
  /** Why the view shows the stream it shows, when that is not the one it would choose, or null. */
  note: StreamNote | null;
  /**
   * The presentation time of the last picture drawn, in the server's microseconds (the time base recorded pictures
   * use), or null before the first. Kept while the view is paused, so a screen switching from recorded playback to
   * live compares it only once `drawn` has moved on.
   */
  lastPtsUs: number | null;
  /**
   * The wanted live lane is connected and waiting for a live keyframe (at start, after a retained still, or recovering
   * from a decode error): not a stalled or stopped stream.
   */
  waitingForKey?: boolean;
};

export type DrawSample = {
  delayUs: number | null;
  ingressDelayUs: number | null;
  drawUs: number;
  dueUs: number;
  draw: number;
  receipt: number;
  receiveUs?: number;
  readyUs?: number;
  startedUs: number;
  finishedUs: number;
  source: DrawTick['source'];
};
type DrawTick = { source: 'animation' | 'ready' | 'deadline'; firedUs: number; animationMs?: number; lanes: number[] };
type WindowPictures = {
  drawn: number; dropped: number; excluded: number; carriedIn: { drawn: number; dropped: number };
};
type WindowReadout = WindowPictures & { received: number; inFlight: number; overdue: number };
const windowPictures = () => ({ drawn: 0, dropped: 0, excluded: 0, carriedIn: { drawn: 0, dropped: 0 } });
export type LiveMeasurement = { stats: LiveStats[]; samples: DrawSample[][]; pictures: WindowReadout[]; keyArrivalsUs: number[][]; ticks: DrawTick[] };

export type LiveTarget = {
  cameraId: string;
  profile?: Profile;
  display?: DeviceSize;
  autoFallback?: boolean;
  playoutDelayUs?: number;
  measurement?: 'draws' | 'ticks' | 'presentation';
  health?: Record<Profile, StreamHealth>;
  /**
   * Keep the last picture drawn, to draw it again at once when its view changes (the camera screen's zoom)
   * rather than at the next picture. One decoded picture held per view; for one large view, not a grid.
   */
  keepPicture?: boolean;
  /** A grid tile: its boxes follow the owner's choice for the grid. */
  tile?: boolean;
  /** What the canvas of a grid tile or an open camera holds from the start; each change comes as one message (`place`), never by its size alone. */
  place?: TilePlace;
  canvas: OffscreenCanvas;
};

type Stamp = Pick<FrameInfo, 'ptsUs' | 'arrivalUs' | 'captureUs'>;
type Slot = {
  index: number;
  samples?: DrawSample[];
  keyArrivalsUs?: number[];
  measuredReceipt: number;
  window: WindowPictures;
  defaultDelayUs: number;
  target: LiveTarget;
  stats: LiveStats;
  context: CanvasContext;
  memory: ReturnType<typeof liveDecodedPool.lane>;
  current?: number;
  wanted?: number;
  message: string;
  last?: FrameInfo;
  /** When the picture last drawn was taken, on this device's clock: one the server had kept is older than its drawing. */
  lastTakenAtMs?: number;
  lastAlignedPts?: number;
  lastDrawUs?: number;
  disconnectedAt?: number;
  unsupported: Map<Profile, Set<Codec>>;
  /**
   * Streams whose decoder took their settings and then failed on the first key picture, with the codec and size the
   * stream sent. Not asked for again on a timer: only on evidence it may play
   * now, new settings in health or the person choosing it (`select`, `tryMain`), or a reload.
   */
  undecodable: Map<Profile, { codec: Codec; width: number | null; height: number | null; cause: 'decoder' | 'setup' }>;
  /** The stream the usual rule would show were both playable, as the last choice found it: what a codec note is about. */
  preferred?: Profile | null;
  active: boolean;
  pressure: DecoderPressure;
  /**
   * Pictures counted late or dropped that would have been neither but for a damaged one before them, whose group was
   * decoded again, or for the way from the server (half a round trip, and on a grid tile however long it took: `LinePressure`
   * judges that): the stream's fault or the line's, not this device's, so they don't count towards a step down.
   */
  excused: number;
  pressureEligible: boolean;
  /** A grid tile that shows main by its size, and has a sub stream to step down to. */
  lineEligible: boolean;
  /** This device had no time to take its pictures in when they were last counted: that they came late may be its own doing. */
  busy: boolean;
  terminated?: boolean;
  stopReason?: string;
  failed: Set<Profile>;
  /** Streams the server closed as unavailable while health did not say they were off. Cleared by the retry timer. */
  lost: Set<Profile>;
  lostReason?: string;
  /** Streams the server refused for a reason that asking again cannot change, each with the code it gave. */
  refused: Map<Profile, string>;
  backoff: Backoff;
  retryTimer?: ReturnType<typeof setTimeout>;
  retryAt?: number;
  /** While main waits for its first live keyframe, fires after KEY_WAIT_MS to show SD alongside it. */
  bridgeTimer?: ReturnType<typeof setTimeout>;
  bridgeRetryAt?: number;
  /** When the view began drawing the stream it wants with nothing held back; its backoff resets after five seconds. */
  drawingSince?: number;
  /** Snapshots waiting for the next picture painted (the camera screen's Snapshot). */
  snapshots?: PendingSnapshots;
  /** The part of the picture drawn (a zoom, a cropped tile), or null for the whole of it. */
  view: PictureView | null;
  /** A grid tile's whole picture in device pixels, the size its stream is chosen for; without it the canvas's. */
  picture?: DeviceSize;
  /** The tile's picture is being dragged to frame it: its pictures are kept as with `keepPicture`. */
  framing?: boolean;
  /**
   * The last picture drawn, kept with the boxes drawn on it (with `keepPicture`: the camera view) until the next picture
   * replaces it, the view stops for good or the engine closes: a change of view, size or box settings draws it again,
   * even after the tab was hidden or the connection dropped (whose lanes, and their boxes, are gone by then). So a
   * stalled view never shows boxes the settings no longer allow. Let go without a replacement, the picture is drawn
   * alone first (`letGoKept`).
   */
  kept?: { frame: VideoFrame; ptsUs: number; boxes: readonly DrawnBox[]; bytes: number; release: () => void };
  /**
   * A view without `keepPicture` (a grid tile) keeps no decoded picture, but the last one as drawn without boxes: a copy of
   * its canvas, the part it was drawn through and its boxes, outside the decoded share (so its live hold has the room a
   * view without boxes has). Made with each picture that has boxes, and otherwise when the view or the size first changes
   * after it. New box settings, a new view and a new size are all drawn from it, so a camera that has stopped keeps its
   * last picture through them, black only where the canvas held nothing. The next picture replaces it.
   */
  clean?: { context: CanvasContext; view: PictureView | null; boxes: readonly DrawnBox[] };
  textFrame?: TextFrame;
  /** Test build only: the furthest any live picture was drawn off the proportions its tile gave it (`BoxProbe`). */
  offProportion?: number;
  /** The boxes last drawn, for the probe. */
  places: DrawnBoxPlace[];
  /** Draws the boxes on this canvas, and keeps its labels' places from one picture to the next. */
  painter: BoxPainter;
  /** The view's live hold for boxes, kept across the lanes that serve it (a switch of stream keeps it). */
  hold: LiveHold;
  /** Whether the view draws boxes now (`updateHold`): its pictures are taken so one with boxes can be kept. */
  drawsBoxes: boolean;
  /** `left_object` and `object_removed` event regions for this view. */
  eventRegions: readonly EventRegion[];
  /** Where its sound goes while it is heard, and the lane it comes from. */
  ear?: { feed: SoundFeed; lane?: number; fault: (fault: SoundFault | { code: string }) => void };
};

class LiveLane {
  readonly decoder: Decoder;
  readonly overlays = new Overlays();
  private readonly ready: LiveReadyQueue<FrameInfo>;
  private epoch?: number;
  private sequence?: number;
  private waiting = true;
  keyWaitStartedAt = performance.now();
  private waitingAfterOverflow = false;
  /**
   * Between a reset key and the next picture: the Tracks records there are the seed (each active track's last samples,
   * a still track's up to seconds old), which says nothing about how late analysis is now, so it never feeds the hold.
   */
  private seeding = false;
  private lastPts = -Infinity;
  private lastObservedPts?: number;
  private observedPeriod = 0;
  /** The picture interval as measured, with no floor: what the hold counts in (a 120 fps stream's 8.3 ms). */
  private observedInterval = 0;
  private alignmentUs = 0;
  private presentationFloor = -Infinity;
  private first = true;
  private liveDecodedAt?: number;
  /** The clock as last read, for how late a picture is when it is dropped. */
  private clock: ClockReading | null = null;
  pictureBytes = 0;
  /** What this lane's boxes need held, from its own Timing and records: the view's hold follows it once it is shown. */
  readonly need = new HoldNeed();
  /** How late its pictures come, and what that needs held. */
  readonly lateness = new PictureNeed();
  /** A picture waits for the decoder until it is nearly due (`feeds`). */
  private waits = false;
  /** When its first live picture was presented, on this device's clock. */
  private shownAt?: number;
  /** A picture of this lane has been presented. */
  drawn = false;
  /** A refused SD addition is only tried again after main has received a live keyframe. */
  bridgeRefused = false;

  private readonly openedUs = monotonicUs();
  /** Its live pictures as they arrive, whatever the decoder makes of them. */
  readonly arrivals = new Arrivals();
  private readonly stamps: Stamp[] = [];
  private format?: { codec: Codec; width: number; height: number; config: Picture['config'] };
  /** The codec and size of the pictures this lane was sent (the last picture's header), or undefined before one. */
  get sent() { return this.format && { codec: this.format.codec, width: this.format.width, height: this.format.height }; }

  constructor(readonly lane: Lane, readonly slot: Slot, private readonly fail: (error: Error, diagnostic?: DecoderDiagnostic) => void,
    private readonly readyChanged: (frame?: FrameInfo) => void, private readonly sizeChanged: () => void,
    private readonly onOverflow?: () => void) {
    this.ready = new LiveReadyQueue((info, countDrop, overdue) => this.discard(info, countDrop, overdue), undefined, slot.memory);
    this.decoder = new Decoder((frame, info) => {
      const started = performance.now();
      slot.stats.decoded++;
      if (this.first && info.liveEdge) this.liveDecodedAt ??= monotonicUs();
      if (__SW_TEST_HOOKS__ && slot.samples) info.readyAtUs = Math.round((performance.timeOrigin + started) * 1000);
      const bytes = frameBytes(frame, info.bitDepth);
      if (bytes !== this.pictureBytes) {
        this.pictureBytes = bytes;
        this.sizeChanged();
      }
      const admitted = this.ready.push(frame, info, this.first, readyLimit(this.playoutDelayUs, this.framePeriod), info.bitDepth, bytes);
      this.readyChanged(admitted ? info : undefined);
      slot.stats.workerMs += performance.now() - started;
    }, fail, (ms) => { slot.stats.workerMs += ms; }, (submitted, next) => this.feeds(submitted, next), lane.allow_reorder, (info) => this.discard(info, true), true,
      (leftOut) => {
        slot.stats.decoderRepairs++;
        // Lost to damage on the way here, not dropped for want of time.
        this.discard(leftOut, false);
      });
  }

  /**
   * Whether `next` goes to the decoder now: always, unless live is held for the line and it isn't due soon. Nothing is held
   * before the view has a picture to show (it opened, resumed, or starts again after a damaged one).
   */
  private feeds(submitted: number, next: Picture) {
    const { hold, memory, kept } = this.slot;
    if (!hold.forLine || !this.clock || next.still || (this.first && !this.incoming)) return true;
    const wait = this.alignedPts(next.ptsUs) + hold.value - this.clock.offsetUs - monotonicUs();
    const decoded = this.ready.length + submitted;
    // Always the next one, and more only where the view's decoded memory has the room.
    const fits = !decoded || decoded + (kept ? 1 : 0) + 1 <= Math.floor(memory.room / Math.max(1, this.pictureBytes));
    if (wait <= 0 || (wait <= DECODE_LEAD_US && fits)) return true;
    this.waits = true;
    return false;
  }

  /** Gives the decoder what waited for its time, or for the place of a picture that has now been drawn. */
  feedWaiting() {
    if (!this.waits) return;
    this.waits = false;
    this.decoder.resume();
  }

  /** It has just come on the screen, where it begins with a rush: that says nothing about the decoder. */
  settling(now: number) { return this.shownAt === undefined || now - this.shownAt < LINE.settling * 1_000_000; }

  private get incoming() { return this.slot.current !== undefined && this.slot.current !== this.lane.lane; }

  private discard(info: Pick<FrameInfo, 'still' | 'receipt'> & Partial<Pick<FrameInfo, 'ptsUs' | 'repairMs' | 'receivedAtUs'>>, countDrop: boolean, overdue = false) {
    if (info.still) return;
    const kind = countDrop && !this.incoming ? 'dropped' : 'excluded';
    this.slot.stats[kind]++;
    if (kind === 'dropped' && overdue && info.ptsUs !== undefined && this.clock &&
        this.excuses(monotonicUs() + this.clock.offsetUs - this.alignedPts(info.ptsUs), info, this.clock)) this.slot.excused++;
    if (!__SW_TEST_HOOKS__ || info.receipt === undefined) return;
    if (info.receipt > this.slot.measuredReceipt) this.slot.window[kind]++;
    else if (kind === 'dropped') this.slot.window.carriedIn.dropped++;
  }

  get decodedBytes() { return this.ready.retainedBytes; }
  /** True before the lane has received a live (non-still) keyframe, or after a reset waiting for the next keyframe. */
  get waitingForKey() { return this.waiting; }
  get ordinaryKeyWait() { return this.waiting && !this.waitingAfterOverflow; }
  /** Whether a picture shown `delayUs` after its time is late: past the budget, and past the view's own hold. */
  late(delayUs: number) { return delayUs > Math.max(LIVE_DELAY_BUDGET_US, this.playoutDelayUs + 20_000); }
  /** Whether a late picture is so for no fault of this device (`Slot.excused`). */
  excuses(delayUs: number, { ptsUs = 0, repairMs = 0, receivedAtUs }: Partial<FrameInfo>, clock: ClockReading) {
    const came = this.slot.target.tile && !this.slot.busy && receivedAtUs !== undefined ? receivedAtUs + clock.offsetUs - this.alignedPts(ptsUs) : 0;
    return !this.late(delayUs - repairMs * 1000 - Math.max(clock.rttUs / 2, came));
  }
  get playoutDelayUs() { return Math.max(this.slot.hold.value, this.slot.target.playoutDelayUs ?? this.slot.defaultDelayUs); }
  alignedPts(pts: number) { return Math.max(pts, this.presentationFloor) + this.alignmentUs; }
  get readyCount() { return this.ready.length; }
  /** The server time of what is shown now less the time now: what the sound goes with (`SoundFeed.lag`). */
  shownLagUs(clock: ClockReading) { return clock.offsetUs - this.alignmentUs - this.playoutDelayUs; }

  nextDue(now: number, clock: ClockReading | null, outgoing?: LiveLane) {
    const picture = this.ready.nextPicture;
    if (!picture) return;
    const forceAt = this.first && outgoing && now < this.openedUs + HANDOFF_LIMIT_US ?
      this.openedUs + HANDOFF_LIMIT_US : Infinity;
    const handoff = this.handoff(now, outgoing);
    if (!handoff) return Math.min(forceAt, (this.slot.lastDrawUs ?? now) + SILENT_US);
    if (picture.ptsUs < Math.max(this.lastPts, handoff.floor) || !clock || picture.still) return now;
    const hold = this.first && !outgoing ? 0 : this.playoutDelayUs;
    return Math.min(forceAt, Math.max(picture.ptsUs, handoff.presentationFloor) + handoff.alignment + hold - clock.offsetUs);
  }
  countPendingAt(cutoffUs: number, afterReceipt: number, counts: Pick<WindowReadout, 'inFlight' | 'overdue'>) {
    if (!__SW_TEST_HOOKS__) return;
    const classify = ({ ptsUs, still, receipt }: FrameInfo) => {
      if (still || receipt === undefined || receipt <= afterReceipt) return;
      if (this.alignedPts(ptsUs) + LIVE_DELAY_BUDGET_US > cutoffUs) counts.inFlight++;
      else counts.overdue++;
    };
    this.ready.visit(classify);
    this.decoder.visitPending(classify);
  }

  holdOutgoing(now: number) {
    if (this.liveDecodedAt === undefined || !this.first) return false;
    if (now - this.openedUs >= HANDOFF_LIMIT_US) return true;
    const holdAt = Math.max(this.liveDecodedAt, this.openedUs + HANDOFF_OVERLAP_US);
    return now >= holdAt && now - holdAt < SILENT_US;
  }
  discardQueued() { this.ready.clear(false); }
  get sourceFps() { return this.observedInterval > 0 ? 1_000_000 / this.observedInterval : undefined; }

  private get framePeriod() {
    return this.observedPeriod || 1_000_000 / Math.max(1, this.slot.target.health?.[this.lane.stream].probe.fps ?? 20);
  }

  private pairOffset(outgoing: LiveLane, period: number) {
    function pairs(incoming: Stamp[], old: Stamp[], field: 'arrivalUs' | 'captureUs', tolerance: number) {
      const result: number[] = [];
      for (const sample of incoming) {
        const time = sample[field];
        if (time === null) continue;
        let distance = tolerance;
        let offset: number | undefined;
        for (const ref of old) {
          const prior = ref[field];
          if (prior === null || Math.abs(prior - time) > distance) continue;
          distance = Math.abs(prior - time);
          offset = ref.ptsUs - prior - (sample.ptsUs - time);
        }
        if (offset !== undefined && Math.abs(offset) < 500_000) result.push(offset);
      }
      return result.sort((a, b) => a - b);
    }

    const captures = pairs(this.stamps, outgoing.stamps, 'captureUs', period / 2);
    const values = captures.length >= 2 ? captures : pairs(this.stamps, outgoing.stamps, 'arrivalUs', period * 0.75);
    return values[Math.floor(values.length / 2)];
  }

  clear(countDrops = true) {
    this.reset(countDrops);
    this.seeding = false;
    this.epoch = undefined;
    this.format = undefined;
  }

  /** `keepOverlays` for a restart of the decoder inside an epoch: its track history still holds. */
  reset(countDrops = true, keepOverlays = false) {
    this.decoder.clear((info) => this.discard(info, countDrops));
    this.ready.clear(countDrops);
    if (!keepOverlays) this.overlays.clear();
    this.sequence = undefined;
    if (!this.waiting) this.keyWaitStartedAt = performance.now();
    this.waiting = true;
    this.waitingAfterOverflow = false;
    this.lastPts = -Infinity;
    this.lastObservedPts = undefined;
    this.observedPeriod = 0;
    this.observedInterval = 0;
    this.alignmentUs = 0;
    this.presentationFloor = -Infinity;
    this.liveDecodedAt = undefined;
    this.first = true;
    this.stamps.length = 0;
  }

  receive(record: WireRecord, clock: ClockReading | null) {
    this.clock = clock;
    const { payload } = record;
    if (payload.kind === 'timing') {
      if (this.epoch === record.epoch) throw new Error('Duplicate timing for the live epoch.');
      this.epoch = record.epoch;
      this.format = undefined;
      this.need.timing(payload.periodUs, payload.delayUs);
      // The lane on screen moves the view's hold at once; an incoming one only when it takes over.
      if (this.slot.current === this.lane.lane) this.slot.hold.follow(this.need, monotonicUs(), this.lateness);
      this.reset();
      return;
    }
    if (record.epoch !== this.epoch) throw new Error('Live record arrived before its epoch timing.');
    if (payload.kind === 'sound') return;
    if (payload.kind === 'tracks') {
      this.overlays.push(payload);
      if (clock && !this.seeding) {
        const now = monotonicUs();
        this.need.observe(now + clock.offsetUs - payload.sampleUs, now);
        if (this.slot.current === this.lane.lane) this.slot.hold.check(now);
      }
      return;
    }

    this.seeding = payload.reset;
    const hadFrames = !this.waiting;
    if (payload.reset) this.reset(true, false);
    const overflow = this.decoder.length >= LIVE_QUEUE_MAX ||
      this.decoder.retainedBytes + payload.data.buffer.byteLength > LIVE_BYTES_MAX;
    if (!payload.reset && ((this.sequence !== undefined && payload.sequence !== this.sequence + 1) || overflow)) {
      this.reset(true, true);
    }
    if (overflow) {
      this.waitingAfterOverflow = true;
      if (hadFrames) this.onOverflow?.();
    }
    if (payload.config.length) {
      this.format = { codec: payload.codec, width: payload.width, height: payload.height, config: payload.config.slice() };
    }
    if (__SW_TEST_HOOKS__ && payload.key && !this.drawn && testFailKeys.includes(this.lane.stream)) {
      this.fail(new DOMException('Decoding failed (test).', 'EncodingError'));
      return;
    }
    let picture = payload;
    const receipt = payload.still ? undefined : ++this.slot.stats.received;
    if (!payload.still) this.arrivals.add(payload.sequence, payload.arrivalUs, monotonicUs() / 1_000_000);
    // Those since the last key that a stream begins with are old when they are sent.
    if (payload.liveEdge && clock) {
      const now = monotonicUs();
      this.lateness.observe(now + clock.offsetUs - this.alignedPts(payload.ptsUs), now);
    }
    this.slot.stats.receivedBytes += payload.data.byteLength + payload.config.byteLength;
    if (this.waiting) {
      const format = this.format;
      if (!payload.key || !format || format.codec !== payload.codec ||
          format.width !== payload.width || format.height !== payload.height) {
        // Non-keyframes arriving while waiting for a keyframe (after a still or decode recovery) are not decoder drops.
        this.discard({ still: payload.still, receipt: __SW_TEST_HOOKS__ && this.slot.samples ? receipt : undefined }, false);
        return;
      }
      if (!payload.config.length) picture = { ...payload, config: format.config };
    }
    if (__SW_TEST_HOOKS__ && receipt !== undefined && payload.key && payload.liveEdge && this.slot.keyArrivalsUs && this.slot.keyArrivalsUs.length < 256) {
      this.slot.keyArrivalsUs.push(payload.arrivalUs);
    }
    this.decoder.push({ ...picture, receivedAtUs: monotonicUs(), ...(__SW_TEST_HOOKS__ && this.slot.samples && { receipt }) });
    if (payload.still && !this.waiting) this.keyWaitStartedAt = performance.now();
    this.waiting = payload.still;
    if (!this.waiting) {
      this.bridgeRefused = false;
      this.waitingAfterOverflow = false;
    }
    this.sequence = payload.sequence;
    if (payload.liveEdge) {
      if (this.lastObservedPts !== undefined) {
        this.observedPeriod = estimatePeriod(this.observedPeriod, payload.ptsUs - this.lastObservedPts);
        this.observedInterval = estimatePeriod(this.observedInterval, payload.ptsUs - this.lastObservedPts, 1_000);
      }
      this.lastObservedPts = payload.ptsUs;
      const { ptsUs, captureUs, arrivalUs } = payload;
      this.stamps.push({ ptsUs, captureUs, arrivalUs });
      if (this.stamps.length > 12) this.stamps.shift();
    }
  }

  private handoff(now: number, outgoing?: LiveLane) {
    const prior = this.slot.lastAlignedPts;
    let alignment = this.alignmentUs;
    if (!this.first || prior === undefined) return { alignment, floor: -Infinity, presentationFloor: this.presentationFloor };
    const period = this.framePeriod;
    if (outgoing && now - this.openedUs >= HANDOFF_LIMIT_US) {
      // Once the outgoing picture is held, a nearby frame needs only its
      // overlap clamped. Older prerequisites cannot move the server timeline.
      return { alignment: 0, floor: prior - period, presentationFloor: prior };
    }
    const fresh = outgoing && now - (this.slot.lastDrawUs ?? 0) < SILENT_US;
    if (fresh) {
      const offset = this.pairOffset(outgoing, period);
      if (offset === undefined) return;
      alignment = Math.max(-500_000, Math.min(500_000, outgoing.alignmentUs + offset));
    }
    return { alignment, floor: handoffFloor(prior, alignment, period, !!fresh), presentationFloor: this.presentationFloor };
  }

  /** `hold`: the picture taken stays counted in the view's decoded budget until its `release` (a kept picture). */
  present(now: number, clock: ClockReading | null, outgoing?: LiveLane, keep = false) {
    this.clock = clock;
    // The view's hold moves with the lane it shows; an incoming lane presents against it as it stands.
    if (!outgoing) {
      // What the queue can take now (less while others hold the pool), at the stream's measured interval.
      this.slot.hold.room(holdRoomUs(this.slot.memory.room, this.pictureBytes, this.observedInterval || this.framePeriod,
        this.slot.kept !== undefined || keep));
      const late = (picture?: Pick<FrameInfo, 'ptsUs' | 'still'>) =>
        picture && clock && !picture.still ? now + clock.offsetUs - this.alignedPts(picture.ptsUs) : undefined;
      this.slot.hold.lineRoom((this.decoder.retainedBytes > WAITING_BYTES_MAX && late(this.decoder.staysWithin(WAITING_BYTES_MAX))) || Infinity);
      this.slot.hold.advance(now, late(this.ready.nextPicture));
    }
    this.feedWaiting();
    const hold = this.playoutDelayUs;
    if (!this.ready.length) return null;
    // Never cut over from a live outgoing stream (e.g. an SD bridge) onto a retained still picture.
    if (outgoing?.drawn && this.ready.nextPicture?.still) {
      this.ready.clear(false);
      return null;
    }
    const handoff = this.handoff(now, outgoing);
    if (!handoff) return null;
    const delay = this.first && !outgoing ? 0 : hold;
    const shift = clock ? handoff.alignment + delay - clock.offsetUs : -Infinity;
    const tolerance = Math.max(20_000, LIVE_DELAY_BUDGET_US - delay);
    const selected = this.ready.take(now, shift, Math.max(this.lastPts, handoff.floor),
      !clock || (this.first && !outgoing), tolerance, !outgoing, handoff.presentationFloor, keep);
    if (selected) {
      this.alignmentUs = handoff.alignment;
      this.presentationFloor = handoff.presentationFloor;
      if (!clock) selected.dueUs = now;
      this.lastPts = selected.info.ptsUs;
      // Shown at once (a start, or a start again after a break in the pictures): the hold builds again from nothing,
      // so the pictures after it are never stopped while it does. A retained still leaves `first` true so the real
      // live keyframe later runs normal handoff.
      if (this.first && !outgoing) this.slot.hold.restart(now, clock && !selected.info.still ? now + clock.offsetUs - this.alignedPts(selected.info.ptsUs) : 0);
      if (!selected.info.still) {
        this.first = false;
        this.shownAt ??= now;
      }
      this.drawn = true;
      this.slot.undecodable.delete(this.lane.stream);
    }
    return selected;
  }
}

/** Test build only: streams whose key pictures fail as a decoder fails on them, until one is drawn (`setTestFailKeys`). */
let testFailKeys: readonly Profile[] = [];
/**
 * Test build only: every live view's `profiles` streams fail on each key picture before
 * one is drawn, as a decoder that took the stream's settings and cannot decode its pictures does.
 */
export function setTestFailKeys(profiles: readonly Profile[]) {
  if (__SW_TEST_HOOKS__) testFailKeys = profiles;
}

/** Test build only: a share of pictures every view counts as late (`setTestLate`). */
let testLate = 0;
/** Test build only (for the browser specs): every live view counts `share` (0 to 1) of its pictures as late, as if they were. */
export function setTestLate(share: number) {
  if (__SW_TEST_HOOKS__) testLate = Math.max(0, Math.min(1, share));
}

/** One live socket can present several independent canvases within one tab. */
export class LiveEngine {
  private socket?: MediaChannel;
  private retry?: ReturnType<typeof setTimeout>;
  private retryAt?: number;
  private readonly backoff = new Backoff();
  private readonly replacementBackoff = new Backoff();
  private lastHealthy?: number;
  private healthySince?: number;
  private readonly lanes = new Map<number, LiveLane>();
  private readonly slots: Slot[];
  private nextLane = 0;
  private pendingSet?: { request: number; key: string };
  private subscribeRetry?: ReturnType<typeof setTimeout>;
  private subscribeRetryAt?: number;
  private refusalCode = '';
  private initial = true;
  private frame = 0;
  private deadline?: ReturnType<typeof setTimeout>;
  /** While hidden: when the connection closes to give the window's slot back (`HIDDEN_RELEASE_MS`). */
  private hiddenRelease?: ReturnType<typeof setTimeout>;
  private deadlineUs = Infinity;
  private disposed = false;
  private readonly dueSlots = new Set<Slot>();
  private ticks?: DrawTick[];
  private gridDelayUs = 0;

  constructor(private readonly info: Info, private readonly codecs: Codec[], targets: LiveTarget[], private readonly started: number,
    private readonly session: MediaSession, private visible: boolean) {
    if (__SW_TEST_HOOKS__ && targets.some(({ measurement }) => measurement === 'ticks')) this.ticks = [];
    this.slots = targets.map((target, index) => {
      const context = target.canvas.getContext('2d', { alpha: false });
      if (!context) throw new Error('Canvas 2D is unavailable.');
      const stats = {
        firstMs: null, reconnectMs: null, drawn: 0, lastDrawnAtMs: null as number | null, scoredDrawn: 0, unclocked: 0, late: 0, dropped: 0, decoded: 0, decodeQueue: 0,
        decoderErrors: 0, decoderRepairs: 0, decoderDiagnostics: [], workerMs: 0, latenessUs: 0, playoutDelayUs: 0, codec: null, width: 0, height: 0,
        profile: target.profile ?? 'main' as Profile, clock: null, connection: null, status: 'Connecting', received: 0, receivedBytes: 0, compressedBytes: 0, keptBytes: 0, decodedBytes: 0, canvasBytes: 0, reason: 'size' as SelectionReason,
        sampledAtMs: 0, decoderBytesSum: 0, decoderPicturesSum: 0, decoderSamples: 0, stepDowns: 0, excluded: 0,
        boxes: { ...NO_BOXES, ptsUs: null, lastBoxPtsUs: null }, boxHold: { us: 0, targetUs: 0, neededUs: 0, capUs: HOLD_CAP_US, behindUs: null, measured: false, lineUs: null },
        phase: 'starting' as LivePhase, heldBy: null, retryAtMs: null, note: null as StreamNote | null, lastPtsUs: null as number | null,
      };
      const painter = new BoxPainter();
      painter.ratio = target.display?.ratio ?? 1;
      painter.css = target.display?.css ?? null;
      painter.tile = target.tile === true;
      painter.shown = target.place?.marks ? WHOLE : null;
      return { index, samples: __SW_TEST_HOOKS__ && target.measurement ? [] : undefined, keyArrivalsUs: __SW_TEST_HOOKS__ && target.measurement ? [] : undefined,
        measuredReceipt: 0, window: windowPictures(), defaultDelayUs: 0, context, target, stats, message: '', unsupported: new Map(), undecodable: new Map(), active: true,
        memory: liveDecodedPool.lane(),
        pressure: new DecoderPressure(), excused: 0, pressureEligible: false, lineEligible: false, busy: false, failed: new Set<Profile>(), lost: new Set<Profile>(),
        refused: new Map<Profile, string>(), backoff: new Backoff(), view: target.place?.view ?? null, picture: target.place?.picture, places: [], painter,
        hold: new LiveHold(), drawsBoxes: false, eventRegions: [] };
    });
    for (const slot of this.slots) {
      this.updateMemory(slot);
      this.updateHold(slot);
    }
    this.connect();
  }

  /** Views drawing now: laid out and not paused. A paused view (a tile out of view) does not count. */
  get visibleViewCount() {
    if (!this.visible) return 0;
    return this.slots.filter((slot) => this.showing(slot)).length;
  }

  setPageViewCount(count: number) {
    const delay = count > 1 ? DEFAULT_GRID_DELAY_US : 0;
    if (delay === this.gridDelayUs) return;
    this.gridDelayUs = delay;
    for (const slot of this.slots) {
      slot.defaultDelayUs = delay;
      if (slot.target.playoutDelayUs === undefined) slot.pressure.resetSample();
    }
    this.clearDeadline();
    if (this.visible && !this.disposed) this.draw(this.slots, 'ready');
  }

  private textInsets?: TextInsets;

  setTextInsets(insets: TextInsets) {
    this.textInsets = insets;
    for (const slot of this.slots) this.redraw(slot);
  }

  /**
   * A snapshot of target `index`'s picture: the next one painted (the one that replaces the picture on screen, a frame
   * later), whole and at the stream's full size whatever part of it a zoom draws, or `part` of it when given, or null when none is painted within
   * SNAPSHOT_WAIT_MS (a stalled view) or the view closes. A paused view's is the picture it was paused on. With `boxes`,
   * the boxes drawn on screen with that picture are drawn onto it.
   */
  snapshot(index: number, boxes = false, text = false, part?: SnapshotPart | null): Promise<Snapshot | null> {
    const slot = this.slots[index];
    if (!slot || this.disposed) return Promise.resolve(null);
    const config = text ? cameraText(slot.target.cameraId, true) : undefined;
    const coming = fontsComing(config);
    if (coming) return coming.then(() => this.snapshot(index, boxes, text, part));
    if (slot.kept && !this.showing(slot)) {
      const { frame, ptsUs } = slot.kept;
      const shown = boxes ? mergeRegionBoxes(shownBoxes(slot.kept.boxes), slot.eventRegions, ptsUs, boxSettings().on) : null;
      return snapshotOf(frame, ptsUs, shown, config, { ...slot.textFrame, recorded: liveRecording(slot.target.cameraId, slot.textFrame?.stream) }, pictureAspectOf(slot.context, slot.view), part);
    }
    return (slot.snapshots ??= new PendingSnapshots()).wait(undefined, boxes, config, part);
  }

  /**
   * The picture target `index` was paused on, and `part` of it as a file, for Enhance; null when none is kept. From then on it
   * stays until the next picture is drawn: the decoder's pool doesn't take it back, as it may a hidden view's.
   */
  async held(index: number, part: PictureView | null, most: number): Promise<HeldPicture | null> {
    const slot = this.slots[index];
    if (!slot?.kept || this.disposed || this.showing(slot)) return null;
    slot.memory.keeping(undefined);
    const { frame, ptsUs } = slot.kept;
    const { displayWidth: width, displayHeight: height } = frame;
    return { ptsUs, width, height, cut: part ? await cutOut(frame, part, most) : null };
  }

  /** The picture target `index` was paused on is no longer shown: it gives its place in the pool back. One in use has another. */
  letGo(index: number) {
    const slot = this.slots[index];
    if (slot?.kept && !this.showing(slot)) this.letGoKept(slot);
  }

  /**
   * What target `index`'s canvas holds, all of it at once (`TilePlace`), and whether a tile's picture is being dragged to
   * frame it (Arrange). While it is, its pictures are kept from the next one on, so each step is drawn at once and whole.
   */
  place(index: number, { size, view, picture, marks }: TilePlace, framing = false) {
    const slot = this.slots[index];
    if (!slot) return;
    slot.framing = framing;
    slot.picture = picture;
    const shown = marks ? WHOLE : null;
    const marked = slot.painter.shown !== shown;
    slot.painter.shown = shown;
    this.setSize(slot, size, view, marked);
    if (!framing && slot.kept && slot.target.keepPicture !== true) this.letGoFramed(slot);
  }

  /** The canvas's size and the part drawn on it change together, and what is kept of the last picture is drawn for them. */
  private change(slot: Slot, view: PictureView | null, size?: DeviceSize, marked = false) {
    const { canvas } = slot.target;
    const looks = (size ? slot.painter.resized(size) : false) || marked;
    const sized = size !== undefined && (canvas.width !== size.width || canvas.height !== size.height);
    const moved = !sameView(slot.view, view);
    if ((sized || moved) && !slot.kept && !slot.clean && slot.stats.firstMs !== null && !this.disposed) this.setClean(slot, this.copyClean(slot, []));
    if (sized) {
      canvas.width = size.width;
      canvas.height = size.height;
    }
    slot.view = view;
    if ((slot.kept || slot.clean) && !this.disposed) {
      if (sized || moved || looks) this.redraw(slot);
    } else if (sized || looks) {
      // Nothing was drawn yet, or no copy could be made: the canvas is clear, and so are the places the probe reads.
      slot.places.length = 0;
      slot.painter.forget();
    }
    this.updateHold(slot);
  }

  /** Framing has ended: the decoded picture kept for it goes back to the pool now, its boxes kept with a copy of the canvas. */
  private letGoFramed(slot: Slot) {
    const { boxes } = slot.kept!;
    if (!this.disposed && (boxes.length || slot.stats.boxes.drawn)) {
      paint(slot.context, slot.kept!.frame, slot.view);
      this.setClean(slot, this.copyClean(slot, boxes));
    }
    this.releaseKept(slot);
    if (slot.clean) this.redraw(slot);
  }

  /** The kept picture (or a tile's copy of it) drawn again through the slot's view, at its size, with its boxes. */
  private redraw(slot: Slot) {
    const { kept, clean } = slot;
    if (kept) paint(slot.context, kept.frame, slot.view);
    else if (clean) redrawHeld(slot.context, clean.context, clean.view, slot.view);
    else return;
    const pts = kept?.ptsUs ?? slot.stats.boxes.ptsUs;
    const visible = shownBoxes((kept ?? clean)!.boxes);
    const merged = pts === null ? visible : mergeRegionBoxes(visible, slot.eventRegions, pts, boxSettings().on);
    const boxes = this.paintAnnotations(slot, merged, pts ?? undefined);
    slot.stats.boxes = { ...boxes, ptsUs: slot.stats.boxes.ptsUs, lastBoxPtsUs: slot.stats.boxes.lastBoxPtsUs };
  }

  private paintAnnotations(slot: Slot, boxes: readonly DrawnBox[], pts?: number) {
    const id = slot.target.cameraId;
    const frame = { ...slot.textFrame, recorded: liveRecording(id, slot.textFrame?.stream) };
    // A grid tile's text is drawn by the page, over all its pictures and only when it changes (`tile-text.ts`).
    const layout = textFor(slot.context, slot.painter, slot.target.tile ? undefined : cameraText(id), frame, this.textInsets);
    const drawing = slot.painter.draw(slot.context, boxes, slot.view, __SW_TEST_HOOKS__ ? slot.places : undefined, { pts, exclude: layout.rects });
    paintText(slot.context, layout, slot.painter.ratio);
    return drawing;
  }

  /** What a press at `x`, `y` (fractions of target `index`'s canvas), made at `at`, is on in the drawing on screen then. */
  hit(index: number, x: number, y: number, touch: boolean, against: HitGeometry | null = null, at: number | null = null): HitAnswer {
    return this.slots[index]?.painter.hit(x, y, touch, against, at) ?? HIT_UNANSWERED;
  }

  /** The box under the pointer on target `index`, or none: the kept picture is drawn again at once with it. */
  setFocus(index: number, focus: BoxFocus | null) {
    const slot = this.slots[index];
    if (!slot || sameFocus(slot.painter.focus, focus)) return;
    slot.painter.focus = focus;
    if ((slot.kept || slot.clean) && !this.disposed) this.redraw(slot);
  }

  /**
   * Whether the view draws boxes now (boxes on, a class chosen, a tier for its canvas, not a tile kept out of them),
   * and so whether it holds its pictures for them ("Boxes exact"): its hold rises to its target or falls to none. "Picture
   * soonest" isn't held for a slow line either.
   */
  private updateHold(slot: Slot) {
    const settings = boxSettings();
    const drawing = anyBoxes(settings) && slot.painter.drawsAny(slot.target.canvas.width, slot.view, settings.style);
    slot.drawsBoxes = drawing;
    slot.hold.set(drawing, settings.live === 'exact');
  }

  /** No boxes on the canvas while its picture is compared with an enhanced one. */
  hideBoxes(hidden: boolean) {
    for (const slot of this.slots) {
      if (slot.painter.hidden === hidden) continue;
      slot.painter.hidden = hidden;
      if (!this.disposed) this.redraw(slot);
    }
  }

  /** The owner's box settings changed (`setBoxSettings`): every view's hold follows, and a kept picture is drawn again. */
  boxesChanged() {
    for (const slot of this.slots) {
      this.updateHold(slot);
      if ((slot.kept || slot.clean) && !this.disposed) this.redraw(slot);
    }
  }

  /** The events player's event on target `index`, by its tracks' IDs, or null; the kept picture is drawn again with it. */
  setEventTracks(index: number, tracks: readonly string[] | null) {
    const slot = this.slots[index];
    if (!slot) return;
    slot.painter.event = tracks ? new Set(tracks) : null;
    if ((slot.kept || slot.clean) && !this.disposed) this.redraw(slot);
  }

  /** `left_object` and `object_removed` event regions on target `index`; redraws the kept picture when changed. */
  setEventRegions(index: number, regions: readonly EventRegion[]) {
    const slot = this.slots[index];
    if (!slot || sameEventRegions(slot.eventRegions, regions)) return;
    slot.eventRegions = regions;
    if ((slot.kept || slot.clean) && !this.disposed) this.redraw(slot);
  }

  /**
   * Hear target `index`: its sound goes to `port`, following the picture on screen from one stream to the other. Only
   * a lane the server has already accepted is asked for its sound, so the picture neither waits for it nor depends on it.
   */
  hear(index: number, port: MessagePort | null, baseUs: number, fault: (fault: SoundFault | { code: string }) => void) {
    const slot = this.slots[index];
    if (!slot || this.disposed) return;
    slot.ear?.feed.close();
    slot.ear = port ? { feed: new SoundFeed(port, baseUs, fault), fault } : undefined;
    this.listen();
  }

  /** Keeps what the server is asked to send sound for, and what the feed takes, at the lane on screen. */
  private listen() {
    const slot = this.slots.find(({ ear }) => ear);
    if (!slot && !this.listened) return;
    this.listened = slot !== undefined;
    const lane = slot?.current ?? slot?.wanted;
    if (slot?.ear && slot.ear.lane !== lane) {
      slot.ear.lane = lane;
      slot.ear.feed.end();
    }
    this.socket?.listen(lane ?? null);
  }

  private listened = false;

  private hearRecord(lane: LiveLane, record: SoundBlock | SoundEnd) {
    const { ear } = lane.slot;
    if (!ear || ear.lane !== lane.lane.lane) return;
    const clock = this.socket?.clock(monotonicUs()) ?? null;
    if (clock) ear.feed.lag(lane.shownLagUs(clock));
    ear.feed.receive(record);
  }

  /** For tests: the boxes last drawn on target `index`'s canvas and whether their ink is there (`probeBoxes`). */
  probe(index: number): BoxProbe | null {
    if (!__SW_TEST_HOOKS__) return null;
    const slot = this.slots[index];
    if (!slot) return null;
    const { width, height } = slot.context.canvas;
    const { clean } = slot;
    // The copy as it is, unless the view or the size has changed since: then drawn again for them, as the canvas was.
    const under = slot.kept ? pictureAlone(slot.kept.frame, slot.view, width, height)
      : clean && (clean.context.canvas.width !== width || clean.context.canvas.height !== height || !sameView(clean.view, slot.view))
        ? heldAlone(clean.context, clean.view, slot.view, width, height) : clean?.context ?? null;
    return { ...probeBoxes(slot.context, slot.places, slot.view, slot.stats.boxes.ptsUs, under, slot.painter.ratio), offProportion: slot.offProportion };
  }

  /**
   * Lets the kept picture go with nothing to replace it (the pool needs its room, or the view stopped for good): drawn
   * alone first when boxes are on it, so the canvas never holds boxes it cannot draw again for new settings.
   */
  private letGoKept(slot: Slot) {
    const { kept, clean } = slot;
    if ((kept || clean) && !this.disposed) {
      if (kept) paint(slot.context, kept.frame, slot.view);
      else redrawHeld(slot.context, clean!.context, clean!.view, slot.view);
      slot.places = [];
      slot.painter.forget();
      slot.stats.boxes = { ...NO_BOXES, ptsUs: slot.stats.boxes.ptsUs, lastBoxPtsUs: slot.stats.boxes.lastBoxPtsUs };
    }
    this.setClean(slot, undefined);
    this.releaseKept(slot);
  }

  /** A tile's canvas as drawn now, before its boxes, onto the copy it already has when the size still matches. */
  private copyClean(slot: Slot, boxes: readonly DrawnBox[]): Slot['clean'] {
    const context = copyCanvas(slot.context, slot.clean?.context);
    return context ? { context, view: slot.view, boxes } : undefined;
  }

  /** Replaces the copy; the one it had gives its pixels back at once, not when it is collected (a window being resized makes many). */
  private setClean(slot: Slot, clean: Slot['clean']) {
    const old = slot.clean?.context.canvas;
    if (old && old !== clean?.context.canvas) old.width = old.height = 0;
    slot.clean = clean;
  }

  private releaseKept(slot: Slot) {
    slot.memory.keeping(undefined);
    slot.kept?.frame.close();
    slot.kept?.release();
    slot.kept = undefined;
  }

  measure(): LiveMeasurement {
    // Only the test build measures (the worker's `measure` handler is compiled out of the shipped one).
    if (!__SW_TEST_HOOKS__) throw new Error('This build takes no measurements.');
    const ticks = this.ticks ?? [];
    if (this.ticks) this.ticks = [];
    const stats = this.stats();
    const pictures = this.slots.map((slot, index) => ({
      ...slot.window, received: stats[index].received - slot.measuredReceipt, inFlight: 0, overdue: 0,
    }));
    for (const lane of this.lanes.values()) {
      const { index, measuredReceipt, samples } = lane.slot;
      const { clock, sampledAtMs } = stats[index];
      if (clock && samples) {
        const cutoffUs = Math.round(sampledAtMs * 1000) + clock.offsetUs;
        lane.countPendingAt(cutoffUs, measuredReceipt, pictures[index]);
      }
    }
    this.slots.forEach((slot, index) => {
      slot.measuredReceipt = stats[index].received;
      slot.window = windowPictures();
    });
    const samples = this.slots.map((slot) => {
      const samples = slot.samples ?? [];
      if (slot.samples) slot.samples = [];
      return samples;
    });
    const keyArrivalsUs = this.slots.map((slot) => {
      const arrivals = slot.keyArrivalsUs ?? [];
      if (slot.keyArrivalsUs) slot.keyArrivalsUs = [];
      return arrivals;
    });
    return { stats, ticks, samples, pictures, keyArrivalsUs };
  }

  stats() {
    const sampledAtMs = performance.timeOrigin + performance.now();
    const clock = this.socket?.clock(monotonicUs()) ?? null;
    return this.slots.map((slot) => {
      const wanted = this.lanes.get(slot.wanted ?? 0);
      const current = this.lanes.get(slot.current ?? 0);
      const decodeQueue = wanted?.decoder.length ?? 0;
      const compressedBytes = wanted?.decoder.retainedBytes ?? 0;
      slot.stats.decoderSamples++;
      slot.stats.decoderPicturesSum += decodeQueue;
      slot.stats.decoderBytesSum += compressedBytes;
      const waitingForKey = !!wanted?.waitingForKey && !slot.terminated && this.visible && this.showing(slot) &&
        this.retry === undefined && this.subscribeRetry === undefined;
      return { ...slot.stats, ...this.state(slot), note: this.note(slot), waitingForKey, sampledAtMs, clock, connection: this.socket?.connection ?? null, decodeQueue, boxHold: this.boxHold(slot, current ?? wanted, clock),
        compressedBytes: compressedBytes + (current !== wanted ? current?.decoder.retainedBytes ?? 0 : 0),
        keptBytes: (wanted?.decoder.keptBytes ?? 0) + (current !== wanted ? current?.decoder.keptBytes ?? 0 : 0),
        decodedBytes: (wanted?.decodedBytes ?? 0) + (current !== wanted ? current?.decodedBytes ?? 0 : 0) + (slot.kept?.bytes ?? 0),
        canvasBytes: slot.target.canvas.width * slot.target.canvas.height * 4 };
    });
  }

  /**
   * The view's hold for boxes now, and how far behind its boxes are: the age of the newest sample of its moving tracks
   * counts only while one came in the last LATE_LIMIT_US (a track that never ends cannot keep the view behind).
   */
  private boxHold(slot: Slot, lane: LiveLane | undefined, clock: ClockReading | null): LiveStats['boxHold'] {
    const now = monotonicUs();
    const serverNow = clock ? now + clock.offsetUs : null;
    const newest = serverNow === null ? null : lane?.overlays.newestMovingUs(serverNow - LATE_LIMIT_US) ?? null;
    const lateUs = serverNow !== null && newest !== null ? serverNow - newest : null;
    const { hold } = slot;
    return { us: hold.value, targetUs: hold.target, neededUs: hold.needed, capUs: hold.cap, behindUs: hold.behind(now, lateUs), measured: hold.measured,
      lineUs: hold.forLine ? hold.line : null };
  }

  /**
   * Why target `index` shows the stream on screen when it is not the one it would choose: a step down for
   * pictures falling behind, Slow with no sub stream to step down to, or a stream this browser cannot play (its codec
   * refused, or its decoder failing on the first key). Null for a stream chosen by the usual rule or pinned (`select`),
   * and before a picture is drawn, except `unplayable`: neither stream can be played, so no picture is coming.
   */
  private note(slot: Slot): StreamNote | null {
    if (this.disposed) return null;
    const unplayable = this.unplayable(slot);
    if (unplayable) return unplayable;
    const shown = this.lanes.get(slot.current ?? 0);
    if (!shown?.drawn) return null;
    const stream = shown.lane.stream;
    const health = slot.target.health;
    if (slot.pressure.limited && slot.pressureEligible) {
      const share = slot.pressure.lateShare;
      const latePercent = share === null ? null : Math.round(share * 100);
      if (stream === 'sub' && slot.stats.reason === 'decoder-pressure') return { kind: 'stepped-down', latePercent };
      const sub = health?.sub;
      const noSub = !sub || sub.state === 'disabled' || sub.state === 'offline' || sub.warnings.includes('no_sub') || !this.codecPlays(slot, 'sub') ||
        slot.refused.has('sub') || slot.failed.has('sub');
      if (stream === 'main' && noSub) return { kind: 'slow', latePercent };
    }
    const other: Profile = stream === 'main' ? 'sub' : 'main';
    if (slot.stats.reason === 'application') return null;
    const blocked = this.blocked(slot, other);
    // Said only when the stream that cannot be played is the one the usual rule would show here.
    if (blocked && blocked.cause !== 'off' && blocked.cause !== 'offline' && blocked.codec && slot.preferred === other) {
      return { kind: 'codec', stream: other, codec: blocked.codec, width: blocked.width, height: blocked.height, other: stream,
        otherCodec: health?.[stream].probe.codec ?? slot.stats.codec, cause: blocked.cause };
    }
    return null;
  }

  /**
   * Why `profile` cannot be played here, with its codec and size, or null when it can (as far as is known): its codec
   * refused by the support check, its decoder failing on the first key, the stream turned off, or offline.
   */
  private blocked(slot: Slot, profile: Profile): UnplayableStream | null {
    const probe = slot.target.health?.[profile].probe;
    const failed = slot.undecodable.get(profile);
    if (failed) return { stream: profile, codec: failed.codec, width: failed.width, height: failed.height, cause: failed.cause };
    const size = { width: probe?.width ?? null, height: probe?.height ?? null };
    if (!this.codecPlays(slot, profile)) return { stream: profile, codec: probe?.codec ?? null, ...size, cause: 'browser' };
    if (slot.target.health?.[profile].state === 'disabled') return { stream: profile, codec: probe?.codec ?? null, ...size, cause: 'off' };
    if (slot.target.health?.[profile].state === 'offline') return { stream: profile, codec: probe?.codec ?? null, ...size, cause: 'offline' };
    return null;
  }

  /**
   * Neither stream can be played: at least one for its codec or decoder here, the other for that or turned off or
   * offline, or null. Both turned off or offline is the camera's state, which health says.
   */
  private unplayable(slot: Slot): StreamNote | null {
    if (slot.stats.reason === 'application' && slot.target.profile !== undefined) return null;
    const streams = (['main', 'sub'] as const).map((profile) => this.blocked(slot, profile));
    if (streams.some((stream) => !stream) || streams.every((stream) => stream?.cause === 'off' || stream?.cause === 'offline')) return null;
    return { kind: 'unplayable', streams: streams as UnplayableStream[] };
  }

  /**
   * `profile` is offline in health while the other stream is sending or about to (live, stalled or connecting): the
   * view asks for the other, as the camera view and its tile speak for it (`streamFor`).
   */
  private dead(slot: Slot, profile: Profile) {
    const health = slot.target.health;
    const other = health?.[profile === 'main' ? 'sub' : 'main'].state;
    return health?.[profile].state === 'offline' && (other === 'live' || other === 'stalled' || other === 'connecting');
  }

  /** Whether this browser plays `profile`'s codec as health gives it (true when health names none). */
  private codecPlays(slot: Slot, profile: Profile) {
    const codec = slot.target.health?.[profile].probe.codec;
    return !codec || (this.codecs.includes(codec as Codec) && !slot.unsupported.get(profile)?.has(codec as Codec));
  }

  /**
   * Try 4K again: back to the stream the usual rule chooses, with the step down for pictures falling behind
   * forgotten (a step down again soon after waits longer before it recovers by itself), and any pinned stream let go.
   */
  tryMain(index: number) {
    const slot = this.slots[index];
    if (!slot) return;
    slot.pressure.retry(performance.now());
    this.select(index, undefined);
  }

  /**
   * Keep the current profile visible until a replacement has a presentable picture. The person's choice: a stream the
   * decoder failed on is tried again when chosen, and both when the usual choice is asked for.
   */
  select(index: number, profile?: Profile) {
    const slot = this.slots[index];
    if (!slot) return;
    if (profile) slot.undecodable.delete(profile);
    else slot.undecodable.clear();
    slot.target.profile = profile;
    this.release(slot);
    slot.pressure.resetSample();
    this.changeChoice(slot);
  }

  /**
   * Starts a view over now: clears whatever holds it back (a stop, streams lost, failed or refused, its backoff and
   * the timer it waits on, a reconnect or a refused subscription waiting to be tried again) and makes the choice
   * again. On a healthy view the choice comes out the same and nothing is sent. A paused, hidden or closed view
   * sends nothing and arms nothing: it only forgets what held it, and chooses afresh when it resumes. A wait the
   * server asked for (`rate_limited`) is kept.
   */
  restart(index: number) {
    const slot = this.slots[index];
    if (!slot || this.disposed) return;
    this.release(slot);
    // Asked to start over: the streams the decoder failed on are worth one more try too.
    slot.undecodable.clear();
    if (!this.visible || !this.showing(slot)) return;
    if (this.retry !== undefined) {
      clearTimeout(this.retry);
      this.retry = this.retryAt = undefined;
    }
    if (this.refusalCode !== 'rate_limited') {
      clearTimeout(this.subscribeRetry);
      this.subscribeRetry = this.subscribeRetryAt = undefined;
    }
    // Choose before anything is sent, so the first set asks for the stream now preferred, not one fallen back to.
    this.changeChoice(slot);
    this.syncLanes();
  }

  private release(slot: Slot) {
    slot.terminated = false;
    slot.stopReason = undefined;
    slot.failed.clear();
    slot.lost.clear();
    slot.refused.clear();
    slot.backoff.reset();
    this.cancelHold(slot);
  }

  /** Where the view stands, from what holds it back now. */
  private state(slot: Slot): Pick<LiveStats, 'phase' | 'heldBy' | 'retryAtMs'> {
    const at = (ms: number | undefined) => ms === undefined ? null : Math.round(performance.timeOrigin + ms);
    if (this.disposed) return { phase: 'stopped', heldBy: null, retryAtMs: null };
    if (!this.visible || !this.showing(slot)) return { phase: 'paused', heldBy: null, retryAtMs: null };
    if (slot.terminated) return { phase: 'stopped', heldBy: slot.stopReason ?? 'forbidden', retryAtMs: null };
    if (this.session.ended) return { phase: 'stopped', heldBy: 'signed-out', retryAtMs: null };
    const drawing = this.lanes.get(slot.current ?? 0);
    const shown = drawing?.drawn ? drawing.lane.stream : undefined;
    // The stream it would choose were nothing held back, worked out only when something is.
    const preferred = slot.retryTimer !== undefined || slot.refused.size ? this.choice(slot, undefined, true).profile : null;
    // What holds back a stream the view wants: a reconnect, a change refused for now and to be asked again, or the
    // stream it would choose lost, failing in the decoder, or refused.
    let held: { heldBy: string; retryAtMs: number | null } | undefined;
    if (this.retry !== undefined) held = { heldBy: 'disconnected', retryAtMs: at(this.retryAt) };
    else if (this.subscribeRetry !== undefined && slot.wanted !== undefined && slot.wanted !== slot.current &&
        !this.appliedLanes().has(slot.wanted)) {
      held = { heldBy: this.refusalCode, retryAtMs: at(this.subscribeRetryAt) };
    } else if (preferred && preferred !== shown) {
      const refusal = slot.refused.get(preferred);
      if (refusal) held = { heldBy: refusal, retryAtMs: null };
      else if (slot.retryTimer !== undefined && (slot.lost.has(preferred) || slot.failed.has(preferred))) {
        held = { heldBy: slot.lost.has(preferred) ? slot.lostReason ?? 'unavailable' : 'decoder', retryAtMs: at(slot.retryAt) };
      }
    }
    if (shown) return { phase: 'live', heldBy: held?.heldBy ?? null, retryAtMs: held?.retryAtMs ?? null };
    if (held?.retryAtMs != null) return { phase: 'waiting', ...held };
    if (slot.wanted !== undefined) return { phase: 'starting', heldBy: null, retryAtMs: null };
    // Nothing is asked for. A stream that health says is turned off can come back by itself; nothing else can.
    const off = (['main', 'sub'] as const).some((profile) => slot.target.health?.[profile].state === 'disabled' &&
      !slot.refused.has(profile) && !slot.failed.has(profile) && !slot.unsupported.get(profile)?.size);
    if (off) return { phase: 'waiting', heldBy: 'camera-off', retryAtMs: null };
    const refusal = held?.heldBy ?? slot.refused.values().next().value ?? (slot.undecodable.size ? 'decoder' : undefined);
    return { phase: 'stopped', heldBy: refusal ?? 'unsupported', retryAtMs: null };
  }

  private appliedLanes() { return new Set(this.applied.split(',').filter(Boolean).map(Number)); }

  /**
   * While a stream is held back for now (closed by the server, or failing in the decoder), tries the choice again
   * after the view's backoff, which grows with each try and resets after five seconds of drawing. No timer otherwise.
   */
  private holdRetry(slot: Slot) {
    if ((!slot.lost.size && !slot.failed.size) || slot.terminated || this.disposed || !this.visible || !this.showing(slot)) {
      this.cancelHold(slot);
      return;
    }
    if (slot.retryTimer !== undefined) return;
    const delay = slot.backoff.delay();
    slot.drawingSince = undefined;
    slot.retryAt = performance.now() + delay;
    slot.retryTimer = setTimeout(() => {
      slot.retryTimer = slot.retryAt = undefined;
      slot.lost.clear();
      slot.failed.clear();
      this.changeChoice(slot);
    }, delay);
  }

  /** Stops a view for good: drops both its lanes and cancels its timer. Only a retry or another stream starts it. */
  private stop(slot: Slot, reason: string) {
    for (const number of [slot.current, slot.wanted]) if (number !== undefined) this.lanes.get(number)?.clear();
    slot.current = slot.wanted = undefined;
    slot.terminated = true;
    slot.stopReason = reason;
    this.letGoKept(slot);
    this.cancelHold(slot);
    this.cancelBridge(slot);
    this.cutRetry();
  }

  private cancelHold(slot: Slot) {
    clearTimeout(slot.retryTimer);
    slot.retryTimer = slot.retryAt = undefined;
  }

  private cancelBridge(slot: Slot) {
    clearTimeout(slot.bridgeTimer);
    slot.bridgeTimer = undefined;
  }

  /** Whether a temporary SD bridge may show live pictures on a camera view while main waits for a keyframe. */
  private canBridgeSub(slot: Slot) {
    const sub = slot.target.health?.sub;
    return slot.target.keepPicture === true && slot.target.profile === undefined && slot.target.autoFallback !== false &&
      sub?.state === 'live' && !sub.warnings.includes('no_sub') &&
      this.codecPlays(slot, 'sub') &&
      !slot.undecodable.has('sub') && !slot.failed.has('sub') && !slot.lost.has('sub') && !slot.refused.has('sub');
  }

  /** Arms a timer to open an SD bridge if main still has no live keyframe after KEY_WAIT_MS. */
  private armBridge(slot: Slot) {
    this.cancelBridge(slot);
    if (!this.visible || !this.showing(slot) || slot.terminated || !this.canBridgeSub(slot)) return;
    const wanted = this.lanes.get(slot.wanted ?? 0);
    if (!wanted || wanted.lane.stream !== 'main' || !wanted.waitingForKey || wanted.bridgeRefused) return;
    if (slot.current !== undefined && this.lanes.get(slot.current)?.lane.stream === 'sub') return;
    const number = wanted.lane.lane;
    slot.bridgeTimer = setTimeout(() => {
      slot.bridgeTimer = undefined;
      if (slot.wanted === number) this.bridgeWithSub(slot);
    }, Math.max(0, wanted.keyWaitStartedAt + KEY_WAIT_MS - performance.now(), (slot.bridgeRetryAt ?? 0) - performance.now()));
  }

  /** Opens a temporary sub lane as `slot.current` while keeping main as `slot.wanted` waiting for its keyframe. */
  private bridgeWithSub(slot: Slot) {
    this.cancelBridge(slot);
    if (this.disposed || !this.visible || !this.showing(slot) || slot.terminated || !this.socket || !this.canBridgeSub(slot)) return;
    const wanted = this.lanes.get(slot.wanted ?? 0);
    if (!wanted || wanted.lane.stream !== 'main' || !wanted.waitingForKey || wanted.bridgeRefused) return;
    if (slot.current !== undefined && this.lanes.get(slot.current)?.lane.stream === 'sub') return;
    if (performance.now() < (slot.bridgeRetryAt ?? 0)) {
      this.armBridge(slot);
      return;
    }
    const number = this.createLane(slot, 'sub');
    slot.current = number;
    slot.pressure.resetSample();
    this.updateMemory(slot);
    this.syncLanes();
    this.refreshDeadline();
  }

  resize(index: number, size: DeviceSize) {
    const slot = this.slots[index];
    if (slot) this.setSize(slot, size, slot.view);
  }

  private setSize(slot: Slot, size: DeviceSize, view: PictureView | null, marked = false) {
    const wasActive = this.showing(slot);
    slot.target.display = size;
    this.change(slot, view, size.width > 0 && size.height > 0 ? size : undefined, marked);
    if (wasActive !== this.showing(slot)) {
      this.refreshActivity(slot);
      this.syncLanes();
      this.refreshDeadline();
    }
    this.changeChoice(slot);
    this.updateMemory(slot);
  }

  updateHealth(index: number, health: Record<Profile, StreamHealth> | undefined) {
    const slot = this.slots[index];
    if (!slot) return;
    let fresh = false;
    for (const profile of ['main', 'sub'] as const) {
      const previous = slot.target.health?.[profile].probe;
      const current = health?.[profile].probe;
      const settings = previous?.codec !== current?.codec || previous?.width !== current?.width || previous?.height !== current?.height;
      if (settings) {
        slot.unsupported.delete(profile);
        slot.undecodable.delete(profile);
        slot.refused.delete(profile);
      }
      // New stream settings, or a stream that has become live, are worth trying at once: a failure may not repeat.
      const live = health?.[profile].state === 'live' && slot.target.health?.[profile].state !== 'live';
      if (settings || live) {
        slot.failed.delete(profile);
        slot.lost.delete(profile);
        fresh = true;
      }
      // Health says this stream is turned off: from here health holds it back, and says when it is back.
      if (health?.[profile].state === 'disabled') slot.lost.delete(profile);
    }
    slot.target.health = health;
    if (fresh) slot.backoff.reset();
    this.holdRetry(slot);
    this.changeChoice(slot);
    this.armBridge(slot);
  }

  /** `ignoreHeld`: the choice were no stream lost, failing in the decoder or refused, for the view's stats. */
  private choice(slot: Slot, excluded?: Profile, ignoreHeld = false) {
    const sub = slot.target.health?.sub.probe;
    const available = (profile: Profile) => {
      if (profile === excluded || slot.target.health?.[profile].state === 'disabled' || this.dead(slot, profile) ||
          slot.undecodable.has(profile) ||
          (!ignoreHeld && (slot.failed.has(profile) || slot.lost.has(profile) || slot.refused.has(profile)))) return false;
      const codec = slot.target.health?.[profile].probe.codec;
      return codec ? this.codecs.includes(codec as Codec) && !slot.unsupported.get(profile)?.has(codec as Codec)
        : this.codecs.some((candidate) => !slot.unsupported.get(profile)?.has(candidate));
    };
    // By the whole picture's size as laid out: a zoom is the screen's alone and never changes the stream.
    const options = {
      display: slot.picture ?? slot.target.display ?? { width: 1920, height: 1080 },
      sub: sub?.width && sub.height ? { width: sub.width, height: sub.height } : undefined,
      subAvailable: available('sub'), mainAvailable: available('main'),
      requested: slot.target.profile, pressure: false,
    };
    const preferred = chooseStream(options);
    if (!ignoreHeld) slot.preferred = chooseStream({ ...options, subAvailable: true, mainAvailable: true }).profile;
    const eligible = slot.target.autoFallback !== false && preferred.profile === 'main';
    // A sub stream health calls unusable (`no_sub`), or offline, is nothing to step down to: the view stays on main, and
    // says Slow.
    const subUsable = !slot.target.health?.sub.warnings.includes('no_sub') && slot.target.health?.sub.state !== 'offline';
    const lineEligible = eligible && subUsable && options.subAvailable && slot.target.tile === true;
    const line = lineEligible && this.session.line.limited;
    if (!ignoreHeld) {
      slot.lineEligible = lineEligible;
      slot.pressureEligible = eligible && !line;
    }
    if (line) return chooseStream({ ...options, line });
    return eligible && subUsable && slot.pressure.limited ? chooseStream({ ...options, pressure: true }) : preferred;
  }

  /** The tile's pictures come in bursts, or have just begun to come: late ones say nothing about the decoder. */
  private lineTroubled(slot: Slot) {
    const lane = slot.target.tile ? this.lanes.get(slot.wanted ?? slot.current ?? 0) : undefined;
    return lane !== undefined && (lane.arrivals.settling(monotonicUs() / 1_000_000) || this.session.line.troubled(lineId(slot, lane)));
  }

  /** What arrived on each grid tile over the last `seconds`, of the stream it is to show, for `LinePressure`, and how far that stream's whole pictures are apart. */
  lineTiles(seconds: number, busy = false): (LineTile & { keys: number })[] {
    // Of every stream, also one that isn't on screen yet: each count begins afresh.
    const shares = new Map([...this.lanes].map(([number, { arrivals }]) => [number, arrivals.take(seconds, monotonicUs() / 1_000_000)]));
    return this.slots.flatMap((slot) => {
      slot.busy = busy;
      const number = slot.wanted ?? slot.current ?? 0, lane = this.lanes.get(number), share = shares.get(number) ?? null;
      const health = lane && slot.target.health?.[lane.lane.stream];
      if (busy || !slot.target.tile || !lane || share === null || !this.showing(slot) || slot.terminated ||
          health?.state !== 'live') return [];
      const keys = (health.probe.longest_key_interval_us ?? health.probe.median_key_interval_us ?? 0) / 1_000_000;
      return [{ id: lineId(slot, lane), main: slot.lineEligible, connection: this.socket?.connection ?? 1, share, keys }];
    });
  }

  /** The grid's tiles go to their small streams, or back, together. What was held against the decoder until then was the line. */
  lineChanged() {
    for (const slot of this.slots) {
      if (!slot.target.tile) continue;
      slot.pressure.reset();
      this.changeChoice(slot);
    }
  }

  private showing(slot: Slot) {
    return slot.active && this.hasLayout(slot);
  }

  private hasLayout({ target: { display } }: Slot) { return !display || (display.width > 0 && display.height > 0); }

  // A paused view holds no share of the decoded-picture budget and no reservation; resuming takes them back.
  private updateMemory(slot: Slot) {
    slot.memory.show(this.visible && this.showing(slot) && !slot.terminated);
    if (slot.terminated) {
      slot.memory.pictureSize(0);
      return;
    }
    const bytes = Math.max(this.lanes.get(slot.current ?? 0)?.pictureBytes ?? 0, this.lanes.get(slot.wanted ?? 0)?.pictureBytes ?? 0);
    if (bytes) slot.memory.pictureSize(bytes);
  }

  private changeChoice(slot: Slot) {
    if (!this.showing(slot) || slot.terminated || !this.visible) return;
    if (!this.socket) {
      this.connect();
      return;
    }
    const choice = this.choice(slot);
    if ((choice.profile ?? undefined) === this.lanes.get(slot.wanted ?? 0)?.lane.stream) {
      // The same stream, perhaps for another reason now (a stream fallen back to, then pinned): the reason follows.
      if (choice.profile) {
        slot.message = choiceMessage(choice.profile, choice.reason);
        slot.stats.reason = choice.reason;
      }
      return;
    }
    if (choice.profile && this.lanes.get(slot.current ?? 0)?.lane.stream === choice.profile) {
      // Back to the stream already shown: keep its lane, and drop the change that was waiting.
      this.cancelBridge(slot);
      slot.wanted = slot.current;
      slot.message = choiceMessage(choice.profile, choice.reason);
      slot.stats.reason = choice.reason;
      this.updateMemory(slot);
    } else this.makeLane(slot, choice);
    this.syncLanes();
    this.refreshDeadline();
  }

  setVisible(visible: boolean) {
    if (visible === this.visible) return;
    this.visible = visible;
    clearTimeout(this.hiddenRelease);
    this.hiddenRelease = undefined;
    if (!visible) {
      this.clearDeadline();
      // A hidden tab waits for nothing: the connection is made again when the tab shows.
      clearTimeout(this.retry);
      this.retry = this.retryAt = undefined;
      // And after 20 s hidden it lets the connection go, giving its window's slot back to a window waiting for one.
      this.hiddenRelease = setTimeout(() => {
        this.hiddenRelease = undefined;
        if (!this.visible && !this.disposed && this.socket) this.closeSocket();
      }, HIDDEN_RELEASE_MS);
    }
    if (visible) this.socket?.wake();
    for (const slot of this.slots) {
      this.refreshActivity(slot);
      this.updateMemory(slot);
    }
    this.syncLanes();
    if (visible && !this.socket) this.connect();
  }

  pause(index: number) { this.setActivity(index, false); }
  resume(index: number) { this.setActivity(index, true); }

  private setActivity(index: number, active: boolean) {
    const slot = this.slots[index];
    if (!slot || slot.active === active) return;
    slot.active = active;
    // Returning to live (e.g. after viewing an earlier event) starts fresh on main by the same rule as opening the
    // view, while leaving any explicit pin (`slot.target.profile`) intact.
    if (active) slot.pressure.reset();
    this.refreshActivity(slot);
    this.updateMemory(slot);
    this.syncLanes();
    this.refreshDeadline();
    if (active && this.visible && !this.socket) this.connect();
  }

  private refreshActivity(slot: Slot) {
    slot.pressure.resetSample();
    if (this.showing(slot) && this.visible) {
      if (this.socket && slot.wanted === undefined) this.changeChoice(slot);
    } else {
      for (const lane of this.lanes.values()) if (lane.slot === slot) lane.clear();
      // The picture on screen stays, and so does its kept frame, for a zoom or a resize while paused or hidden.
      slot.current = slot.wanted = undefined;
      slot.disconnectedAt = undefined;
      slot.stats.status = 'View paused';
      // A paused view waits on nothing; on resume it chooses from the camera's state as it then is.
      slot.lost.clear();
      slot.failed.clear();
      slot.drawingSince = undefined;
      // No live pictures presented: the boxes are not behind, and no time over the cap is counted.
      slot.hold.idle();
      this.cancelHold(slot);
      this.cancelBridge(slot);
      this.cutRetry();
    }
  }

  /**
   * A view that stops asking (paused, hidden or stopped) has its lanes taken off at once, not after the backoff of a
   * refused set; a wait the server asked for (`rate_limited`) is kept. The set then sent still holds any other view's
   * refused change: views of one engine share this retry (see `reply`).
   */
  private cutRetry() {
    if (this.subscribeRetry === undefined || this.refusalCode === 'rate_limited') return;
    clearTimeout(this.subscribeRetry);
    this.subscribeRetry = this.subscribeRetryAt = undefined;
  }

  /** The last picture target `index` drew, for its tile to show when it is opened again; null when it drew none. */
  lastPicture(index: number): LastPicture | null {
    const slot = this.slots[index];
    if (slot?.lastTakenAtMs === undefined) return null;
    const bitmap = reducedPicture(slot.clean?.context.canvas ?? slot.target.canvas, LAST_PICTURE_SIDE);
    return bitmap && { bitmap, view: slot.clean ? slot.clean.view : slot.view, atMs: slot.lastTakenAtMs };
  }

  close() {
    this.disposed = true;
    clearTimeout(this.hiddenRelease);
    this.hiddenRelease = undefined;
    clearTimeout(this.retry);
    this.retry = this.retryAt = undefined;
    cancelAnimationFrame(this.frame);
    this.closeSocket();
    for (const slot of this.slots) {
      slot.memory.show(false);
      this.cancelHold(slot);
      this.cancelBridge(slot);
      slot.snapshots?.clear();
      slot.ear?.feed.close();
      slot.ear = undefined;
      this.setClean(slot, undefined);
      this.releaseKept(slot);
    }
  }

  private closeSocket() {
    this.clearDeadline();
    clearTimeout(this.hiddenRelease);
    this.hiddenRelease = undefined;
    // Kept a while for the next screen, but not in a hidden tab, which gives its slot back.
    this.socket?.close(!this.visible);
    this.socket = undefined;
    for (const lane of this.lanes.values()) lane.clear();
    this.lanes.clear();
    this.pendingSet = undefined;
    clearTimeout(this.subscribeRetry);
    this.subscribeRetry = this.subscribeRetryAt = undefined;
    for (const slot of this.slots) {
      slot.pressure.resetSample();
      slot.drawingSince = undefined;
      // Without a connection a view waits for the reconnect alone, which tries every stream afresh.
      this.cancelHold(slot);
      this.cancelBridge(slot);
      slot.current = slot.wanted = undefined;
      slot.last = undefined;
      slot.lastAlignedPts = undefined;
      slot.lastDrawUs = undefined;
      if (slot.ear) {
        slot.ear.lane = undefined;
        slot.ear.feed.end();
      }
    }
  }

  private createLane(slot: Slot, profile: Profile): number {
    const codecs = this.codecs.filter((codec) => !slot.unsupported.get(profile)?.has(codec));
    do { this.nextLane = this.nextLane % 65535 + 1; } while (this.lanes.has(this.nextLane));
    const number = this.nextLane;
    const binding: Lane = {
      lane: number, camera_id: slot.target.cameraId, stream: profile,
      source: { kind: 'live' }, codecs,
      tracks: this.info.capabilities.includes('analysis.v1'),
    };
    let recoveringAt: number | undefined;
    let firstKeyFailures = 0;
    const lane = new LiveLane(binding, slot, (error, diagnostic) => {
      if (diagnostic && slot.stats.decoderDiagnostics.length < 8) slot.stats.decoderDiagnostics.push({ ...diagnostic, profile });
      if (error instanceof UnsupportedCodec) {
        const codec = latestCodec.get(lane);
        if (codec) {
          let excluded = slot.unsupported.get(profile);
          if (!excluded) slot.unsupported.set(profile, excluded = new Set());
          excluded.add(codec);
        }
        this.fallback(slot, number, error.message);
      } else {
        slot.stats.decoderErrors++;
        const now = performance.now();
        // Failing before it ever drew a picture: once is tried again at the next key, twice is a stream this decoder
        // cannot play now, however far apart its keys are. Noted with what was sent, for the camera view to say.
        if (!lane.drawn && ++firstKeyFailures >= 2) {
          const sent = lane.sent;
          const probe = slot.target.health?.[profile].probe;
          const codec = sent?.codec ?? (probe?.codec as Codec | null | undefined);
          // Told apart by the stage that failed last: the decoder's set-up, or a picture.
          if (codec) slot.undecodable.set(profile, { codec, width: sent?.width ?? probe?.width ?? null, height: sent?.height ?? probe?.height ?? null,
            cause: error instanceof DecoderSetupError ? 'setup' : 'decoder' });
          slot.failed.add(profile);
          this.fallback(slot, number, error.message);
          return;
        }
        if (recoveringAt === undefined || now - recoveringAt > 5_000) {
          recoveringAt = now;
          lane.reset(true, true);
          slot.stats.status = 'Recovering at the next keyframe.';
          if (profile === 'main' && slot.wanted === number) {
            slot.pressure.resetSample();
            if (lane.drawn) this.bridgeWithSub(slot);
            else this.armBridge(slot);
          }
        } else {
          slot.failed.add(profile);
          this.fallback(slot, number, error.message);
        }
      }
    }, (info) => this.onReady(slot, lane, info), () => this.updateMemory(slot), () => {
      if (profile === 'main' && this.visible && slot.active && slot.wanted === number &&
          slot.pressureEligible && !this.lineTroubled(slot) && slot.pressure.overload(monotonicUs() / 1000)) {
        this.changeChoice(slot);
      }
    });
    this.lanes.set(number, lane);
    this.frame ||= requestAnimationFrame(this.render);
    return number;
  }

  private makeLane(slot: Slot, choice: ReturnType<typeof chooseStream>) {
    const { profile, reason } = choice;
    this.cancelBridge(slot);
    if (!profile) {
      slot.wanted = undefined;
      slot.stats.status = 'No compatible stream is available.';
      return null;
    }
    slot.message = choiceMessage(profile, reason);
    slot.stats.reason = reason;
    slot.stats.status = slot.message || 'Waiting for a picture';
    const number = this.createLane(slot, profile);
    slot.wanted = number;
    this.updateMemory(slot);
    if (profile === 'main') this.armBridge(slot);
    return this.lanes.get(number)!.lane;
  }

  private fallback(slot: Slot, number: number, reason: string) {
    const lane = this.lanes.get(number);
    lane?.clear();
    if (slot.current === number) slot.current = undefined;
    if (slot.wanted === number && lane) {
      const other = lane.lane.stream === 'main' ? 'sub' : 'main';
      if (this.lanes.get(slot.current ?? 0)?.lane.stream === other) slot.wanted = slot.current;
      else this.makeLane(slot, this.choice(slot, lane.lane.stream));
      slot.stats.status += ' ' + reason;
    }
    this.holdRetry(slot);
    this.updateMemory(slot);
    this.syncLanes();
    this.refreshDeadline();
  }

  private connect() {
    if (this.disposed || this.session.ended || !this.visible || this.socket || this.retry) return;
    this.nextLane = 0;
    this.initial = true;
    this.applied = '';
    for (const slot of this.slots) {
      slot.failed.clear();
      slot.lost.clear();
      this.cancelHold(slot);
    }
    const grouped = this.slots.map((slot) => this.showing(slot) && !slot.terminated ? this.makeLane(slot, this.choice(slot)) : null);
    const initial = grouped.filter((lane): lane is Lane => lane !== null);
    if (!initial.length) return;
    this.applied = initial.map((lane) => lane.lane).join(',');

    this.lastHealthy = this.healthySince = undefined;
    this.socket = this.session.open('live', initial, {
      realign: () => {
        for (const lane of this.lanes.values()) {
          lane.reset(true, true);
          lane.lateness.clear();
        }
        this.refreshDeadline();
      },
      reply: (reply, _receivedUs, lanes) => this.reply(reply, lanes),
      record: (record, parseMs) => {
        const lane = this.lanes.get(record.lane);
        if (!lane || !this.visible || !this.showing(lane.slot) ||
            (record.lane !== lane.slot.current && record.lane !== lane.slot.wanted)) return;
        if (record.payload.kind === 'sound') { this.hearRecord(lane, record.payload); return; }
        if (record.payload.kind === 'picture') latestCodec.set(lane, record.payload.codec);
        const accumulated = lane.slot.stats.workerMs;
        const started = performance.now();
        lane.receive(record, this.socket?.clock(monotonicUs()) ?? null);
        lane.slot.stats.workerMs = accumulated + parseMs + performance.now() - started;
      },
      expected: ({ camera_id, stream }) => this.slots.find(({ target }) => target.cameraId === camera_id)?.target.health?.[stream].probe.bitrate_bps,
      refusedSound: (code) => {
        for (const { ear } of this.slots) ear?.fault({ code });
      },
      disconnected: (detail, lostAt) => {
        if (this.lastHealthy !== undefined && this.healthySince !== undefined && this.lastHealthy - this.healthySince >= 5_000) {
          this.backoff.reset();
        }
        this.closeSocket();
        for (const slot of this.slots) {
          if (slot.terminated) continue;
          if (this.visible && this.showing(slot) && slot.stats.firstMs !== null) {
            slot.disconnectedAt ??= lostAt ?? performance.now();
          }
          slot.stats.status = detail;
        }
        if (!this.disposed && !this.session.ended && this.visible && this.slots.some((slot) => this.showing(slot) && !slot.terminated)) {
          const delay = this.backoff.delay();
          this.retryAt = performance.now() + delay;
          this.retry = setTimeout(() => { this.retry = this.retryAt = undefined; this.connect(); }, delay);
        }
      },
    }, this.info.capabilities.includes('media.connections'));
  }

  /** `lanes`: how many lanes the set that a rejection answers held, across every view on the socket. */
  private reply(reply: MediaReply, lanes = 0) {
    if (reply.type === 'closed') {
      const lane = this.lanes.get(reply.lane);
      if (!lane) return;
      const { slot } = lane;
      if (reply.reason === 'unsupported') {
        // The server cannot send this stream in a codec offered: it is not asked for again until its settings change
        // or the view is started over, so a view with neither stream usable stops instead of asking for each in turn.
        if (slot.wanted === reply.lane || slot.current === reply.lane) slot.refused.set(lane.lane.stream, reply.reason);
        this.fallback(slot, reply.lane, reply.reason);
        return;
      }
      lane.clear();
      const profile = lane.lane.stream;
      const wanted = slot.wanted === reply.lane;
      const live = wanted || slot.current === reply.lane;
      if (slot.current === reply.lane) slot.current = undefined;
      if (reply.reason === 'forbidden' || reply.reason === 'disabled' || reply.reason === 'removed') {
        // A grant is for the whole camera, and so is its state: losing it, or the camera disabled or removed, on either
        // lane the view holds stops the view rather than asking again.
        if (live) {
          this.stop(slot, reply.reason);
          slot.stats.status = laneClosedWords(reply.reason);
        }
      } else if (live) {
        // Unavailable (the camera or this stream was turned off or went away), or a reason this client does not know:
        // lost for now. The view keeps or moves to the other stream if it can, and tries this one again after its
        // backoff, or when health says it is back once health has said it was off.
        if (slot.target.health?.[profile].state !== 'disabled') {
          slot.lost.add(profile);
          slot.lostReason = reply.reason;
        }
        if (wanted) slot.wanted = slot.current;
        this.holdRetry(slot);
        this.changeChoice(slot);
        if (slot.wanted === undefined) slot.stats.status = laneClosedWords(reply.reason);
      }
      this.updateMemory(slot);
      this.syncLanes();
      this.refreshDeadline();
    } else if (reply.type === 'accepted' || reply.type === 'rejected') {
      const pending = this.pendingSet;
      if (!this.initial && reply.request !== pending?.request) return;
      const initial = this.initial;
      this.initial = false;
      this.pendingSet = undefined;
      if (reply.type === 'accepted') {
        if (pending) this.applied = pending.key;
        this.replacementBackoff.reset();
        this.syncLanes();
        this.refreshDeadline();
        return;
      }
      // Nothing of a refused first set was bound.
      if (initial) this.applied = '';
      const code = reply.error.code;
      const applied = this.appliedLanes();
      const requested = new Set(pending?.key.split(',').map(Number));
      let refusedBridge = false;
      for (const slot of this.slots) {
        const main = this.lanes.get(slot.wanted ?? 0);
        const sub = this.lanes.get(slot.current ?? 0);
        if (main?.lane.stream !== 'main' || sub?.lane.stream !== 'sub' || !applied.has(main.lane.lane) ||
            applied.has(sub.lane.lane) || !requested.has(sub.lane.lane)) continue;
        main.bridgeRefused = main.waitingForKey;
        slot.bridgeRetryAt = performance.now() + this.replacementBackoff.delay();
        this.cancelBridge(slot);
        slot.current = main.drawn ? main.lane.lane : undefined;
        this.updateMemory(slot);
        refusedBridge = true;
      }
      const refused = this.slots.filter((slot) => slot.wanted !== undefined && !applied.has(slot.wanted));
      if (!refused.length && (refusedBridge || code !== 'rate_limited')) {
        // No view waits on what was refused any more (each one asking for a new stream in it was paused or stopped
        // meanwhile): nothing to ask again, only the lanes they dropped to take off.
        this.syncLanes();
        this.refreshDeadline();
        return;
      }
      // A view stopped by a forbidden close is not among those refused, so the not_found the server answers with for a
      // camera it no longer shows the viewer is not asked again; after a restart it is retried as a camera turned off.
      if (retryable(code, lanes)) {
        // Not now: ask for the same views again after the backoff. The server left every binding as it was.
        // This wait and the set it asks again are shared by every view of the engine, which is sound while each engine
        // has one view (the grid has one engine per tile, whose edits PurposeSocket asks for one view at a time
        // once several were refused together). A view refused for ever would hold back the other views of the same engine:
        // the package that joins the grid's engines into one must do the same for its views and keep a retry wait per view.
        this.refusalCode = code;
        const delay = this.replacementBackoff.delay();
        this.subscribeRetryAt = performance.now() + delay;
        this.subscribeRetry = setTimeout(() => {
          this.subscribeRetry = this.subscribeRetryAt = undefined;
          this.syncLanes();
        }, delay);
        for (const slot of refused) slot.stats.status = reply.error.message;
        this.refreshDeadline();
        return;
      }
      // Never: that stream is not asked for again for this view until it is retried or its stream settings change.
      // The view keeps the stream it shows, moves to the other one if it can, and is stopped if neither is left.
      for (const slot of refused) {
        const number = slot.wanted!;
        const stream = this.lanes.get(number)?.lane.stream;
        this.lanes.get(number)?.clear();
        this.lanes.delete(number);
        slot.wanted = slot.current;
        if (code === 'forbidden' && slot.current === undefined) this.stop(slot, code);
        else if (stream) slot.refused.set(stream, code);
        slot.message = reply.error.message;
        this.changeChoice(slot);
        slot.stats.status = slot.message;
        this.updateMemory(slot);
      }
      this.syncLanes();
      this.refreshDeadline();
    }
  }

  private applied = '';

  private syncLanes() {
    this.listen();
    if (this.initial || this.pendingSet || this.subscribeRetry) return;
    const keep = new Set(this.slots.flatMap((slot) => [slot.current, slot.wanted]));
    const wanted = [...this.lanes.values()].filter((lane) => keep.has(lane.lane.lane)).map((lane) => lane.lane);
    const key = wanted.map((lane) => lane.lane).join(',');
    if (key !== this.applied) {
      const request = this.socket?.subscribe(wanted);
      if (request != null) this.pendingSet = { request, key };
    } else {
      for (const [number, lane] of this.lanes) if (!keep.has(number)) {
        lane.clear();
        this.lanes.delete(number);
      }
    }
  }

  private onReady(slot: Slot, lane: LiveLane, info?: FrameInfo) {
    if (this.disposed || !this.visible || !this.showing(slot) || slot.terminated) return;
    const now = monotonicUs();
    const clock = this.socket?.clock(now) ?? null;
    const outgoing = lane.lane.lane === slot.wanted && slot.wanted !== slot.current ? this.lanes.get(slot.current ?? 0) : undefined;
    const due = lane.nextDue(now, clock, outgoing);
    if (!info || due === undefined || due > now || (lane.readyCount > 1 && slot.last && !info.still)) {
      this.refreshDeadline();
      return;
    }
    const alreadyQueued = this.dueSlots.size > 0;
    this.dueSlots.add(slot);
    if (!alreadyQueued) queueMicrotask(() => {
      if (!this.disposed && this.visible) this.draw(this.dueSlots, 'ready');
      this.dueSlots.clear();
    });
  }

  private clearDeadline() {
    clearTimeout(this.deadline);
    this.deadline = undefined;
    this.deadlineUs = Infinity;
  }

  private armDeadline(due: number, now: number) {
    if (!Number.isFinite(due) || due >= this.deadlineUs || !this.visible || this.disposed) return;
    this.clearDeadline();
    this.deadlineUs = due;
    this.deadline = setTimeout(() => {
      this.deadline = undefined;
      this.deadlineUs = Infinity;
      if (this.visible && !this.disposed) this.draw(this.slots, 'deadline');
    }, Math.max(0, Math.ceil((due - now) / 1000)));
  }

  private refreshDeadline() {
    const now = monotonicUs();
    const clock = this.socket?.clock(now) ?? null;
    let next = Infinity;
    if (this.visible) {
      for (const slot of this.slots) {
        if (!this.showing(slot) || slot.terminated) continue;
        const current = this.lanes.get(slot.current ?? 0);
        const incoming = slot.wanted === slot.current ? undefined : this.lanes.get(slot.wanted ?? 0);
        next = Math.min(next, current?.nextDue(now, clock) ?? Infinity, incoming?.nextDue(now, clock, current) ?? Infinity);
      }
    }
    if (next === this.deadlineUs) return;
    this.clearDeadline();
    this.armDeadline(next, now);
  }

  /** Runs while a view has a lane: with every view paused, hidden, stopped or cut off it ends, and the next lane made starts it. */
  private render = (animationMs: number) => {
    this.draw(this.slots, 'animation', animationMs);
    this.frame = this.slots.some((slot) => slot.current ?? slot.wanted) ? requestAnimationFrame(this.render) : 0;
  };

  private draw(slots: Iterable<Slot>, source: DrawTick['source'], animationMs?: number) {
    const now = monotonicUs();
    const clock = this.socket?.clock(now) ?? null;
    const tick = __SW_TEST_HOOKS__ && this.ticks && this.ticks.length < 12_000 ? { source, firedUs: now, animationMs, lanes: [] as number[] } : undefined;
    if (tick) this.ticks!.push(tick);
    for (const slot of slots) {
      const started = performance.now();
      const current = this.lanes.get(slot.current ?? 0);
      if (this.visible && slot.active && slot.current !== undefined && slot.current === slot.wanted &&
          slot.pressureEligible) {
        if (current?.ordinaryKeyWait || (!slot.pressure.limited && current?.settling(now)) || this.lineTroubled(slot)) {
          slot.pressure.resetSample();
        } else if (!current?.waitingForKey && slot.pressure.observe(now / 1000, slot.stats.scoredDrawn + slot.stats.dropped, slot.stats.late + slot.stats.dropped - slot.excused +
            (__SW_TEST_HOOKS__ && testLate ? Math.round(testLate * (slot.stats.scoredDrawn + slot.stats.dropped)) : 0))) {
          this.changeChoice(slot);
        }
      }
      const pending = slot.wanted !== slot.current;
      const incoming = this.lanes.get(slot.wanted ?? 0);
      const currentAfter = this.lanes.get(slot.current ?? 0);
      // Taken so it can be kept: with keepPicture, or while a tile is framed (it otherwise keeps a copy of its canvas for
      // its boxes instead, `clean`).
      const hold = slot.target.keepPicture === true || slot.framing === true;
      const next = pending ? incoming?.present(now, clock, currentAfter, hold) : undefined;
      const lane = next ? incoming : currentAfter;
      let item = next;
      if (!next && currentAfter) {
        // A lower-latency outgoing decoder can otherwise keep moving the handoff floor ahead.
        if (pending && incoming?.holdOutgoing(now)) currentAfter.discardQueued();
        else item = currentAfter.present(now, clock, undefined, hold);
      }
      if (!item || !lane) { slot.stats.workerMs += performance.now() - started; continue; }
      if (next) {
        slot.current = slot.wanted;
        // The incoming lane takes over: the view's hold follows its Timing and lags from here.
        slot.hold.follow(lane.need, now, lane.lateness);
        slot.pressure.resetSample();
        if (currentAfter?.lane.stream === 'main' && lane.lane.stream === 'sub') slot.stats.stepDowns++;
        if (currentAfter && currentAfter !== incoming) currentAfter.clear(false);
        this.updateMemory(slot);
        this.syncLanes();
      }
      const drawStart = performance.now();
      if (__SW_TEST_HOOKS__ && !item.info.still && slot.target.measurement === 'presentation') {
        const mark = `sw-draw-start:${slot.index}:${slot.stats.scoredDrawn + 1}`;
        performance.mark(mark, { startTime: drawStart });
        performance.clearMarks(mark);
      }
      let painted: number;
      let keep = false;
      let shown = false;
      let drawnBoxes: readonly DrawnBox[] = [];
      try {
        paint(slot.context, item.frame, slot.view);
        // Worked out only where something draws them: the view now, a kept picture drawn again, or a snapshot.
        if (hold || slot.drawsBoxes || slot.snapshots?.any) drawnBoxes = boxesAt(slot.context, slot.view, lane.overlays, item.info.ptsUs, true);
        const activeRegions = boxSettings().on ? regionBoxesAt(slot.eventRegions, item.info.ptsUs) : [];
        const visibleBoxes = shownBoxes(drawnBoxes);
        const merged = activeRegions.length ? [...visibleBoxes, ...activeRegions] : visibleBoxes;
        const { ptsUs: pts, width, height } = item.info;
        const stream = lane.lane.stream;
        const textFrame = { pts, width, height, stream, fps: lane.sourceFps };
        slot.textFrame = textFrame;
        slot.snapshots?.take(item.frame, pts, undefined, () => merged, { ...textFrame, recorded: liveRecording(slot.target.cameraId, stream) },
          pictureAspectOf(slot.context, slot.view));
        // Keep a clean tile bitmap only when its boxes can be redrawn.
        this.setClean(slot, !hold && ((slot.drawsBoxes && drawnBoxes.length) || activeRegions.length) ? this.copyClean(slot, drawnBoxes) : undefined);
        if (__SW_TEST_HOOKS__ && slot.picture) {
          const drawn = pictureRatio(slot.context, slot.view) ?? 0;
          slot.offProportion = Math.max(slot.offProportion ?? 0, Math.abs(drawn * slot.picture.width / slot.picture.height - 1));
        }
        const boxes = this.paintAnnotations(slot, merged, pts);
        slot.stats.boxes = { ...boxes, ptsUs: item.info.ptsUs, lastBoxPtsUs: boxes.drawn ? item.info.ptsUs : slot.stats.boxes.lastBoxPtsUs };
        painted = performance.now();
        shown = true;
        keep = hold;
      } finally {
        if (keep) {
          // The picture keeps its place in the budget while it is kept; the one it replaces gives its place back.
          this.releaseKept(slot);
          slot.kept = { frame: item.frame, ptsUs: item.info.ptsUs, boxes: drawnBoxes, bytes: item.bytes, release: item.release ?? (() => {}) };
          // Hidden, the pool may take it back for a shown view: the canvas keeps the picture (without its boxes), the
          // next one draws again.
          slot.memory.keeping(() => this.letGoKept(slot));
        } else {
          item.frame.close();
          item.release?.();
          // A picture without boxes replaced the one kept for its boxes: nothing on the canvas needs it now.
          if (shown) this.releaseKept(slot);
        }
      }
      lane.feedWaiting();
      const stats = slot.stats;
      const finishedUs = Math.round((performance.timeOrigin + painted) * 1000);
      const late = finishedUs - item.dueUs;
      if (stats.firstMs === null) stats.firstMs = painted - this.started;
      else if (slot.disconnectedAt !== undefined) {
        stats.reconnectMs = painted - slot.disconnectedAt;
        slot.disconnectedAt = undefined;
      }
      slot.last = item.info;
      slot.lastAlignedPts = lane.alignedPts(item.info.ptsUs);
      slot.lastDrawUs = now;
      stats.drawn++;
      stats.lastDrawnAtMs = Date.now();
      slot.lastTakenAtMs = stats.lastDrawnAtMs - (item.info.still ? item.info.ageUs / 1000 : 0);
      stats.lastPtsUs = item.info.ptsUs;
      if (slot.current === slot.wanted && !slot.lost.size && !slot.failed.size) {
        slot.drawingSince ??= now;
        if (now - slot.drawingSince >= 5_000_000) slot.backoff.reset();
      } else slot.drawingSince = undefined;
      tick?.lanes.push(slot.index);
      if (!item.info.still) {
        stats.scoredDrawn++;
        const delayUs = clock ? finishedUs + clock.offsetUs - lane.alignedPts(item.info.ptsUs) : null;
        const ingressDelayUs = clock ? finishedUs + clock.offsetUs - item.info.arrivalUs : null;
        if (delayUs === null) stats.unclocked++;
        else if (lane.late(delayUs)) {
          stats.late++;
          if (lane.excuses(delayUs, item.info, clock!)) slot.excused++;
        }
        if (__SW_TEST_HOOKS__ && delayUs !== null && slot.target.measurement === 'presentation') {
          const mark = `sw-draw:${slot.index}:${stats.scoredDrawn}:${Math.round(delayUs)}`;
          performance.mark(mark, { startTime: painted });
          performance.clearMarks(mark);
        }
        const { receipt } = item.info;
        if (__SW_TEST_HOOKS__ && receipt !== undefined && slot.samples) {
          if (receipt > slot.measuredReceipt) slot.window.drawn++;
          else slot.window.carriedIn.drawn++;
          if (slot.samples.length < 8192) slot.samples.push({
            delayUs, ingressDelayUs, drawUs: Math.round((painted - drawStart) * 1000), dueUs: item.dueUs,
            draw: stats.scoredDrawn, receipt, receiveUs: item.info.receivedAtUs, readyUs: item.info.readyAtUs,
            startedUs: Math.round((performance.timeOrigin + drawStart) * 1000), finishedUs, source,
          });
        }
      }
      stats.latenessUs = late;
      stats.playoutDelayUs = lane.playoutDelayUs;
      stats.workerMs += performance.now() - started;
      stats.codec = item.info.codec;
      stats.width = item.info.width;
      stats.height = item.info.height;
      stats.sourceFps = lane.sourceFps;
      stats.profile = lane.lane.stream;
      stats.status = slot.message || (item.info.still ? `Retained picture (${Math.round(item.info.ageUs / 1000)} ms old)` : 'Live');
      if (lane.lane.stream === 'main') {
        if (item.info.still && lane.waitingForKey) this.bridgeWithSub(slot);
        else if (!item.info.still) this.cancelBridge(slot);
      }
      if (item.info.liveEdge) {
        if (this.lastHealthy === undefined || painted - this.lastHealthy > 2_000) this.healthySince = painted;
        this.lastHealthy = painted;
      }
    }
    this.refreshDeadline();
  }
}

const lineId = (slot: Slot, { lane }: LiveLane) => `${slot.target.cameraId} ${lane.stream}`;

/**
 * Counts what arrived on every grid tile since the last time, `seconds` ago, and moves them all when that settles it. `busy`:
 * this device had no time to take the pictures in, so what arrived says nothing about the line. True when they moved.
 */
export function watchLine(line: LinePressure, engines: readonly LiveEngine[], now: number, seconds: number, busy = false, spread = true) {
  const tiles = engines.flatMap((engine) => engine.lineTiles(seconds, busy));
  if (!line.observe(now, seconds, Math.max(0, ...tiles.map(({ keys }) => keys)), tiles, spread)) return false;
  for (const engine of engines) engine.lineChanged();
  return true;
}

const latestCodec = new WeakMap<LiveLane, Codec>();

function choiceMessage(profile: Profile, reason: SelectionReason) {
  const reasons: Record<SelectionReason, string> = {
    size: '', codec: 'because the preferred codec is unavailable.',
    'decoder-pressure': 'because the decoder could not keep up.', application: 'at the application’s request.',
    line: 'because the connection could not keep up.',
  };
  return reasons[reason] ? `Using ${profile} ${reasons[reason]}` : '';
}

/** Over 32 lanes is the server's lane limit, which it reports as invalid_value. */
const LANE_LIMIT = 32;

/**
 * Whether a refused subscription can work when asked again unchanged: the server's rate limit, the lane limit, an
 * outstanding replacement, a database or storage failure, and not_found, which a camera turned off in its settings
 * gets until it is turned on again. Anything else (an invalid or malformed request within the lane limit, a feature
 * the server does not have, forbidden, a code this client does not know) cannot.
 */
export function retryable(code: string, lanes: number) {
  return code === 'rate_limited' || code === 'unavailable' || code === 'conflict' || code === 'not_found' ||
    (code === 'invalid_value' && lanes > LANE_LIMIT);
}

/**
 * The words for a lane the server closed, where a client shows them: the camera disabled or removed have their own;
 * any other reason is named as it came.
 */
export function laneClosedWords(reason: string): string {
  if (reason === 'disabled') return 'This camera was disabled.';
  if (reason === 'removed') return 'This camera was removed.';
  return `Live stream closed (${reason}).`;
}
