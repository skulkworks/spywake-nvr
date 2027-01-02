import type { Codec, Direction, Info, Lane, Profile, Range } from './api';
import { acrossBinding, bindingAt } from './archive-bindings';
import { compressedBitDepth, copyCanvas, Decoder, paint, pictureAlone, pictureAspectOf, pictureRatio, redrawHeld, sameView, WHOLE } from './decoder';
import type { CanvasContext, FrameInfo, PictureView, TilePlace } from './decoder';
import { HIDDEN_RELEASE_MS } from './media';
import type { MediaChannel, MediaSession } from './media';
import { Backoff } from './retry';
import type { DeviceSize } from './stream-choice';
import { DECODED_LANE_BYTES, frameBytes, liveDecodedPool } from './live-scheduler';
import { BoxPainter, drawnOf, probeBoxes, sameDrawing, sameFocus, scalePlace, type BoxFocus, type HitAnswer, type HitGeometry, type LaidBox } from './box-paint';
import type { BoxProbe, DrawnBoxPlace } from './box-paint';
import { Overlays, boxesAt, type DrawnBox } from './overlays';
import { anyBoxes, boxSettings, shownBoxes } from './box-settings';
import { mergeRegionBoxes, sameEventRegions, type EventRegion } from './event-regions';
import { ARCHIVE_BYTES_MAX, PlaybackState } from './playback';
import type { PlaybackStatus } from './playback';
import { PAINT_LOG } from './paint-log';
import { monotonicUs } from './clock';
import { SoundFeed, type SoundFault } from './sound-feed';
import type { SoundBlock, WireRecord } from './wire';
import { fontsComing } from './text-font';
import { cameraText, type TextFrame } from './text-overlay-format';
import { paintText, textFor, type TextInsets } from './text-overlays';
import { PendingSnapshots, snapshotOf, type Snapshot, type SnapshotPart } from './snapshot';

type Queued = { frame: VideoFrame; info: FrameInfo; overlays: Overlays; epoch: Epoch; group: number; fps?: number; once: boolean; bytes: number; ask: number };
/** `tracks` counts the Tracks records taken into the epoch's overlays, so a still picture knows when more came. */
type Epoch = { number: number; overlays: Overlays; tracks: number; group: number; format?: string; sequence?: number;
  /** Its Timing's detector period: the interval between its track samples, 0 without tracks. */
  periodUs: number;
  /** The time of its last picture taken in, for the stream's cadence. */
  lastPts?: number };
/**
 * The picture on screen, kept so it can be painted again: `tracks` is its epoch's count when it was last painted,
 * `playing` whether it was last painted as a playing picture (its boxes fading in), not yet looked at as a still one,
 * and `drawn` the boxes the painter last put on it, so a late record that changes none of them paints nothing again.
 */
type Shown = { textFrame: TextFrame; frame: VideoFrame; info: FrameInfo; epoch: Epoch; tracks: number; playing: boolean; bytes: number; drawn: readonly LaidBox[] };
const WAIT_FOR_DECODED_SPACE_MS = 1_000;
/** How far ahead of the picture its sound is decoded. The rest waits as it came, however far the server is ahead. */
const SOUND_AHEAD_US = 2_000_000;
/** The most of it that waits, far above what comes with the pictures a lane is ever granted. */
const SOUND_BYTES_MAX = 8 * 1024 * 1024;

const pictureStorageFormat = ({ codec, width, height }: Pick<FrameInfo, 'codec' | 'width' | 'height'>, bitDepth: number) =>
  `${codec}:${width}:${height}:${bitDepth}`;

/**
 * The canvases of recorded stills whose lane has just closed, by camera: a grid has one tile for each, whose newest still
 * takes the place of the one before, so there are never more of them than tiles. The still stays on screen without its
 * lane, and WebKit loses the last drawing, leaving the page's canvas black for good, when a worker's canvas is collected
 * before the page has it, and now and then on a busy machine with the canvas still there: so it is also sent again, twice.
 */
const KEPT = new Map<string, { canvas: OffscreenCanvas; timers: ReturnType<typeof setTimeout>[] }>();
const KEPT_MS = 2_000;
const SENT_AGAIN_MS = [250, 1_000];
function keepForPage(camera: string, canvas: OffscreenCanvas, context: CanvasContext) {
  // The timers hold the canvas too: the still replaced goes with its own.
  KEPT.get(camera)?.timers.forEach(clearTimeout);
  KEPT.set(camera, {
    canvas,
    timers: [
      // A pixel drawn onto itself: any drawing makes the page's canvas take all of the worker's.
      ...SENT_AGAIN_MS.map((ms) => setTimeout(() => context.drawImage(canvas, 0, 0, 1, 1, 0, 0, 1, 1), ms)),
      setTimeout(() => KEPT.delete(camera), KEPT_MS),
    ],
  });
}
/** For tests: how many are kept. */
export const keptStills = () => KEPT.size;

