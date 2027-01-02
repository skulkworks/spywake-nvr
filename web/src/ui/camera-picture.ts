// The camera screen's one live view, as plain TypeScript, so it is tested without a browser. It is made the way the
// grid makes a tile's (`grid-pictures.ts`): one view on the page's one media worker and media session, opened on a
// canvas once health for this sign-in has arrived, told of health changes, paused while the tab is hidden. Unlike a
// tile, the screen says whether pictures are still arriving and which stream is on screen, so once the first
// picture is drawn it reads the view's counters once a second while the tab shows (the worker reports every
// 100 ms; nothing here runs per picture, and nothing runs before the first picture or while hidden).
import { samePlace, type PictureView, type TilePlace } from '../lib/sw/decoder';
import type { LiveStats } from '../lib/sw/live';
import type { StreamNote, UnplayableStream } from '../lib/sw/live-engine';
import type { ChipNote } from './stream-note';
import type { Profile } from '../lib/sw/api';
import { HIT_UNANSWERED, type BoxFocus, type BoxProbe, type HitAnswer } from '../lib/sw/box-paint';
import { sameEventRegions, type EventRegion } from '../lib/sw/event-regions';
import type { TextInsets } from '../lib/sw/text-overlays';
import type { Ear, Heard } from '../lib/sw/hearing';
import type { HeldPicture, Snapshot, SnapshotPart } from '../lib/sw/snapshot';
import { HOLD_CAP_US } from '../lib/sw/live-hold';
import { streamLabel } from './camera-screen';
import { noteHold } from './measured-hold';
import { sameFields } from '../lib/sw/same';
import { realClock, type Clock, type PictureClient, type StreamsHealth } from './grid-pictures';

/** How often the view's counters are read once it has a picture. */
export const READ_EVERY_MS = 1_000;
/** Pictures count as stopped after this long without a new one drawn. */
export const STOPPED_AFTER_MS = 3_000;

/** What the screen draws from the view; it changes only when one of these does, never per picture. */
export type PictureReport = {
  readonly pictured: boolean;
  readonly arriving: boolean;
  /** "4K", "HD" or "SD" for the picture on screen, from its size as the view reports it; null before the first. */
  readonly stream: '4K' | 'HD' | 'SD' | null;
  /** The size of the picture on screen, or null before the first. */
  readonly size: { readonly width: number; readonly height: number } | null;
  /** The stream the picture on screen is from, or null before the first. */
  readonly profile: Profile | null;
  /**
   * The hold the view's boxes need (one detector period plus the analysis delay, µs; 0 without analysis), the most the
   * view can hold now (0.4 s, or what its queue carries), and how far behind its boxes are (µs), or null when they are
   * not. Read once a second like the rest.
   */
  readonly boxesNeedUs: number;
  readonly boxesCapUs: number;
  readonly boxesBehindUs: number | null;
  /** `boxesNeedUs` was measured from arrivals, not only Timing's estimate. */
  readonly boxesMeasured: boolean;
  /** What the pictures need held to play evenly on a slow connection (µs), or null while live isn't held for that. */
  readonly lineNeedUs: number | null;
  /**
   * Why the view shows the stream on screen when it is not the one it would choose: stepped down to sub, Slow,
   * or a stream this browser cannot play; null otherwise. The same object while it holds.
   */
  readonly note: ChipNote | null;
  /**
   * Neither of the camera's streams can be played in this browser (its codec refused by the browser, or its decoder
   * failing on the first key, or turned off), told before any picture: the screen says so in place of waiting for one.
   * Null otherwise.
   */
  readonly unplayable: readonly UnplayableStream[] | null;
};

export type CameraPictureOptions = {
  /** Makes the live view for the camera on its canvas; called once, from `attach`. */
  open(cameraId: string, canvas: HTMLCanvasElement): PictureClient;
  /** Whether the tab shows now. */
  visible: boolean;
  /** Told each time the report changes. */
  changed?: (report: PictureReport) => void;
  /** Told once if the view could not be opened; it is not tried again. Without it, the console is told. */
  failed?: (error: unknown) => void;
  clock?: Clock;
};

/** The view's numbers, for tests and diagnostics. */
export type CameraPictureReadout = {
  readonly cameraId: string;
  readonly started: boolean;
  readonly paused: boolean;
  /** False while the screen shows recorded footage instead (the view is paused then). */
  readonly inUse: boolean;
  readonly pictured: boolean;
  readonly arriving: boolean;
  readonly stream: string | null;
  /** Counter reads pending: 1 while the screen reads the view's counters, 0 otherwise. */
  readonly timers: number;
  readonly stats: LiveStats | null;
};

/** Before the first picture. */
export const NO_PICTURE: PictureReport = { pictured: false, arriving: false, stream: null, size: null, profile: null, boxesNeedUs: 0, boxesCapUs: HOLD_CAP_US, boxesBehindUs: null, boxesMeasured: false, lineNeedUs: null, note: null, unplayable: null };

