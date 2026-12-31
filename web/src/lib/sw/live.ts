import type { Info, Profile, StreamHealth } from './api';
import type { TextInsets } from './text-overlays';
import { samePlace, type TilePlace } from './decoder';
import { HIT_UNANSWERED, type BoxFocus, type BoxProbe, type HitAnswer } from './box-paint';
import type { EventRegion } from './event-regions';
import type { Control } from './control';
import type { LiveMeasurement, LivePhase, LiveStats, LiveTarget as WorkerTarget, UnplayableStream } from './live-engine';
import { Asks } from './asks';
import { displayedSize, hitGeometry, observeDisplayedSize, offscreen, pageMedia } from './media-proxy';
import type { LastPicture } from './media-protocol';
import type { SoundFault } from './sound-feed';
import type { PictureView } from './decoder';
import { SNAPSHOT_ANSWER_MS, type HeldPicture, type Snapshot, type SnapshotPart } from './snapshot';
import type { DeviceSize } from './stream-choice';

export type { LivePhase, LiveStats };

/** How long a press waits for the media worker to say which box it is on before it is taken as on none. */
export const HIT_WAIT_MS = 250;
/** How long the page waits for the picture a view was paused on. */
export const HELD_WAIT_MS = 1_000;
/** How long a spec's question waits. */
export const TEST_WAIT_MS = 3_000;
export type LiveTarget = Omit<WorkerTarget, 'canvas'> & { canvas: HTMLCanvasElement };
/**
 * A change in one target's view that the page acts on, told once as it happens rather than read from the stats
 * every report: its first picture, and neither of its streams playable in this browser (`streams`, or null once one
 * is again), which comes with no picture to read stats after.
 */
export type LiveChange =
  | { readonly kind: 'first-picture'; readonly index: number }
  | { readonly kind: 'unplayable'; readonly index: number; readonly streams: readonly UnplayableStream[] | null };

/** The page side transfers canvases and passes view commands to the media worker. */
export class LiveClient {
  private readonly port: ReturnType<typeof pageMedia>;
  private readonly id: number;
  private readonly stopSizing: () => void;
  private current: LiveStats[] = [];
  private readonly pictured = new Set<number>();
  /** Each target's streams that cannot be played, while neither can, with the words compared for a change. */
  private readonly unplayable = new Map<number, { key: string; streams: readonly UnplayableStream[] }>();
  private readonly listeners = new Set<(change: LiveChange) => void>();
  private closed = false;
  private readonly measures = new Asks<LiveMeasurement | null>(null, TEST_WAIT_MS);
  private readonly snapshots = new Asks<Snapshot | null>(null, SNAPSHOT_ANSWER_MS);
  private readonly helds = new Asks<HeldPicture | null>(null, HELD_WAIT_MS);
  private readonly probes = new Asks<BoxProbe | null>(null, TEST_WAIT_MS);
  private readonly hits = new Asks<HitAnswer>(HIT_UNANSWERED, HIT_WAIT_MS);
  private readonly canvases: HTMLCanvasElement[];
  private soundFault: ((fault: SoundFault | { code: string }) => void) | null = null;
  /** What each target was last told its canvas holds: unchanged, it is not told again, and a press is made against it (`hit`). */
  private readonly places: ({ place: TilePlace; framing: boolean } | undefined)[];

  constructor(client: Control, info: Info, targets: LiveTarget[],
    started = performance.now(), error: (detail: string) => void = () => {}, onSignedOut?: () => void) {
    this.port = pageMedia(client.origin);
    this.canvases = targets.map(({ canvas }) => canvas);
    this.places = targets.map(({ place }) => place && { place, framing: false });
    const views = targets.map(({ canvas, ...target }) => {
      const display = target.place?.size ?? target.display ?? displayedSize(canvas);
      return { ...target, display, canvas: offscreen(canvas, display) };
    });
    this.id = this.port.register((reply) => {
      if (reply.type === 'live') this.received(reply.stats);
      if (__SW_TEST_HOOKS__ && reply.type === 'measurement') this.measures.answer(reply.request, reply.value);
      if (reply.type === 'snapshot') this.snapshots.answer(reply.request, reply.value);
      if (reply.type === 'held') this.helds.answer(reply.request, reply.value);
      if (__SW_TEST_HOOKS__ && reply.type === 'probe') this.probes.answer(reply.request, reply.value);
      if (reply.type === 'hit') this.hits.answer(reply.request, reply.value);
      if (reply.type === 'sound-fault') this.soundFault?.(reply.fault);
      if (reply.type === 'error') error(reply.detail);
    }, onSignedOut);
    this.port.send({ type: 'live', id: this.id, info, targets: views, started: performance.timeOrigin + started },
      views.map((view) => view.canvas));
    // A grid tile and an open camera say their own size with what they hold (`place`): measuring its canvas too would tell the two apart.
    const measured = targets.flatMap((target, index) => (target.place ? [] : [index]));
    this.stopSizing = measured.length
      ? observeDisplayedSize(measured.map((index) => targets[index].canvas), (at, size) => this.resize(measured[at], size)) : () => {};
  }