/** Archive media is credited and decoded independently of the live socket. */
export class ArchiveEngine {
  readonly state: PlaybackState;
  private readonly context: CanvasContext;
  private readonly decoder: Decoder;
  private socket?: MediaChannel;
  private readonly retryBackoff = new Backoff();
  private frame = 0;
  private epoch?: Epoch;
  private group = 0;
  private gap = false;
  private decoderGroup?: number;
  private priorFormat?: string;
  private ready: Queued[] = [];
  private waiting: Queued[] = [];
  // The frame of the picture on screen, kept (in the view's decoded budget, so the shared pool sees it and can take it
  // back) until the next picture drawn replaces it, the pool reclaims the budget, or the view closes. A pause, a hidden
  // tab, a seek, step or play still positioning, a recording reopened, and a lane closed or lost with its picture on
  // screen all keep it: a still picture whose Tracks records arrive after it was painted is painted again with them,
  // one painted playing with a box fading in is painted again at full strength once it is paused or held, and a change
  // of zoom or size draws it again whenever it is still the picture on screen.
  private shown?: Shown;
  /**
   * With that frame gone, what the canvas held when it was next to change its size or part: every size and part until the
   * next picture is drawn from it, so zooming in and out again loses nothing.
   */
  private held?: { context: CanvasContext; view: PictureView | null };
  /** Snapshots waiting for a picture: the picture on screen was let go, so it is asked for again (`snapshot`). */
  private readonly snapshots = new PendingSnapshots();
  /** Asks made of this lane (play, step, seek, scrub), counted: each picture carries the one it answers. */
  private asks = 0;
  /** Put away (`putAway`) after this many asks: a picture that answers one of them keeps no frame. */
  private awayUpTo = -1;
  /** The part of the picture drawn (a zoom), or null for the whole of it. */
  private view: PictureView | null = null;
  /** The number of the last `place` (0 for the one it was opened with), for the status to say. */
  private placed?: number;
  /** The `place` the picture on the canvas was drawn for, said as `placed` (`sayPlaced`). */
  private drawnFor?: number;
  /** The boxes last drawn, for the probe. */
  private readonly places: DrawnBoxPlace[] = [];
  /** Draws the boxes on the canvas, and keeps its labels' places from one picture to the next. */
  private readonly painter = new BoxPainter();
  /** `left_object` and `object_removed` event regions to draw over matching pictures. */
  private eventRegions: readonly EventRegion[] = [];
  /** The interval between the stream's pictures, measured from the pictures taken in (0 before two): kept across epochs. */
  private pictureUs = 0;
  /** The read-ahead for boxes the last grant was asked with (`topUp`). */
  private aheadGranted = 0;
  private waitingForSpaceAt?: number;
  /**
   * The epoch a pause ended: near now the server sends its Tracks records up to the paused picture after the
   * pause's reply, once the store has them, until the next positioning command. They go to the picture on screen,
   * which is painted again with them. It is the epoch the server was sending, which is not the one on screen when the
   * pause came while the decoder drained for a new epoch: those records are then taken in and not drawn.
   */
  private pausedEpoch?: Epoch;
  /** The epoch of the newest record the server sent since the last positioning barrier, whether decoded yet or not. */
  private wireEpoch?: number;
  private readonly measuredPictureBytes = new Map<string, number>();
  private readonly archiveMemory = liveDecodedPool.archiveView((limit) => this.reclaim(limit), () => this.minimumReadAhead());
  private readonly decoded = this.archiveMemory.budget;
  private inbox: (WireRecord | 'gap')[] = [];
  private inboxBytes = 0;
  private processing = false;
  private serial = 0;
  private ended = false;
  private opening = false;
  private disposed = false;
  private laidOut: boolean;
  private wasPlaying = false;
  /** While hidden: when the socket closes to give the window's slot back (`HIDDEN_RELEASE_MS`). */
  private hiddenRelease?: ReturnType<typeof setTimeout>;
  private average = 64 * 1024;
  private currentAnchor?: { pts: number; local: number; group: number };
  private rateMeasure?: { pts: number; local: number };
  private lastDraw = 0;
  private creditLimit: number;
  private readyLimit = 16;
  private pictureBytes = 0;
  private refill?: 'pending' | 'requested';
  private refillRequest?: number;
  private sparseAnchor?: { pts: number; local: number };
  private openingAction?: () => void;
  /** The action waiting on the socket (`openingAction`) is a play: hidden then, the wish to play holds. */
  private openingPlays = false;
  private binding: Range;
  private readonly limit: number;
  private lane = 1;
  private nextLane = 1;
  private replacing?: { request: number; lane: number; range: Range };
  private retry?: ReturnType<typeof setTimeout>;
  private continuation?: { at: number; rate: number; sparse?: boolean; ask: number };
  private stepRequest?: { request: number; direction: Direction };
  /** Where its sound goes while it is heard, the blocks still to be decoded, and the recording's time that is heard. */
  private ear?: { readonly feed: SoundFeed; readonly fault: (fault: SoundFault | { code: string }) => void };
  private sounds: SoundBlock[] = [];
  private soundBytes = 0;
  private soundUs?: number;
  /**
   * With analysis, the lanes ask for the tracks and for operation 6: whether a recorded track is not moving comes from it
   * alone (parked replay), never from the mirror, which says what is true now.
   */
  private readonly analysis: boolean;

  constructor(info: Info, private readonly camera: string,
    readonly profile: Profile, readonly range: Range, private readonly codecs: Codec[],
    private readonly canvas: OffscreenCanvas, private readonly fps = 20, private readonly coverage: readonly Range[] = [range],
    private readonly session: MediaSession, private visible = true, private readonly follow = false, private readonly scrubCard = false, place?: TilePlace, tile = false) {
    this.creditLimit = info.limits.playback_credit_max;
    this.limit = info.limits.playback_max_duration_us;
    this.analysis = info.capabilities.includes('analysis.v1');
    this.binding = bindingAt(range, this.limit, range.start_us);
    const context = canvas.getContext('2d', { alpha: false });
    if (!context) throw new Error('Canvas 2D is unavailable.');
    this.context = context;
    if (place) {
      this.placed = 0;
      this.view = place.view;
      this.painter.shown = place.marks ? WHOLE : null;
      this.painter.resized(place.size);
    }
    // Its boxes follow the owner's choice for the grid, and one cut off by the crop marks its edge.
    this.painter.tile = tile;
    this.laidOut = canvas.width !== 0 && canvas.height !== 0;
    this.decoder = new Decoder((frame, info) => {
      const epoch = this.epoch;
      const display = this.state.decoded(info);
      if (!epoch) { frame.close(); return; }
      const format = pictureStorageFormat(info, info.bitDepth ?? 8);
      const bytes = frameBytes(frame, info.bitDepth);
      const calibratedBytes = Math.max(bytes, this.measuredPictureBytes.get(format) ?? 0);
      this.measuredPictureBytes.set(format, calibratedBytes);
      this.setPictureBytes(calibratedBytes);
      this.measureCadence(epoch, display === 'hold' && this.state.isPlay && !this.state.keyOnly ? info.ptsUs : undefined);
      if (display === 'skip') { frame.close(); return; }
      const item = { frame, info, overlays: epoch.overlays, epoch, group: epoch.group, once: display === 'once',
        fps: this.pictureUs ? 1_000_000 / this.pictureUs : undefined, bytes, ask: this.state.answering };
      if (!this.waiting.length) this.makeRoomForNext(bytes);
      if (!this.waiting.length && this.ready.length < this.readyLimit && this.decoded.reserve(bytes)) this.ready.push(item);
      else {
        this.waiting.push(item);
        if (!this.ready.length) this.waitingForSpaceAt ??= performance.now();
      }
    }, (error) => this.fail(error.message), undefined, (submitted) => {
      if (!submitted && !this.waiting.length) this.makeRoomForNext(this.pictureBytes);
      return !this.refill && !this.waiting.length && this.ready.length + submitted < this.readyLimit &&
        this.decoded.fits((submitted + 1) * this.pictureBytes);
    });
    this.state = new PlaybackState(this.binding, info.limits.playback_credit_max, {
      send: (action) => {
        const request = this.socket?.playback(this.lane, action) ?? null;
        if (request !== null && action.op === 'step') this.stepRequest = { request, direction: action.direction };
        if (request !== null && action.op === 'play' && this.refill === 'requested') this.refillRequest = request;
        return request;
      },
      barrier: (paused) => this.barrier(paused),
      clockReset: () => { this.currentAnchor = this.rateMeasure = undefined; },
      finish: () => { this.ended = true; void this.process(); },
    });
    if (this.laidOut && this.visible) this.open();
    if (visible) this.frame = requestAnimationFrame(this.render);
  }