export class CameraPicture implements Heard {
  private client?: PictureClient;
  private stopListening?: () => void;
  private canvas?: HTMLCanvasElement;
  private health?: StreamsHealth;
  private healthKnown = false;
  private visible: boolean;
  private inUse = true;
  private paused = false;
  private disposed = false;
  private report: PictureReport = NO_PICTURE;
  private lastDrawn = 0;
  private lastAdvance = 0;
  private cancelRead?: () => void;
  private readonly clock: Clock;
  /** What the canvas holds: the crop and zoom, its size, and the whole picture's size its stream is chosen by. */
  private placed?: TilePlace;
  private textInsets?: TextInsets;
  /** The events player's event, by its tracks' IDs. */
  private eventTracks: readonly string[] | null = null;
  /** `left_object` and `object_removed` event regions for this camera. */
  private eventRegions: readonly EventRegion[] = [];
  /** Where its sound goes while it is heard. */
  private ear: Ear | null = null;

  constructor(readonly cameraId: string, private readonly options: CameraPictureOptions) {
    this.clock = options.clock ?? realClock;
    this.visible = options.visible;
  }

  get current(): PictureReport { return this.report; }

  /** When this view last drew a picture (milliseconds since the epoch), or null before the first. */
  lastDrawnAt(): number | null { return this.client?.stats()[0]?.lastDrawnAtMs ?? null; }

  /**
   * The canvas, placed and sized: the view opens on it, now or once it is shown and in use. One opened only to be paused
   * would still take a socket and a picture, in the way of the recording it is not in use for. Returns what to call
   * when the canvas goes, which closes the view. A second canvas replaces the first and its view.
   */
  attach(canvas: HTMLCanvasElement): () => void {
    if (this.disposed) return () => {};
    if (this.canvas === canvas) return () => this.detach(canvas);
    if (this.canvas) this.detach(this.canvas);
    this.canvas = canvas;
    if (this.active) this.open(canvas);
    return () => this.detach(canvas);
  }

  private open(canvas: HTMLCanvasElement) {
    let client: PictureClient;
    try {
      client = this.options.open(this.cameraId, canvas);
    } catch (error) {
      if (this.options.failed) this.options.failed(error);
      else console.error(`The live picture of camera ${this.cameraId} could not start.`, error);
      return;
    }
    this.client = client;
    if (this.healthKnown) client.updateHealth(0, this.health);
    if (this.placed) client.place?.(0, this.placed);
    if (this.textInsets) client.setTextInsets?.(this.textInsets);
    if (this.eventTracks) client.setEventTracks?.(0, this.eventTracks);
    if (this.eventRegions.length) client.setEventRegions?.(0, this.eventRegions);
    if (this.ear) client.hear?.(0, this.ear.port(), this.ear.baseUs, this.ear.fault);
    this.stopListening = client.onChange((change) => {
      if (change.index !== 0 || this.client !== client) return;
      if (change.kind === 'first-picture') this.firstPicture();
      else if (!this.disposed) this.publish({ ...this.report, unplayable: change.streams });
    });
  }

  /**
   * What the canvas holds, all of it in one message: the part of the picture drawn (what Fill leaves in view, and the zoom),
   * the canvas's size, and the whole picture's, which its stream is chosen by. Kept for a canvas
   * attached later; what the view already has is not sent again.
   */
  place(place: TilePlace) {
    if (this.disposed || (this.placed && samePlace(this.placed, place))) return;
    this.placed = place;
    this.client?.place?.(0, place);
  }

  /** What a press at `x`, `y` (fractions of the canvas), made at `at`, is on; unanswered without a view. */
  hit(x: number, y: number, touch: boolean, at: number | null = null): Promise<HitAnswer> {
    if (this.disposed) return Promise.resolve(HIT_UNANSWERED);
    return this.client?.hit?.(0, x, y, touch, at) ?? Promise.resolve(HIT_UNANSWERED);
  }

  /** The events player's event by its tracks' IDs, or null: other tracks faint and unlabelled. Kept for a view opened later. */
  setEventTracks(tracks: readonly string[] | null) {
    if (this.disposed) return;
    this.eventTracks = tracks;
    this.client?.setEventTracks?.(0, tracks);
  }

  /** `left_object` and `object_removed` event regions for this camera. Kept for a view opened later. */
  setEventRegions(regions: readonly EventRegion[]) {
    if (this.disposed || sameEventRegions(this.eventRegions, regions)) return;
    this.eventRegions = regions;
    this.client?.setEventRegions?.(0, regions);
  }

