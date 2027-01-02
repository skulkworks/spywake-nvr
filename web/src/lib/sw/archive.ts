import type { Direction, Info, Profile, Range } from './api';
import type { Control } from './control';
import type { TextInsets } from './text-overlays';
import { samePlace, type TilePlace } from './decoder';
import { HIT_UNANSWERED, type BoxFocus, type BoxProbe, type HitAnswer } from './box-paint';
import type { EventRegion } from './event-regions';
import { Asks } from './asks';
import { HIT_WAIT_MS, TEST_WAIT_MS } from './live';
import { sameFields } from './same';
import { displayedSize, hitGeometry, observeDisplayedSize, offscreen, pageMedia } from './media-proxy';
import type { PlaybackStatus } from './playback';
import type { Ear, Heard } from './hearing';
import { PAINT_LOG } from './paint-log';
import { SNAPSHOT_ANSWER_MS, type Snapshot, type SnapshotPart } from './snapshot';
import { testShared } from '../../test-hooks';

export type ArchiveOptions = {
  /** The binding reaching the end of `range` follows recording (`follow: true`). */
  follow?: boolean;
  scrubCard?: boolean;
  /** What the canvas of a grid tile or an open camera holds from the start, each change coming as one message (`place`). */
  place?: TilePlace;
  /** A grid tile's lane: its boxes follow the owner's choice for the grid, and its edges mark what the crop leaves out. */
  tile?: boolean;
};

/** The page side transfers the archive canvas and relays transport controls. */
export class ArchiveClient implements Heard {
  private readonly port: ReturnType<typeof pageMedia>;
  private readonly id: number;
  private readonly stopSizing: () => void;
  private readonly listeners = new Set<(status: PlaybackStatus) => void>();
  private readonly snapshots = new Asks<Snapshot | null>(null, SNAPSHOT_ANSWER_MS);
  private readonly probes = new Asks<BoxProbe | null>(null, TEST_WAIT_MS);
  private readonly hits = new Asks<HitAnswer>(HIT_UNANSWERED, HIT_WAIT_MS);
  private closed = false;
  private ear: Ear | null = null;
  /** What the worker was last told: unchanged, it is not told again (each time it draws the picture again). */
  private textInsets?: TextInsets;
  private placed = 0;
  /** What the lane was last told its canvas holds: a press is made against it (`hit`). */
  private lastPlace?: TilePlace;
  private readonly canvas: HTMLCanvasElement;
  private latest: PlaybackStatus = {
    phase: 'opening', displayed: null, target: null, gap: null, gaps: [],
    error: '', rateQuarters: 4, achieved: 0, decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null,
    positioned: 0, afterPause: null,
  };

  constructor(client: Control, info: Info, camera: string, readonly profile: Profile, readonly range: Range,
    canvas: HTMLCanvasElement, fps?: number, coverage?: readonly Range[], onSignedOut?: () => void,
    options: ArchiveOptions = {}) {
    this.port = pageMedia(client.origin);
    this.canvas = canvas;
    const output = offscreen(canvas, options.place?.size ?? displayedSize(canvas));
    this.lastPlace = options.place;
    this.id = this.port.register((reply) => {
      if (reply.type === 'snapshot') { this.snapshots.answer(reply.request, reply.value); return; }
      if (__SW_TEST_HOOKS__ && reply.type === 'probe') { this.probes.answer(reply.request, reply.value); return; }
      if (reply.type === 'sound-fault') { this.ear?.fault(reply.fault); return; }
      if (reply.type === 'hit') { this.hits.answer(reply.request, reply.value); return; }
      if (reply.type === 'archive') {
        this.latest = reply.status;
        // For the specs, every paint of a recorded picture, kept across lanes and screens until a spec takes them.
        if (__SW_TEST_HOOKS__ && (reply.status.paints?.length || reply.status.paintsDropped)) {
          PAINT_LOG.keep(testShared('swRecordedPaints', PAINT_LOG.kept), reply.status.paints ?? [], reply.status.paintsDropped ?? 0);
        }
      }
      else if (reply.type === 'error') this.latest = { ...this.latest, phase: 'closed', error: reply.detail };
      else return;
      for (const listener of this.listeners) listener(this.latest);
    }, onSignedOut);
    this.port.send({ type: 'archive', id: this.id, info, camera, profile, range: { ...range }, canvas: output, fps,
      coverage: coverage?.map((entry) => ({ ...entry })), follow: options.follow, scrubCard: options.scrubCard, tile: options.tile, place: options.place }, [output]);
    this.stopSizing = options.place ? () => {} : observeDisplayedSize([canvas], (index, size) => this.port.send({ type: 'resize', id: this.id, index, size }));
  }