  get status(): PlaybackStatus { return { ...this.state.status }; }
  play(rate = this.state.status.rateQuarters, at?: number, sequence?: number) {
    const ask = ++this.asks;
    if (at !== undefined) {
      this.sparseAnchor = undefined;
      this.run(() => this.state.answer(ask, () => this.state.play(rate, at, sequence)), at, true);
      return;
    }
    if (this.state.terminal && this.state.onHold && this.state.answer(ask, () => this.state.play(rate))) return;
    const displayed = this.state.status.displayed;
    if (rate > 16 && displayed && displayed.ptsUs + 1 >= this.binding.end_us) {
      const at = acrossBinding(this.binding, this.coverage, 'forward');
      if (at !== undefined) this.run(() => this.state.answer(ask, () => this.state.play(rate, at)), at, true);
      else this.state.status.error = 'End of recorded coverage.';
      return;
    }
    this.sparseAnchor = undefined;
    this.run(() => this.state.answer(ask, () => this.state.play(rate)), undefined, true);
  }
  pause(afterPicture = true) {
    this.continuation = this.sparseAnchor = undefined;
    this.openingAction = undefined;
    this.state.pause(afterPicture);
  }
  shortPause() {
    this.openingAction = undefined;
    this.state.shortPause();
  }
  /**
   * Hear it: its sound goes to `port`, by the clock its pictures are shown by. The server sends it with the pictures of a
   * play at 1× only. Null: no more, and none is asked for.
   */
  hear(port: MessagePort | null, baseUs: number, fault: (fault: SoundFault | { code: string }) => void) {
    if (this.disposed) { port?.close(); return; }
    this.ear?.feed.close();
    this.dropSounds();
    this.ear = port ? { feed: new SoundFeed(port, baseUs, fault), fault } : undefined;
    this.socket?.listen(port ? this.replacing?.lane ?? this.lane : null);
  }

  private dropSounds() {
    this.sounds = [];
    this.soundBytes = 0;
    this.soundUs = undefined;
  }

  /** The picture never waits for a block: what can't be kept is left out. */
  private takeSound(block: SoundBlock) {
    if (!this.ear || this.soundBytes + block.data.length > SOUND_BYTES_MAX) return;
    this.sounds.push(block);
    this.soundBytes += block.data.length;
    this.soundUs ??= block.ptsUs;
  }

  /** Keeps the sound at the picture: silent unless it plays at 1×, and also while it waits for its next picture. */
  private playSound(now: number) {
    const { ear } = this;
    if (!ear) return;
    const clock = this.visible && this.state.sounds ? this.currentAnchor : undefined;
    ear.feed.lag(clock ? clock.pts - Math.round((performance.timeOrigin + clock.local) * 1000) : null, true);
    if (clock) this.soundUs = clock.pts + (now - clock.local) * 1000;
    while (this.sounds.length && this.soundUs !== undefined && this.sounds[0].ptsUs < this.soundUs + SOUND_AHEAD_US) {
      const block = this.sounds.shift()!;
      this.soundBytes -= block.data.length;
      ear.feed.receive(block);
    }
  }

  step(direction: Direction) {
    const ask = ++this.asks;
    this.run(() => this.state.answer(ask, () => this.state.step(direction)));
  }
  /** Play stops before the first picture at or after this time (a clip's end): that picture is never drawn. */
  stopAt: number | null = null;
  private textInsets?: TextInsets;

  setTextInsets(insets: TextInsets) {
    this.textInsets = insets;
    this.repaintShown();
  }

  /**
   * A snapshot of the picture on screen at the stream's full size, or `part` of it: the picture kept for it. When that was let go (a
   * seek on its way, the lane closed after a long pause, or the pool took its memory back), nothing asks for it
   * again, since a seek here could replace one the screen is waiting on: the snapshot takes that same picture (its
   * time and sequence) if playback paints it again within SNAPSHOT_WAIT_MS, and is null otherwise, at once when the
   * lane has ended and nothing more can be painted.
   */
  snapshot(boxes = false, text = false, part?: SnapshotPart | null): Promise<Snapshot | null> {
    if (this.disposed) return Promise.resolve(null);
    const config = text ? cameraText(this.camera, true) : undefined;
    const coming = fontsComing(config);
    if (coming) return coming.then(() => this.snapshot(boxes, text, part));
    const shown = this.shown;
    if (shown) return snapshotOf(shown.frame, shown.info.ptsUs,
      boxes ? this.drawnBoxes(shown.epoch.overlays, shown.info.ptsUs, shown.playing) : null, config, shown.textFrame, pictureAspectOf(this.context, this.view), part);
    const displayed = this.state.status.displayed;
    if (!displayed || this.state.terminal) return Promise.resolve(null);
    return this.snapshots.wait(displayed, boxes, config, part);
  }

  /**
   * The boxes of the picture at `pts` as drawn on screen (`playing` false for a still picture), also for a snapshot
   * with boxes. At 8× and faster (key pictures only, one a second or less) none: they would jump from place to place.
   */
  private drawnBoxes(overlays: Overlays, pts: number, playing: boolean) {
    if (this.state.keyOnly) return [];
    return mergeRegionBoxes(shownBoxes(boxesAt(this.context, this.view, overlays, pts, playing)), this.eventRegions, pts, boxSettings().on);
  }
  /** `rate`: play at it follows at once (`PlaybackState.seek`). */
  seek(at: number, rate?: number) {
    const ask = ++this.asks;
    this.sparseAnchor = undefined;
    // This near to where play is to stop, a play could start past it: the picture itself is asked for.
    const plays = this.stopAt !== null && this.stopAt - at < 1_000_000 ? undefined : rate;
    this.run(() => this.state.answer(ask, () => this.state.seek(at, plays)), at);
  }
  scrub(at: number) {
    const ask = ++this.asks;
    this.run(() => this.state.answer(ask, () => this.state.scrub(at)), at);
  }