  /** Its sound goes to `ear`, now and from a view opened later; null: no more. */
  listen(ear: Ear | null) {
    if (this.disposed || ear === this.ear) return;
    this.ear = ear;
    if (ear) this.client?.hear?.(0, ear.port(), ear.baseUs, ear.fault);
    else this.client?.unhear?.(0);
  }

  /**
   * Try 4K again: the view asks for its main stream again after a step down for late pictures, and lets go of a
   * stream kept with `keep`.
   */
  tryMain() {
    if (!this.disposed) this.client?.tryMain?.(0);
  }

  /** Keep SD, or Use the sub stream: the view keeps `profile` until told otherwise; undefined for the usual choice. */
  keep(profile: Profile | undefined) {
    if (!this.disposed) this.client?.select?.(0, profile);
  }

  /** The box under the pointer, or none. */
  setFocus(focus: BoxFocus | null) {
    if (!this.disposed) this.client?.setFocus?.(0, focus);
  }

  /** For tests: the boxes last drawn on the canvas and whether their ink is there; null without a view. */
  probe(): Promise<BoxProbe | null> {
    return __SW_TEST_HOOKS__ ? this.client?.probe?.(0) ?? Promise.resolve(null) : Promise.resolve(null);
  }

  /** What the session's health says of the camera's streams; the view weighs it in its choice of stream. */
  setHealth(streams: StreamsHealth | undefined) {
    if (this.disposed || (this.healthKnown && this.health === streams)) return;
    this.health = streams;
    this.healthKnown = true;
    this.client?.updateHealth(0, streams);
  }

  /** The tab showing or hidden: hidden, the view is paused (it receives, decodes and draws nothing). */
  setVisible(visible: boolean) {
    if (this.disposed || visible === this.visible) return;
    const was = this.active;
    this.visible = visible;
    if (this.active !== was) this.activeChanged();
  }

  /**
   * Whether the screen shows this live view: false while it plays recorded footage instead, and the view is paused
   * as when the tab is hidden; true again to show live (the view asks for pictures again at once).
   */
  setInUse(inUse: boolean) {
    if (this.disposed || inUse === this.inUse) return;
    const was = this.active;
    this.inUse = inUse;
    if (this.active !== was) this.activeChanged();
  }

  /** Shown and in use: the view asks for pictures. */
  private get active() { return this.visible && this.inUse; }

  private activeChanged() {
    if (!this.client) {
      if (this.active && this.canvas) this.open(this.canvas);
      return;
    }
    if (!this.active) {
      this.stopReading();
      if (!this.paused) {
        this.paused = true;
        this.client.pause(0);
      }
      return;
    }
    if (this.paused) {
      this.paused = false;
      this.client.resume(0);
    }
    const stats = this.client.stats()[0];
    const waitingForKey = !!stats?.waitingForKey && !stats.heldBy && this.healthSaysLive();
    this.lastDrawn = stats?.drawn ?? this.lastDrawn;
    if ((this.report.arriving || waitingForKey) && this.healthSaysLive()) {
      // Shown again with pictures arriving when hidden, or actively waiting for a keyframe on a live stream: they have
      // a moment to come back before they count as stopped.
      this.lastAdvance = this.clock.now();
      if (this.report.pictured && !this.report.arriving) this.publish(this.reportFrom(stats, true));
    } else if (this.report.pictured) {
      // Stopped before the tab was hidden, or the camera turned off or went offline meanwhile: stopped until a new
      // picture is drawn, however recent the last one was.
      this.lastAdvance = -Infinity;
      this.publish({ ...this.report, arriving: false });
    }
    if (this.report.pictured) this.scheduleRead();
  }

  /** Health, if any has been told, says one of the camera's streams is live. */
  private healthSaysLive(): boolean {
    if (!this.healthKnown) return true;
    return this.health !== undefined && Object.values(this.health).some((stream) => stream.state === 'live');
  }

  readout(): CameraPictureReadout {
    return {
      cameraId: this.cameraId, started: this.client !== undefined, paused: this.paused, inUse: this.inUse, pictured: this.report.pictured,
      arriving: this.report.arriving, stream: this.report.stream, timers: this.cancelRead ? 1 : 0,
      stats: this.client?.stats()[0] ?? null,
    };
  }

  get pageWorkMs() { return this.client?.pageWorkMs ?? 0; }

  setTextInsets(insets: TextInsets) {
    if (sameFields(this.textInsets, insets)) return;
    this.textInsets = insets;
    this.client?.setTextInsets?.(insets);
  }

  /**
   * A snapshot of the live picture at the stream's full size (the next one drawn), or `part` of it, its boxes on it when `boxes`, or
   * null with no view or picture.
   */
  snapshot(boxes = false, text = false, part?: SnapshotPart | null): Promise<Snapshot | null> {
    if (this.disposed || !this.client?.snapshot || !this.report.pictured) return Promise.resolve(null);
    return this.client.snapshot(0, boxes, text, part);
  }