  get status() { return this.latest; }
  /** Calls `listener` with each status the media worker reports (every 100 ms while open). Returns what stops it. */
  onStatus(listener: (status: PlaybackStatus) => void) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }
  play(rate?: number, at?: number, sequence?: number) { this.port.send({ type: 'play', id: this.id, rate, at, sequence }); }
  pause() { this.port.send({ type: 'pause', id: this.id }); }
  shortPause() { this.port.send({ type: 'hold', id: this.id }); }
  /** Play stops, paused, on the last picture before `at`; null: it plays on. `status.stopped` says it did. */
  stopAt(at: number | null) { this.port.send({ type: 'stop-at', id: this.id, at }); }
  step(direction: Direction) { this.port.send({ type: 'step', id: this.id, direction }); }
  /** `rate`: `play` at it follows as soon as the picture is there. */
  seek(at: number, rate?: number) { this.port.send({ type: 'seek', id: this.id, at, rate }); }
  scrub(at: number) { this.port.send({ type: 'scrub', id: this.id, at }); }
  /** Its sound goes to `ear` while it plays at 1×, without being asked again; null: no more. */
  listen(ear: Ear | null) {
    if (this.closed || ear === this.ear) return;
    this.ear = ear;
    const port = ear?.port() ?? null;
    this.port.send({ type: 'sound', id: this.id, index: 0, port, baseUs: ear?.baseUs ?? 0 }, port ? [port] : []);
  }
  setTextInsets(insets: TextInsets) {
    if (sameFields(this.textInsets, insets)) return;
    this.textInsets = { ...insets };
    this.port.send({ type: 'text-insets', id: this.id, insets });
  }

  hideBoxes(hidden: boolean) { if (!this.closed) this.port.send({ type: 'hide-boxes', id: this.id, hidden }); }

  /** A snapshot of the picture on screen at the stream's full size, its boxes on it when `boxes`, or null. */
  snapshot(boxes = false, text = false, part?: SnapshotPart | null): Promise<Snapshot | null> {
    if (this.closed) return Promise.resolve(null);
    return this.snapshots.ask((request) => this.port.send({ type: 'snapshot', id: this.id, request, index: 0, boxes, text, part }));
  }
  /**
   * What the canvas holds, in one message, or none where it is what the lane was last told. Returns its number: once a status says `placed` with it, the picture
   * on the canvas is drawn for it.
   */
  place(place: TilePlace): number {
    if (this.closed || (this.lastPlace && samePlace(this.lastPlace, place))) return this.placed;
    this.lastPlace = place;
    this.port.send({ type: 'place', id: this.id, index: 0, place, serial: ++this.placed });
    return this.placed;
  }
  /** The picture on the canvas is no longer shown and will not be drawn again: the media worker lets its frame go. */
  putAway() {
    if (!this.closed) this.port.send({ type: 'put-away', id: this.id });
  }
  /**
   * What a press at `x`, `y` (fractions of the canvas), made at `at` (`sharedNow`'s clock; null: now), is on in the
   * drawing on the canvas then; `touch` for a finger's wider padding. Unanswered when the lane is closed or closes, or
   * no answer comes within `HIT_WAIT_MS`.
   */
  hit(x: number, y: number, touch: boolean, at: number | null = null): Promise<HitAnswer> {
    if (this.closed) return Promise.resolve(HIT_UNANSWERED);
    const against = hitGeometry(this.canvas, this.lastPlace?.view);
    return this.hits.ask((request) => this.port.send({ type: 'hit', id: this.id, index: 0, request, x, y, touch, against, at }));
  }
  /** The box under the pointer, or none: drawn at once with its fill and full label. */
  setFocus(focus: BoxFocus | null) {
    if (!this.closed) this.port.send({ type: 'focus', id: this.id, index: 0, focus: focus && { ...focus } });
  }
  /** The events player's event, by its tracks' IDs, or null: other tracks drawn faint and unlabelled. */
  setEventTracks(tracks: readonly string[] | null) {
    if (!this.closed) this.port.send({ type: 'event-tracks', id: this.id, index: 0, tracks: tracks && [...tracks] });
  }
  /** `left_object` and `object_removed` event regions to draw over matching pictures. */
  setEventRegions(regions: readonly EventRegion[]) {
    if (!this.closed) this.port.send({ type: 'event-regions', id: this.id, index: 0, regions: regions.map((entry) => ({ ...entry, region: { ...entry.region } })) });
  }
  /** For tests: the boxes last drawn on the canvas, their places and whether their ink is there. */
  probe() {
    if (!__SW_TEST_HOOKS__) return Promise.resolve(null);
    return this.probes.ask((request) => this.port.send({ type: 'probe', id: this.id, index: 0, request }));
  }
  /** `keep`: the still picture on the canvas stays on screen after the lane. */
  close(keep = false) {
    this.closed = true;
    this.ear = null;
    for (const asks of [this.snapshots, this.probes, this.hits]) asks.clear();
    this.listeners.clear();
    this.stopSizing();
    this.port.close(this.id, keep);
  }
}