  /**
   * The picture on the canvas is no longer shown and will not be drawn again (the scrub card once its drag ends): its
   * frame is let go now rather than kept until the next picture, the pool's reclaim or the close, and so is the frame
   * of any picture still to come for what was asked before, even once something new is asked (play, a step, a seek or
   * a scrub, which may wait its turn behind it): the page may have stopped waiting for that picture. Pictures that
   * answer what is asked afterwards are kept as usual.
   */
  putAway() {
    this.awayUpTo = this.asks;
    this.dropShown();
    this.setHeld(undefined);
  }

  /** The picture on screen drawn again from its kept frame, through the view, with its boxes at their usual width. */
  private repaintShown() {
    const shown = this.shown;
    if (!shown) return false;
    paint(this.context, shown.frame, this.view);
    shown.drawn = this.paintBoxes(this.drawnBoxes(shown.epoch.overlays, shown.info.ptsUs, shown.playing), shown.textFrame);
    return true;
  }

  /**
   * The boxes of the picture at `pts` drawn over it through the view, counted in the status; what was drawn, for
   * `Shown.drawn`.
   */
  private textLayout(frame: TextFrame) {
    return textFor(this.context, this.painter, this.scrubCard ? undefined : cameraText(this.camera), frame, this.textInsets);
  }

  private paintBoxes(boxes: readonly DrawnBox[], frame: TextFrame) {
    const pts = frame.pts!;
    const layout = this.textLayout(frame);
    const drawing = this.painter.draw(this.context, boxes, this.view, __SW_TEST_HOOKS__ ? this.places : undefined, { pts, exclude: layout.rects });
    paintText(this.context, layout, this.painter.ratio);
    this.state.status.boxes = drawing.drawn;
    this.state.status.faint = drawing.faint;
    // For the specs, each paint as it is made, with the boxes the painter put on the canvas (test build only).
    if (__SW_TEST_HOOKS__) PAINT_LOG.logPaint(this, { ptsUs: pts, boxes: drawnOf(drawing.items) });
    return drawing.items;
  }

  /** The stream's picture interval, from consecutive ordinary-play pictures in decoder output order. */
  private measureCadence(epoch: Epoch, ptsUs: number | undefined) {
    const last = epoch.lastPts;
    epoch.lastPts = ptsUs;
    if (last === undefined || ptsUs === undefined) return;
    const interval = ptsUs - last;
    if (interval <= 0 || interval > 2_000_000) return;
    this.pictureUs = this.pictureUs ? (3 * this.pictureUs + interval) / 4 : interval;
  }

  /**
   * The pictures read ahead for boxes: one sample interval of pictures at the stream's own cadence and the
   * picture after it, so the sample after a picture is sent before it is shown. Only while the view can draw boxes, and
   * none before its Timing and cadence are known (the ordinary window then, as without boxes). A store read late anyway
   * is accepted: recorded playback never holds a picture for its boxes, and their estimates cover the gap.
   */
  private boxAhead() {
    const periodUs = this.epoch?.periodUs ?? 0;
    if (!periodUs || !this.pictureUs) return 0;
    const settings = boxSettings();
    if (!anyBoxes(settings) || !this.painter.drawsAny(this.canvas.width, this.view, settings.style)) return 0;
    return Math.ceil(periodUs / this.pictureUs) + 1;
  }

  /** The owner's box settings changed: the picture on screen is drawn again with them. */
  boxesChanged() { this.repaintShown(); }
  /** No boxes on the canvas while its picture is compared with an enhanced one. */
  hideBoxes(hidden: boolean) {
    if (this.painter.hidden === hidden) return;
    this.painter.hidden = hidden;
    this.repaintShown();
  }

  /** What a press at `x`, `y` (fractions of the canvas), made at `at`, is on in the drawing on screen then. */
  hit(x: number, y: number, touch: boolean, against: HitGeometry | null = null, at: number | null = null): HitAnswer {
    return this.painter.hit(x, y, touch, against, at);
  }

  /** The box under the pointer, or none: the picture on screen is drawn again at once with it. */
  setFocus(focus: BoxFocus | null) {
    if (sameFocus(this.painter.focus, focus)) return;
    this.painter.focus = focus;
    this.repaintShown();
  }

  /** The events player's event, by its tracks' IDs, or null: the picture on screen is drawn again with it. */
  setEventTracks(tracks: readonly string[] | null) {
    this.painter.event = tracks ? new Set(tracks) : null;
    this.repaintShown();
  }

  /** `left_object` and `object_removed` event regions for this lane: repaints when the list changes. */
  setEventRegions(regions: readonly EventRegion[]) {
    if (sameEventRegions(this.eventRegions, regions)) return;
    this.eventRegions = regions;
    this.repaintShown();
  }

  /** For tests: the boxes last drawn on the canvas and whether their ink is there (`probeBoxes`). */
  probe(): BoxProbe | null {
    if (!__SW_TEST_HOOKS__) return null;
    const { width, height } = this.canvas;
    const under = this.shown ? pictureAlone(this.shown.frame, this.view, width, height) : null;
    return probeBoxes(this.context, this.places, this.view, this.shown?.info.ptsUs ?? null, under, this.painter.ratio);
  }

  /**
   * What the canvas of a grid tile or an open camera holds, all of it at once. `serial` goes back in the status as `placed` once the picture is
   * drawn for it, or as `scaled` where its frame was gone and only what the canvas held could be moved. One of no size
   * has nothing to draw: the canvas keeps what it was last given.
   */
  place({ size, view, marks }: TilePlace, serial: number) {
    if (size.width <= 0 || size.height <= 0) return;
    const { status } = this.state;
    const already = this.drawnFor === this.placed && sameView(this.view, view) && this.canvas.width === size.width && this.canvas.height === size.height;
    this.placed = serial;
    const shown = marks ? WHOLE : null;
    const marked = this.painter.shown !== shown;
    this.painter.shown = shown;
    const looks = this.resize(size, view, marked);
    // Without a picture yet, the first one drawn is drawn for it (`render`).
    if (!status.displayed) return;
    if (this.shown || (already && !looks)) this.drawnFor = serial;
    else status.scaled = serial;
    if (!this.visible) this.sayPlaced();
  }

  /**
   * Tells the page what the picture on the canvas is drawn for: in the frame after it was, by when the page has the
   * drawing, or at once in a hidden tab, where no frame comes.
   */
  private sayPlaced() { if (this.drawnFor !== undefined) this.state.status.placed = this.drawnFor; }