  stats() { return this.current; }
  /**
   * Calls `listener` with each change from now on, and at once with each one already past (a first picture drawn
   * before it listened). Returns what stops it.
   */
  onChange(listener: (change: LiveChange) => void) {
    this.listeners.add(listener);
    for (const index of this.pictured) listener({ kind: 'first-picture', index });
    for (const [index, { streams }] of this.unplayable) listener({ kind: 'unplayable', index, streams });
    return () => { this.listeners.delete(listener); };
  }
  measure() {
    if (!__SW_TEST_HOOKS__) return Promise.resolve(null);
    return this.measures.ask((request) => this.port.send({ type: 'measure', id: this.id, request }));
  }
  setTextInsets(insets: TextInsets) { this.port.send({ type: 'text-insets', id: this.id, insets }); }

  /** A snapshot of target `index`'s picture at the stream's full size (the next one painted), its boxes on it when `boxes`, or null. */
  snapshot(index: number, boxes = false, text = false, part?: SnapshotPart | null): Promise<Snapshot | null> {
    if (this.closed) return Promise.resolve(null);
    return this.snapshots.ask((request) => this.port.send({ type: 'snapshot', id: this.id, request, index, boxes, text, part }));
  }
  /** The picture target `index` was paused on, and `part` of it as a file, `most` pixels a side at most; null when there is none. */
  held(index: number, part: PictureView | null, most: number): Promise<HeldPicture | null> {
    if (this.closed) return Promise.resolve(null);
    return this.helds.ask((request) => this.port.send({ type: 'held', id: this.id, request, index, part: part && { ...part }, most }),
      // Cutting it out and making a file of it takes a slow device as long as a snapshot does.
      part ? SNAPSHOT_ANSWER_MS : undefined);
  }
  /** That picture is no longer shown: its pixels go. */
  letGo(index: number) { if (!this.closed) this.port.send({ type: 'let-go', id: this.id, index }); }
  hideBoxes(hidden: boolean) { if (!this.closed) this.port.send({ type: 'hide-boxes', id: this.id, hidden }); }
  /** What target `index`'s canvas holds, in one message, and whether a tile's picture is being dragged to frame it. */
  place(index: number, place: TilePlace, framing = false) {
    const last = this.places[index];
    if (last && last.framing === framing && samePlace(last.place, place)) return;
    this.places[index] = { place, framing };
    if (!this.closed) this.port.send({ type: 'place', id: this.id, index, place, framing });
  }
  /** For tests: the boxes last drawn on target `index`'s canvas, their places and whether their ink is there. */
  probe(index: number) {
    if (!__SW_TEST_HOOKS__) return Promise.resolve(null);
    return this.probes.ask((request) => this.port.send({ type: 'probe', id: this.id, index, request }));
  }
  /**
   * What a press at `x`, `y` (fractions of target `index`'s canvas), made at `at` (`sharedNow`'s clock; null: now), is
   * on in the drawing on the canvas then; `touch` for a finger's wider padding. Unanswered when the view is closed or
   * closes, or no answer comes within `HIT_WAIT_MS`.
   */
  hit(index: number, x: number, y: number, touch: boolean, at: number | null = null): Promise<HitAnswer> {
    if (this.closed) return Promise.resolve(HIT_UNANSWERED);
    const against = hitGeometry(this.canvases[index], this.places[index]?.place.view);
    return this.hits.ask((request) => this.port.send({ type: 'hit', id: this.id, index, request, x, y, touch, against, at }));
  }
  /** The box under the pointer on target `index`, or none: drawn at once with its fill and full label. */
  setFocus(index: number, focus: BoxFocus | null) {
    if (!this.closed) this.port.send({ type: 'focus', id: this.id, index, focus: focus && { ...focus } });
  }
  /** The events player's event on target `index`, by its tracks' IDs, or null: other tracks drawn faint and unlabelled. */
  setEventTracks(index: number, tracks: readonly string[] | null) {
    if (!this.closed) this.port.send({ type: 'event-tracks', id: this.id, index, tracks: tracks && [...tracks] });
  }
  /** `left_object` and `object_removed` event regions on target `index`. */
  setEventRegions(index: number, regions: readonly EventRegion[]) {
    if (!this.closed) this.port.send({ type: 'event-regions', id: this.id, index, regions: regions.map((entry) => ({ ...entry, region: { ...entry.region } })) });
  }
  /**
   * Target `index`'s sound, decoded, goes to `port` from now on, its times counting from `baseUs` (`Hearing`); null ends
   * it. One target of the page at a time. `fault` says when it can't be heard; the picture goes on whatever happens.
   */
  hear(index: number, port: MessagePort, baseUs: number, fault: (fault: SoundFault | { code: string }) => void) {
    this.soundFault = fault;
    if (!this.closed) this.port.send({ type: 'sound', id: this.id, index, port, baseUs }, [port]);
  }
  unhear(index: number) {
    this.soundFault = null;
    if (!this.closed) this.port.send({ type: 'sound', id: this.id, index, port: null, baseUs: 0 });
  }
  get pageWorkMs() { return this.port.pageWorkMs; }
  resize(index: number, size: DeviceSize) { this.port.send({ type: 'resize', id: this.id, index, size }); }
  select(index: number, profile?: Profile) { this.port.send({ type: 'profile', id: this.id, index, profile }); }
  /**
   * Asks target `index`'s view to start over now, for a Retry control: whatever holds it back is cleared and the
   * stream is chosen again by the usual rule. Safe at any time and any number of times: on a healthy view the choice
   * comes out the same and nothing more is asked of the server; a paused view asks for nothing until it resumes; after
   * `close` it does nothing. Its stats then say where it stands (`phase`, `heldBy`, `retryAtMs`).
   */
  retry(index: number) { if (!this.closed) this.port.send({ type: 'retry', id: this.id, index }); }
  /**
   * Asks target `index` for its main stream again after it stepped down to sub for late pictures: the late-picture
   * count starts over, and the view steps down again only if main falls behind again. Its stats' `note` clears.
   */
  tryMain(index: number) { if (!this.closed) this.port.send({ type: 'try-main', id: this.id, index }); }
  updateHealth(index: number, health?: Record<Profile, StreamHealth>) { this.port.send({ type: 'health', id: this.id, index, health }); }
  pause(index: number) { this.port.send({ type: 'activity', id: this.id, index, active: false }); }
  resume(index: number) { this.port.send({ type: 'activity', id: this.id, index, active: true }); }
  /** `last`: given the last picture target 0 drew (`PageMedia.close`). */
  close(last?: (picture: LastPicture | null) => void) {
    this.closed = true;
    this.soundFault = null;
    this.listeners.clear();
    for (const asks of [this.measures, this.snapshots, this.helds, this.probes, this.hits]) asks.clear();
    this.stopSizing();
    this.port.close(this.id, false, last);
  }

  private received(stats: LiveStats[]) {
    this.current = stats;
    stats.forEach((target, index) => {
      const streams = target.note?.kind === 'unplayable' ? target.note.streams : null;
      const key = streams ? JSON.stringify(streams) : '';
      if (key !== (this.unplayable.get(index)?.key ?? '')) {
        if (streams) this.unplayable.set(index, { key, streams });
        else this.unplayable.delete(index);
        for (const listener of this.listeners) listener({ kind: 'unplayable', index, streams });
      }
      if (target.firstMs === null || this.pictured.has(index)) return;
      this.pictured.add(index);
      for (const listener of this.listeners) listener({ kind: 'first-picture', index });
    });
  }
}