  /**
   * Stops on the picture on screen, whose time and size are given; it stays, drawn from its own pixels at every zoom, until
   * the view is in use again. Null without one, and the view goes on.
   */
  async hold(): Promise<HeldPicture | null> {
    if (this.disposed || !this.active || !this.client?.held || !this.report.pictured) return null;
    this.setInUse(false);
    const held = await this.client.held(0, null, 0);
    if (!held) this.setInUse(true);
    return held;
  }

  /** `part` of the picture it was stopped on, as a file, at most `most` of its pixels a side. */
  cut(part: PictureView, most: number): Promise<HeldPicture | null> {
    if (this.disposed || this.inUse || !this.client?.held) return Promise.resolve(null);
    return this.client.held(0, part, most);
  }

  /** Its boxes go while its picture is compared with an enhanced one. */
  hideBoxes(hidden: boolean) { this.client?.hideBoxes?.(hidden); }

  /** The picture it was stopped on is no longer shown: its pixels go. */
  letGo() {
    if (!this.disposed && !this.inUse) this.client?.letGo?.(0);
  }

  dispose() {
    if (this.disposed) return;
    if (this.canvas) this.detach(this.canvas);
    this.disposed = true;
  }

  private detach(canvas: HTMLCanvasElement) {
    if (this.canvas !== canvas) return;
    this.canvas = undefined;
    this.stopReading();
    this.stopListening?.();
    this.stopListening = undefined;
    this.client?.close();
    this.client = undefined;
    this.paused = false;
    this.publish(NO_PICTURE);
  }

  private firstPicture() {
    if (this.disposed || !this.client || this.report.pictured) return;
    const stats = this.client.stats()[0];
    this.lastDrawn = stats?.drawn ?? 0;
    this.lastAdvance = this.clock.now();
    this.publish(this.reportFrom(stats, true));
    if (this.active) this.scheduleRead();
  }

  private scheduleRead() {
    this.stopReading();
    this.cancelRead = this.clock.after(READ_EVERY_MS, () => {
      this.cancelRead = undefined;
      this.read();
      if (this.active && this.client && !this.disposed) this.scheduleRead();
    });
  }

  private stopReading() {
    this.cancelRead?.();
    this.cancelRead = undefined;
  }

  private read() {
    if (!this.client || this.disposed) return;
    const stats = this.client.stats()[0];
    const drawn = stats?.drawn ?? 0;
    const now = this.clock.now();
    const waitingForKey = !!stats?.waitingForKey && !stats.heldBy && this.healthSaysLive();
    if (drawn > this.lastDrawn || waitingForKey) this.lastAdvance = now;
    this.lastDrawn = drawn;
    this.publish(this.reportFrom(stats, now - this.lastAdvance < STOPPED_AFTER_MS));
  }

  private reportFrom(stats: LiveStats | undefined, arriving: boolean): PictureReport {
    const width = stats?.width ?? 0, height = stats?.height ?? 0;
    const known = width > 0 && height > 0;
    const size = known ? (this.report.size?.width === width && this.report.size.height === height ? this.report.size : { width, height }) : this.report.size;
    return {
      pictured: true, arriving, stream: known ? streamLabel(width, height) : this.report.stream, size,
      profile: stats?.profile ?? this.report.profile, boxesNeedUs: stats?.boxHold?.neededUs ?? 0,
      boxesCapUs: stats?.boxHold?.capUs ?? HOLD_CAP_US, boxesBehindUs: stats?.boxHold?.behindUs ?? null,
      boxesMeasured: stats?.boxHold?.measured ?? false, lineNeedUs: stats?.boxHold?.lineUs ?? null,
      note: sameNote(this.report.note, stats?.note ?? null),
      unplayable: this.report.unplayable,
    };
  }

  private publish(report: PictureReport) {
    if (sameFields(this.report, report)) return;
    this.report = report;
    // Settings → This device says the hold this view uses, by this tab's last measure.
    noteHold(report.boxesNeedUs, report.boxesCapUs, report.boxesMeasured);
    this.options.changed?.(report);
  }
}

/** `next`, or `was` when it says the same: a note that holds keeps its object, so the report changes only when it does. */
function sameNote(was: ChipNote | null, next: StreamNote | null): ChipNote | null {
  if (next?.kind === 'unplayable') return null;
  if (!was || !next || was.kind !== next.kind) return next;
  if (was.kind === 'codec' && next.kind === 'codec') {
    return was.stream === next.stream && was.codec === next.codec && was.width === next.width && was.height === next.height &&
      was.other === next.other && was.otherCodec === next.otherCodec && was.cause === next.cause ? was : next;
  }
  return was.kind !== 'codec' && next.kind !== 'codec' && was.latePercent === next.latePercent ? was : next;
}