  /** Whether the boxes are drawn differently for it, whatever the pixels do. */
  resize(size: DeviceSize, view = this.view, marked = false): boolean {
    const from = this.view;
    this.view = view;
    if (size.width <= 0 || size.height <= 0) return false;
    // Boxes are sized in CSS pixels: a new ratio or CSS size at the same pixels draws them again.
    const looks = this.painter.resized(size) || marked;
    const moved = !sameView(from, view);
    const sized = this.canvas.width !== size.width || this.canvas.height !== size.height;
    if (!sized && (!moved || this.shown)) {
      if (looks || moved) this.repaintShown();
      return looks;
    }
    // The picture on screen is drawn again from its kept frame at the new size, its boxes placed and drawn afresh. Only
    // with no frame kept (the pool took it back) is the old bitmap scaled, boxes and all, and the places with it.
    const before = { width: this.canvas.width, height: this.canvas.height };
    if (!this.shown && this.state.status.displayed && !this.held) {
      const context = copyCanvas(this.context);
      if (context) this.setHeld({ context, view: from });
    }
    if (sized) {
      this.canvas.width = size.width;
      this.canvas.height = size.height;
    }
    if (!this.repaintShown()) {
      // No frame kept: the old drawing scaled (or nothing), which presses are not tested against.
      this.painter.forget();
      if (this.held) {
        // Where the part drawn has changed with it, what the canvas held goes where it belongs in the new part.
        redrawHeld(this.context, this.held.context, this.held.view, view);
        // The specs' paint log and probe: the same picture and boxes again, scaled (test build only).
        if (__SW_TEST_HOOKS__) {
          PAINT_LOG.logAgain(this);
          if (moved) this.places.length = 0;
          else for (const place of this.places) scalePlace(place, size.width / before.width, size.height / before.height);
        }
      }
    }
    if (!this.laidOut) {
      this.laidOut = true;
      if (this.visible) this.open();
    }
    return looks;
  }

  setVisible(visible: boolean) {
    if (visible === this.visible) return;
    this.visible = visible;
    if (!visible) {
      cancelAnimationFrame(this.frame);
      this.sayPlaced();
      // Playing, or a play waiting on the socket (one asked for when the tab showed again while another window held
      // the slot): shown again, it plays on.
      this.wasPlaying = (!!this.state.isPlay && !this.state.onHold) || (this.openingAction !== undefined && this.openingPlays);
      this.pause(false);
      this.playSound(performance.now());
      // A hidden tab keeps the picture on screen, and its frame, for a zoom or a new size when it shows again.
      this.barrier();
      this.hiddenRelease = setTimeout(() => {
        this.hiddenRelease = undefined;
        this.releaseHidden();
      }, HIDDEN_RELEASE_MS);
      return;
    }
    this.frame = requestAnimationFrame(this.render);
    clearTimeout(this.hiddenRelease);
    this.hiddenRelease = undefined;
    if (this.wasPlaying) {
      this.wasPlaying = false;
      this.state.disconnected('');
      this.play();
    } else if (this.laidOut && !this.socket) this.open();
  }

  /**
   * Hidden for HIDDEN_RELEASE_MS: the socket closes, as a hidden live view's does, so another window can take this
   * one's slot. The picture on screen and its place stay; shown again, the recording is opened again and playback goes
   * on from that picture, paused if it was paused, as after a lane closed for a long pause.
   */
  private releaseHidden() {
    if (this.disposed || this.visible || !this.socket) return;
    this.cancelRetry();
    this.openingAction = undefined;
    const socket = this.socket;
    this.socket = this.replacing = undefined;
    this.opening = false;
    socket.close(true);
    if (!this.state.terminal) this.state.disconnected('');
  }

  /** `keep`: the page keeps the still on the canvas on screen (`keepForPage`). */
  close(keep = false) {
    this.disposed = true;
    this.ear?.feed.close();
    this.ear = undefined;
    clearTimeout(this.hiddenRelease);
    this.cancelRetry();
    cancelAnimationFrame(this.frame);
    if (keep && this.state.status.displayed) keepForPage(this.camera, this.canvas, this.context);
    this.socket?.close();
    this.barrier();
    this.dropShown();
    this.setHeld(undefined);
    this.archiveMemory.close();
    this.snapshots.clear();
  }

  private run(action: () => void, at?: number, plays = false) {
    if (this.disposed || this.session.ended) return;
    this.cancelRetry();
    if (!this.laidOut || !this.visible || this.opening || this.replacing) {
      this.openingAction = () => this.run(action, at, plays);
      this.openingPlays = plays;
      return;
    }
    const range = at === undefined ? this.binding : bindingAt(this.range, this.limit, at);
    if (this.state.terminal || range.start_us !== this.binding.start_us || !this.socket) {
      this.openingAction = () => this.run(action, at, plays);
      this.openingPlays = plays;
      if (this.state.terminal) {
        // Why the lane ended is no answer to this ask (`CameraPlayback.askAgain`).
        this.state.status.error = '';
        this.state.status.refused = null;
      }
      do { this.nextLane = this.nextLane % 65535 + 1; } while (this.nextLane === this.lane);
      const lane = this.nextLane;
      const request = this.socket?.subscribe([this.subscription(lane, range)]);
      if (request != null) {
        this.replacing = { request, lane, range };
        if (this.ear) this.socket?.listen(lane);
      } else this.open(range);
      return;
    }
    action();
  }

  private subscription(lane: number, range: Range): Lane {
    // Only the binding that reaches the end of the range follows: the caller gives a range ending after the server's
    // now when it wants playing near now to wait for new pictures.
    const follow = this.follow && range.end_us === this.range.end_us;
    return {
      lane, camera_id: this.camera, stream: this.profile, codecs: this.codecs,
      source: { kind: 'recorded', range, ...(follow ? { follow: true } : {}) }, tracks: this.analysis,
      ...(this.analysis ? { still: true } : {}),
    };
  }

  private completeBinding(range: Range) {
    this.binding = range;
    this.state.open(range);
    const queued = this.openingAction;
    this.openingAction = undefined;
    queued?.();
  }

  private open(range = this.binding) {
    this.socket?.close();
    this.opening = true;
    this.lane = this.nextLane = 1;
    this.state.status.phase = 'opening';
    this.socket = this.session.open('archive', [this.subscription(this.lane, range)], {
      reply: (reply) => {
        if ((reply.type === 'accepted' || reply.type === 'rejected') && this.opening && reply.request === 1) {
          this.opening = false;
          if (reply.type === 'accepted') this.completeBinding(range);
          else this.state.disconnected(reply.error.message);
          return;
        }
        if ((reply.type === 'accepted' || reply.type === 'rejected') && this.replacing?.request === reply.request) {
          const replacement = this.replacing;
          this.replacing = undefined;
          if (reply.type === 'accepted') {
            this.retryBackoff.reset();
            this.lane = replacement.lane;
            this.completeBinding(replacement.range);
          } else {
            this.state.status.error = reply.error.message;
            if (this.ear) this.socket?.listen(this.lane);
            const queued = this.openingAction;
            this.openingAction = undefined;
            if (reply.error.code === 'unavailable' && queued) this.retry = setTimeout(() => {
              this.retry = undefined;
              queued();
            }, this.retryBackoff.delay());
          }
          return;
        }
        if (reply.type === 'gap' && !this.refill && reply.lane === this.lane && this.state.acceptsGap(reply)) {
          this.sparseAnchor = undefined;
          this.inbox.push('gap');
          void this.process();
        }
        if (reply.type === 'closed' && reply.lane !== this.lane) return;
        if (reply.type === 'closed' && !this.replacing && this.state.isPlay &&
            (reply.reason === 'ended' || (reply.reason === 'idle' && this.state.keyOnly))) {
          const sparseAt = reply.reason === 'idle'
            ? (this.ready.at(-1)?.info.ptsUs ?? this.state.status.displayed?.ptsUs ?? this.state.status.target?.target_us ?? this.binding.start_us) + 1
            : undefined;
          const at = sparseAt !== undefined && sparseAt < this.binding.end_us
            ? sparseAt : acrossBinding(this.binding, this.coverage, 'forward');
          if (at !== undefined) this.continuation = { at, rate: this.state.status.rateQuarters, sparse: sparseAt !== undefined, ask: this.state.answering };
        }
        const step = this.stepRequest;
        if (reply.type === 'rejected' && reply.request === this.refillRequest) {
          this.fail(reply.error.message);
          return;
        }
        this.state.reply(reply);
        if (step && (reply.type === 'positioned' || reply.type === 'rejected') && reply.request === step.request) {
          this.stepRequest = undefined;
          if (reply.type === 'rejected' && reply.error.code === 'range_end') {
            const at = acrossBinding(this.binding, this.coverage, step.direction);
            if (at !== undefined) this.seek(at);
          }
        }
      },
      refusedSound: (code) => this.ear?.fault({ code }),
      record: (record) => {
        // Past the pictures' queue, which waits for the decoder: a block is there before its picture is shown.
        if (record.payload.kind === 'sound') {
          if (this.visible && !this.refill && !record.payload.end) this.takeSound(record.payload);
          return;
        }
        this.wireEpoch = record.epoch;
        if (record.payload.kind === 'tracks' && !this.epoch && this.pausedEpoch?.number === record.epoch) this.afterPause();
        if (record.payload.kind === 'picture') {
          if (!this.state.picture()) throw new Error('Archive picture arrived without credit.');
          if (!this.visible || this.refill) return;
          const bytes = record.payload.data.buffer.byteLength;
          if (this.inboxBytes + this.decoder.retainedBytes + bytes > ARCHIVE_BYTES_MAX) {
            this.creditLimit = Math.max(1, Math.floor(this.creditLimit / 2));
            this.fail('Archive input reached its byte limit. Resume with a smaller credit window.');
            return;
          }
          this.average = 0.875 * this.average + 0.125 * bytes;
          this.inboxBytes += bytes;
        }
        if (!this.visible || this.refill) return;
        this.inbox.push(record);
        void this.process();
      },
      disconnected: (message) => {
        const replace = this.replacing ? this.openingAction : undefined;
        this.socket = this.replacing = undefined;
        this.opening = false;
        this.openingAction = undefined;
        if (!this.state.terminal) this.state.disconnected(message);
        replace?.();
      },
    });
    if (this.ear) this.socket.listen(this.lane);
  }

  private setPictureBytes(bytes: number) {
    this.pictureBytes = bytes;
    // One picture's place is the one on screen.
    this.readyLimit = Math.max(1, Math.min(16, Math.floor(DECODED_LANE_BYTES / bytes) - 1));
  }

  /**
   * The next picture does not fit while the picture on screen keeps its frame, and nothing else is ready to show: the
   * frame's memory is taken back. Its drawn picture stays on the canvas (only a redraw needed the frame), so a zoom or
   * a resize until the next picture is painted draws nothing new (`setView`, `resize`) instead of the seek stalling.
   */
  private makeRoomForNext(bytes: number) {
    if (this.shown && !this.ready.length && bytes > 0 && !this.decoded.fits(bytes)) this.letGoShown();
  }

  private admitWaiting(now: number) {
    if (!this.ready.length) this.makeRoomForNext(this.waiting[0]?.bytes ?? 0);
    while (this.waiting.length && this.ready.length < this.readyLimit && this.decoded.reserve(this.waiting[0].bytes)) {
      this.ready.push(this.waiting.shift()!);
    }
    if (!this.waiting.length || this.ready.length) this.waitingForSpaceAt = undefined;
    else {
      this.waitingForSpaceAt ??= now;
      if (now - this.waitingForSpaceAt >= WAIT_FOR_DECODED_SPACE_MS) this.fail('The shared decoded picture budget is full.');
    }
  }

  private minimumReadAhead() {
    const first = this.ready[0]?.bytes ?? 0;
    return first + (this.ready[1]?.bytes ?? first);
  }

  private reclaim(limit: number) {
    if (limit < this.minimumReadAhead()) {
      this.fail('Live views reclaimed the decoded picture budget. Resume archive playback when space is available.');
      return;
    }
    this.letGoShown();
    while (this.decoded.retained > limit) {
      const item = this.ready.pop()!;
      this.decoded.release(item.bytes);
      item.frame.close();
    }
    // The kept pictures are contiguous. Once displayed, refill after the last
    // one rather than jumping across the tail removed from the decode queue.
    this.refill = 'pending';
    this.discardInput();
  }

  private cancelRetry() {
    clearTimeout(this.retry);
    this.retry = undefined;
  }

  private fail(message: string) {
    this.cancelRetry();
    this.openingAction = undefined;
    const socket = this.socket;
    this.socket = this.replacing = undefined;
    this.opening = false;
    socket?.close();
    this.state.disconnected(message);
  }

  private discardInput() {
    this.serial++;
    this.processing = false;
    this.inbox = [];
    this.inboxBytes = 0;
    for (const item of this.waiting) item.frame.close();
    this.waiting = [];
    this.waitingForSpaceAt = undefined;
    this.decoder.clear();
  }

  /**
   * Pictures in flight and queued are dropped; the picture on screen keeps its frame until it is replaced. A pause
   * keeps the epoch the server was sending for its Tracks records, those still to be taken in included.
   */
  private barrier(paused = false) {
    this.dropSounds();
    this.ear?.feed.clear();
    const number = paused ? this.wireEpoch : undefined;
    const kept = number === undefined ? undefined : [this.epoch, this.pausedEpoch].find((epoch) => epoch?.number === number) ??
      { number, overlays: new Overlays({ stillOps: this.analysis }), tracks: 0, group: 0, periodUs: 0 };
    const tracks = kept ? this.inbox.filter((r) => r !== 'gap' && r.epoch === kept.number && r.payload.kind === 'tracks') : [];
    this.discardInput();
    this.state.status.afterPause = null;
    if (!paused) this.wireEpoch = undefined;
    this.pausedEpoch = kept;
    this.inbox = tracks;
    this.refill = this.refillRequest = undefined;
    this.epoch = undefined;
    this.gap = false;
    this.decoderGroup = undefined;
    this.ended = false;
    this.continuation = undefined;
    this.stepRequest = undefined;
    this.lastDraw = 0;
    this.currentAnchor = this.rateMeasure = undefined;
    for (const item of this.ready) { this.decoded.release(item.bytes); item.frame.close(); }
    this.ready = [];
    if (this.inbox.length) void this.process();
  }

  /**
   * A Tracks record of the paused epoch arrived after the pause's Accepted: counted, and on the first, the boxes
   * the picture on screen has from everything that came before it (a test tells the boxes those records
   * bring from ones that came before the reply).
   */
  private afterPause() {
    const shown = this.shown;
    this.state.status.afterPause ??= {
      records: 0, boxesBefore: shown ? boxesAt(this.context, this.view, shown.epoch.overlays, shown.info.ptsUs, false).length : 0,
    };
    this.state.status.afterPause.records++;
  }

  /** Whether a fade-in leaves the boxes of a picture painted playing different from the same picture held still. */
  private fadesIn({ epoch: { overlays }, info: { ptsUs } }: Shown) {
    const aspect = pictureRatio(this.context, this.view);
    const playing = overlays.at(ptsUs, aspect);
    const still = overlays.at(ptsUs, aspect, false);
    return playing.length !== still.length || playing.some(({ identity, opacity }, i) =>
      still[i].identity !== identity || still[i].opacity !== opacity);
  }

  /**
   * The frame on screen is taken back while its picture stays on the canvas: drawn alone first if boxes are on it, so
   * a later settings change, which has no frame to draw again, leaves no stale box (as the live view does).
   */
  private letGoShown() {
    if (this.shown && (this.state.status.boxes > 0 || cameraText(this.camera))) {
      paint(this.context, this.shown.frame, this.view);
      this.state.status.boxes = this.state.status.faint = 0;
      if (__SW_TEST_HOOKS__) PAINT_LOG.logPaint(this, { ptsUs: this.shown.info.ptsUs, boxes: [] });
    }
    // Drawn alone, or about to be let go: its boxes take no presses any more.
    this.painter.forget();
    this.dropShown();
  }

  private dropShown() {
    if (this.shown) {
      this.shown.frame.close();
      this.decoded.release(this.shown.bytes);
    }
    this.shown = undefined;
  }

  /** Replaces the copy; the one it had gives its pixels back at once, not when it is collected. */
  private setHeld(held: ArchiveEngine['held']) {
    const old = this.held?.context.canvas;
    if (old) old.width = old.height = 0;
    this.held = held;
  }

  private async process() {
    if (this.processing) return;
    this.processing = true;
    const serial = this.serial;
    try {
      while (this.inbox.length) {
        const record = this.inbox.shift()!;
        if (record === 'gap') {
          this.gap = true;
          continue;
        }
        const { epoch, payload } = record;
        if (payload.kind === 'timing') {
          if (this.epoch?.number === epoch) throw new Error('Duplicate archive timing.');
          if (this.epoch) {
            await this.decoder.drain();
            if (this.serial !== serial) return;
            if (!this.state.keyOnly) this.decoder.clear();
          }
          this.epoch = { number: epoch, overlays: new Overlays({ stillOps: this.analysis }), tracks: 0, periodUs: payload.periodUs,
            group: this.decoderGroup === undefined || this.gap || !this.state.keyOnly ? ++this.group : this.decoderGroup };
          this.decoderGroup = this.epoch.group;
          this.gap = false;
          continue;
        }
        if (!this.epoch && payload.kind === 'tracks' && this.pausedEpoch?.number === epoch) {
          this.pausedEpoch.overlays.push(payload);
          this.pausedEpoch.tracks++;
          continue;
        }
        if (this.epoch?.number !== epoch) throw new Error('Archive record arrived before its epoch timing.');
        if (payload.kind === 'tracks') {
          this.epoch.overlays.push(payload);
          this.epoch.tracks++;
          continue;
        }
        // Taken as it came (`takeSound`).
        if (payload.kind === 'sound') continue;
        this.inboxBytes -= payload.data.buffer.byteLength;
        if (this.epoch.sequence === undefined && (!payload.key || !payload.config.length || !payload.reset)) {
          throw new Error('Archive epoch did not start with a configured reset key.');
        }
        if (this.epoch.sequence !== undefined && payload.sequence !== this.epoch.sequence + 1) {
          throw new Error('An archive decode dependency was lost.');
        }
        const format = `${payload.codec}:${payload.width}:${payload.height}`;
        if (this.epoch.format && this.epoch.format !== format) throw new Error('Archive format changed without an epoch.');
        if (!this.epoch.format && this.state.keyOnly && this.priorFormat && this.priorFormat !== format) {
          this.epoch.group = this.decoderGroup = ++this.group;
        }
        if (this.epoch.sequence === undefined && this.state.keyOnly && !this.decoder.matches(payload)) this.decoder.clear();
        if (this.epoch.sequence === undefined) {
          const depth = compressedBitDepth(payload.codec, payload.config);
          this.setPictureBytes(this.measuredPictureBytes.get(pictureStorageFormat(payload, depth)) ??
            Math.ceil(payload.width * payload.height * (depth > 8 ? 3 : 1.5)));
        }
        if (this.priorFormat !== format) this.pictureUs = 0;
        this.epoch.format = this.priorFormat = format;
        this.epoch.sequence = payload.sequence;
        this.decoder.push(payload);
      }
      if (this.state.needsPreviewDrain) {
        await this.decoder.drain();
        if (this.serial !== serial) return;
        if (this.state.needsPreviewDrain) throw new Error('The decoder did not return the positioned picture.');
      }
      if (this.ended) {
        await this.decoder.drain();
        if (this.serial !== serial) return;
        this.decoder.clear();
        this.ended = false;
      }
    } catch (error) {
      if (this.serial === serial) this.fail(error instanceof Error ? error.message : 'Archive decode failed.');
    } finally {
      if (this.serial === serial) {
        this.processing = false;
        // A record that came while this waited on the decoder (a seek's seed right behind the key it landed on, with
        // nothing after it while paused) found it busy: take it in now rather than at the next record.
        if (this.inbox.length) void this.process();
      }
    }
  }

  /**
   * Credit for what is queued, the read-ahead for boxes included (`boxAhead`), when the request slot is free: after
   * each render, and before a picture is presented when the read-ahead has grown since (Timing and the cadence just
   * known, or boxes turned on), so that top-up goes before the first presentation. Presentation never waits for its
   * reply or the store's read.
   */
  private topUp(now: number, widened = false) {
    const ahead = this.boxAhead();
    if (widened && ahead <= this.aheadGranted) return;
    this.aheadGranted = ahead;
    if (this.visible) this.state.grant(this.decoder.length + this.inbox.length + this.ready.length + this.waiting.length, this.inboxBytes + this.decoder.retainedBytes,
      this.average, this.fps, now, this.refill ? 0 : this.creditLimit, ahead);
  }

  private render = () => {
    const now = performance.now();
    this.sayPlaced();
    if (this.waiting.length) this.admitWaiting(now);
    this.topUp(now, true);
    const next = this.ready[0];
    let painted = false;
    const past = next !== undefined && !next.once && this.stopAt !== null && next.info.ptsUs >= this.stopAt;
    if (past && this.state.mayPresent) this.state.stop();
    else if (next && this.state.mayPresent) {
      if (!this.currentAnchor || this.currentAnchor.group !== next.group) {
        this.currentAnchor = { ...(this.sparseAnchor ?? { pts: next.info.ptsUs, local: now }), group: next.group };
        this.sparseAnchor = undefined;
        this.rateMeasure = undefined;
      }
      const due = this.currentAnchor.local + (next.info.ptsUs - this.currentAnchor.pts) / (1000 * this.state.rate);
      if (next.once || now >= due) {
        this.ready.shift();
        // The picture keeps its place in the budget while it is on screen; the one it replaces gives its place back.
        this.dropShown();
        this.setHeld(undefined);
        const { ptsUs: pts, width, height } = next.info;
        const textFrame = { pts, width, height, stream: this.profile, recorded: true,
          fps: next.fps };
        this.shown = { textFrame, frame: next.frame, info: next.info, epoch: next.epoch, tracks: next.epoch.tracks, playing: !next.once, bytes: next.bytes, drawn: [] };
        painted = true;
        // Painted before anything can take its frame back: making room for the next picture (admitting a waiting one,
        // the decoder resuming) may drop the picture on screen, which then stays on the canvas without its frame.
        paint(this.context, next.frame, this.view);
        // Its frame answers any snapshot waiting for it, captured now, before anything below can let the frame go.
        this.snapshots.take(next.frame, next.info.ptsUs, next.info.sequence, () => this.drawnBoxes(next.overlays, next.info.ptsUs, !next.once), textFrame, pictureAspectOf(this.context, this.view));
        // A picture shown once (sought, stepped, scrubbed) is a still picture: its boxes at full strength.
        const drawn = this.paintBoxes(this.drawnBoxes(next.overlays, next.info.ptsUs, !next.once), textFrame);
        if (this.shown?.frame === next.frame) this.shown.drawn = drawn;
        // It answers something asked before the lane was put away: drawn on the hidden canvas, but its frame is not
        // kept, also when something was asked since (the next drag's scrub, waiting its turn behind it).
        if (next.ask <= this.awayUpTo) this.dropShown();
        if (this.waiting.length) this.admitWaiting(now);
        this.decoder.resume();
        const measure = this.rateMeasure ??= { pts: next.info.ptsUs, local: now };
        if (now > measure.local) this.state.status.achieved = (next.info.ptsUs - measure.pts) / (1000 * (now - measure.local));
        this.lastDraw = now;
        this.state.presented(next.info, next.once);
        this.drawnFor = this.placed;
      }
    } else if (this.state.mayPresent && !next && this.lastDraw && !this.state.keyOnly &&
        now - this.lastDraw > Math.max(80, 2_000 / (this.fps * this.state.rate))) {
      this.currentAnchor = this.rateMeasure = undefined;
      this.state.buffering();
    }
    const shown = this.shown;
    if (!painted && shown && (!this.state.isPlay || this.state.onHold)) {
      // A still picture (sought, stepped, paused or held) whose boxes came after it was painted, or one painted playing
      // with a box still fading in, which a still picture shows at full strength: painted again only when that changes
      // what the painter would put on it (boxes switched off, or a record that does not touch the
      // picture, do not: nor a box the owner's style hides).
      const late = shown.tracks !== shown.epoch.tracks;
      const fading = shown.playing && this.fadesIn(shown);
      shown.playing = false;
      shown.tracks = shown.epoch.tracks;
      const boxes = late || fading ? this.drawnBoxes(shown.epoch.overlays, shown.info.ptsUs, false) : undefined;
      if (boxes && !sameDrawing(this.painter.laidOut(this.context, boxes, this.view, { pts: shown.info.ptsUs, exclude: this.textLayout(shown.textFrame).rects }), shown.drawn)) {
        paint(this.context, shown.frame, this.view);
        shown.drawn = this.paintBoxes(boxes, shown.textFrame);
        this.state.status.repaints++;
      }
    }

    if (this.refill === 'pending' && !this.ready.length && this.state.mayPresent && this.state.isPlay &&
        !this.opening && !this.replacing && this.retry === undefined) {
      this.refill = 'requested';
      this.continuation = undefined;
      this.state.drained();
      this.play();
    } else if (!this.refill && this.state.draining && !this.state.onHold && !this.processing && !this.ready.length && !this.waiting.length) {
      const resume = this.continuation;
      this.continuation = undefined;
      this.state.drained();
      if (resume) {
        const displayed = this.state.status.displayed;
        const at = resume.sparse && displayed ? Math.max(resume.at, displayed.ptsUs + 1) : resume.at;
        if (resume.sparse && displayed) this.sparseAnchor = { pts: displayed.ptsUs, local: this.lastDraw || now };
        // The play goes on for the ask it continues.
        const ask = resume.ask;
        if (at < this.range.end_us) this.run(() => this.state.answer(ask, () => this.state.play(resume.rate, at)), at);
      }
    }
    this.topUp(now);
    this.playSound(now);
    this.frame = requestAnimationFrame(this.render);
  };
}
