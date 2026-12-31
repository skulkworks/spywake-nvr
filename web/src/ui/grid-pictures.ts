// Which tiles have live pictures, and when they start and pause: plain TypeScript, so it is tested without a browser.
// One live view per tile (`open` makes it), all on the page's one media worker and its one media session. A tile's
// view is made once, the first time the tile is in view, and lives until the tile goes; a tile scrolled out of the
// grid area pauses its view (it decodes nothing) and resumes it when it comes back. Nothing here runs on a timer: tiles
// that come into view together start together, and first pictures are told by each view as they happen.
import type { Ear } from '../lib/sw/hearing';
import type { Profile, StreamHealth } from '../lib/sw/api';
import { samePlace, type PictureView, type TilePlace } from '../lib/sw/decoder';
import type { LiveChange, LiveStats } from '../lib/sw/live';
import type { UnplayableStream } from '../lib/sw/live-engine';
import type { BoxFocus, BoxProbe, HitAnswer } from '../lib/sw/box-paint';
import type { EventRegion } from '../lib/sw/event-regions';
import type { LastPicture } from '../lib/sw/media-protocol';
import type { HeldPicture, Snapshot, SnapshotPart } from '../lib/sw/snapshot';
import type { TextFrame } from '../lib/sw/text-overlay-format';

export type StreamsHealth = Record<Profile, StreamHealth>;

export type Clock = {
  now(): number;
  /** Runs `run` after `ms`; the returned function cancels it. */
  after(ms: number, run: () => void): () => void;
};

export const realClock: Clock = {
  now: () => performance.now(),
  after: (ms, run) => {
    const timer = setTimeout(run, ms);
    return () => clearTimeout(timer);
  },
};

/** What the grid needs of one tile's live view (`LiveClient` with a single target, index 0). */
export type PictureClient = {
  stats(): LiveStats[];
  pause(index: number): void;
  resume(index: number): void;
  updateHealth(index: number, health?: StreamsHealth): void;
  /** Calls `listener` with each change in the view as it happens (its first picture), and with those already past. */
  onChange(listener: (change: LiveChange) => void): () => void;
  /** `last`: given the last picture the view drew. */
  close(last?: (picture: LastPicture | null) => void): void;
  /** A snapshot of target `index`'s picture at the stream's full size, or null (the camera screen's Snapshot). */
  setTextInsets?(insets: import("../lib/sw/text-overlays").TextInsets): void;
  snapshot?(index: number, boxes?: boolean, text?: boolean, part?: SnapshotPart | null): Promise<Snapshot | null>;
  /** The picture view `index` was paused on, and `part` of it as a file; null when none is kept (the camera screen's pause). */
  held?(index: number, part: PictureView | null, most: number): Promise<HeldPicture | null>;
  /** That picture is no longer shown. */
  letGo?(index: number): void;
  hideBoxes?(hidden: boolean): void;
  /** The page's time spent passing messages to and from the media worker, for every view together. */
  readonly pageWorkMs: number;
  /** What view `index`'s canvas holds, all at once, and whether a tile's picture is being dragged to frame it (Arrange). */
  place?(index: number, place: TilePlace, framing?: boolean): void;
  /** For tests: the boxes last drawn on view `index`'s canvas. */
  probe?(index: number): Promise<BoxProbe | null>;
  /** What a press at `x`, `y` (fractions of view `index`'s canvas), made at `at`, is on (the camera screen's boxes). */
  hit?(index: number, x: number, y: number, touch: boolean, at?: number | null): Promise<HitAnswer>;
  /** The box under the pointer on view `index`, or none (the camera screen's boxes). */
  setFocus?(index: number, focus: BoxFocus | null): void;
  /** The events player's event on view `index`, by its tracks' IDs, or null. */
  setEventTracks?(index: number, tracks: readonly string[] | null): void;
  /** `left_object` and `object_removed` event regions on view `index`. */
  setEventRegions?(index: number, regions: readonly EventRegion[]): void;
  /** View `index`'s sound goes to `port`, or no more (the camera screen's speaker). */
  hear?(index: number, port: MessagePort, baseUs: number, fault: Ear['fault']): void;
  unhear?(index: number): void;
  /** View `index` keeps `profile`, or goes back to the usual choice with undefined (the camera screen's notes). */
  select?(index: number, profile?: Profile): void;
  /** View `index` asks for its main stream again after a step down for late pictures (Try 4K again). */
  tryMain?(index: number): void;
};

/**
 * The thresholds the grid's IntersectionObserver reports at. A tile touching the area's edge with no overlap (flush
 * against its bottom edge, or in an area measuring zero) already counts as intersecting, with a ratio of 0; with 0
 * as the only threshold, coming to overlap the area by any amount after that crosses nothing and is never reported.
 * The second threshold, smaller than one pixel of any tile, is crossed by the first pixel of overlap.
 */
export const VIEW_THRESHOLDS: readonly number[] = [0, 1e-6];

/** Whether an observer entry says the tile shows in the grid area: some overlap, not only touching its edge. */
export function inGridArea(entry: { readonly isIntersecting: boolean; readonly intersectionRatio: number }): boolean {
  return entry.isIntersecting && entry.intersectionRatio > 0;
}

/** Reports which tiles are in the grid area (an IntersectionObserver on the area). */
export type ViewWatch = { observe(tile: Element): void; unobserve(tile: Element): void; disconnect(): void };
export type ViewReport = (entries: readonly { target: Element; inView: boolean }[]) => void;

/**
 * Starts the tiles waiting to start, together, in the order drawn: their cameras are asked for in one request
 * (`PurposeSocket`). Held, it starts nothing (a hidden tab).
 */
export class StartQueue {
  private order: readonly string[] = [];
  private readonly waiting = new Set<string>();
  private held = false;
  private pumping = false;

  constructor(private readonly start: (id: string) => void) {}

  /** The order drawn; a waiting tile not in it goes after those that are. */
  setOrder(order: readonly string[]) {
    this.order = order;
  }

  /** Tiles that may start now; several added together start in the order drawn, not the order given. */
  add(...ids: string[]) {
    for (const id of ids) this.waiting.add(id);
    this.pump();
  }

  remove(id: string) {
    this.waiting.delete(id);
  }

  has(id: string) {
    return this.waiting.has(id);
  }

  hold(held: boolean) {
    this.held = held;
    this.pump();
  }

  dispose() {
    this.waiting.clear();
  }

  private next(): string | undefined {
    for (const id of this.order) if (this.waiting.has(id)) return id;
    return this.waiting.values().next().value;
  }

  private pump() {
    if (this.pumping) return;
    this.pumping = true;
    try {
      for (let id = this.next(); id !== undefined && !this.held; id = this.next()) {
        this.waiting.delete(id);
        this.start(id);
      }
    } finally {
      this.pumping = false;
      // Only when a start threw: the tiles still waiting go on.
      if (!this.held && this.waiting.size) this.pump();
    }
  }
}

export type GridPicturesOptions = {
  /**
   * Makes a tile's live view on its canvas: once per tile, the first time it is in view. It starts from the
   * camera's health as it is then; changes after that come through `setHealth`. `place` is what its canvas holds, when
   * the tile has said so already; changes after that go to the view's `place`.
   */
  open(cameraId: string, canvas: HTMLCanvasElement, place?: TilePlace): PictureClient;
  /** Watches which tiles are in the grid area. Without it every tile is in view. */
  watch?: (report: ViewReport) => ViewWatch;
  /** Whether the tab is showing now. */
  visible: boolean;
  /** Told once of a tile whose view could not be opened; it is not tried again. Without it, the console is told. */
  failed?: (cameraId: string, error: unknown) => void;
  /**
   * Called with true once per view, when its first picture has been drawn, and with false when a tile that had one
   * loses its view (the tile goes, or a new canvas takes its place): a new view shows nothing before its own.
   */
  pictured?: (cameraId: string, pictured: boolean) => void;
  /**
   * Called with the streams when neither of a tile's streams can be played in this browser, and with null when one
   * can again or the tile loses its view.
   */
  unplayable?: (cameraId: string, streams: readonly UnplayableStream[] | null) => void;
  /** Given the last picture of a tile whose view closes, a moment after, if it drew one. */
  last?: (cameraId: string, picture: LastPicture) => void;
  clock?: Clock;
};

type Entry = {
  readonly id: string;
  /** This entry's number in its grid: a new canvas or tile for the camera is a new entry and a new view. */
  readonly view: number;
  readonly canvas: HTMLCanvasElement;
  readonly tile: Element;
  client?: PictureClient;
  stopListening?: () => void;
  /** When its view was opened, on the clock given. */
  startedAt: number | null;
  inView: boolean;
  paused: boolean;
  pictured: boolean;
  /** Its view said neither stream can be played here, and has not said otherwise since. */
  unplayable: boolean;
  /** Its view could not be opened: it is not tried again for this canvas. */
  failed: boolean;
  /** The health last given for this camera while its tile is here; it goes with the tile. */
  health?: StreamsHealth;
  healthKnown: boolean;
};

/** One tile's numbers, for tests and diagnostics. */
export type TilePictureReadout = {
  /** Which view these are of: another number is another view, whose counters start again. */
  view: number;
  started: boolean;
  startedAt: number | null;
  paused: boolean;
  inView: boolean;
  pictured: boolean;
  stats: LiveStats | null;
};

/** The live pictures of one grid while someone is signed in. Dispose it when the grid goes or the session ends. */
export class GridPictures {
  private readonly entries = new Map<string, Entry>();
  private readonly byTile = new Map<Element, Entry>();
  /** What each camera's canvas holds, kept apart from its entry: the tile may say it before its canvas is attached. */
  private readonly places = new Map<string, { readonly place: TilePlace; readonly framing: boolean }>();
  private readonly queue: StartQueue;
  private readonly watcher?: ViewWatch;
  private readonly clock: Clock;
  private visible: boolean;
  private disposed = false;
  private views = 0;

  constructor(private readonly options: GridPicturesOptions) {
    this.clock = options.clock ?? realClock;
    this.visible = options.visible;
    this.queue = new StartQueue((id) => this.start(id));
    this.queue.hold(!this.visible);
    this.watcher = options.watch?.((entries) => this.report(entries));
  }

  /**
   * A tile's canvas, placed and ready for its view. Returns what to call when the tile goes. A new canvas or tile for
   * a camera that already has one takes its place: the old view closes, and its own cleanup then does nothing.
   */
  attach(id: string, canvas: HTMLCanvasElement, tile: Element): () => void {
    if (this.disposed) return () => {};
    const existing = this.entries.get(id);
    if (existing && existing.canvas === canvas && existing.tile === tile) return () => this.detach(existing);
    if (existing) this.detach(existing);
    const entry: Entry = { id, view: ++this.views, canvas, tile, startedAt: null, inView: !this.watcher, paused: false, pictured: false, unplayable: false, failed: false, healthKnown: false };
    this.entries.set(id, entry);
    this.byTile.set(tile, entry);
    if (this.watcher) this.watcher.observe(tile);
    else this.queue.add(id);
    return () => this.detach(entry);
  }

  /** The order drawn: tiles start in it. */
  setOrder(ids: readonly string[]) {
    this.queue.setOrder(ids);
  }

  /** What the session's health says of a camera's streams; the view weighs it in its choice of stream. */
  setHealth(id: string, streams: StreamsHealth | undefined) {
    const entry = this.entries.get(id);
    if (this.disposed || !entry || (entry.healthKnown && entry.health === streams)) return;
    entry.health = streams;
    entry.healthKnown = true;
    entry.client?.updateHealth(0, streams);
  }

  /**
   * What a tile's canvas holds (`tilePlace`), and whether its picture is being dragged to frame it: its view takes all of
   * it at once, so no picture is drawn with the part of one size on a canvas of another.
   */
  setPlace(id: string, place: TilePlace, framing = false) {
    if (this.disposed) return;
    const before = this.places.get(id);
    if (before && before.framing === framing && samePlace(before.place, place)) return;
    this.places.set(id, { place, framing });
    this.entries.get(id)?.client?.place?.(0, place, framing);
  }

  /** The tab showing or hidden: hidden, no tile starts (the worker stops drawing by itself). */
  setVisible(visible: boolean) {
    if (this.disposed || visible === this.visible) return;
    this.visible = visible;
    this.queue.hold(!visible);
  }

  /** When the tile of `id` last drew a picture (wall clock), from its view's report; null with no view or none drawn. */
  lastPictureAt(id: string): number | null {
    return this.entries.get(id)?.client?.stats()[0]?.lastDrawnAtMs ?? null;
  }

  /** What a camera's text says of the picture on the tile of `id`: its time and its stream; null before the first. */
  textFrame(id: string): TextFrame | null {
    const stats = this.entries.get(id)?.client?.stats()[0];
    return stats && stats.lastPtsUs !== null
      ? { pts: stats.lastPtsUs, width: stats.width, height: stats.height, stream: stats.profile, fps: stats.sourceFps } : null;
  }

  /** The next picture a tile draws, at its stream's full size; null with no view, or when none comes in time. */
  snapshot(id: string, boxes: boolean, text: boolean): Promise<Snapshot | null> {
    return this.entries.get(id)?.client?.snapshot?.(0, boxes, text) ?? Promise.resolve(null);
  }

  readout(): Record<string, TilePictureReadout> {
    const result: Record<string, TilePictureReadout> = {};
    for (const entry of this.entries.values()) {
      result[entry.id] = {
        view: entry.view, started: entry.client !== undefined, startedAt: entry.startedAt, paused: entry.paused, inView: entry.inView, pictured: entry.pictured,
        stats: entry.client?.stats()[0] ?? null,
      };
    }
    return result;
  }

  /** For tests: the boxes last drawn on a camera's tile canvas and whether their ink is there; null without a view. */
  probe(id: string): Promise<BoxProbe | null> {
    return __SW_TEST_HOOKS__ ? this.entries.get(id)?.client?.probe?.(0) ?? Promise.resolve(null) : Promise.resolve(null);
  }

  /** The page's message time, from any open view; null while no view is open, when it cannot be read. */
  get pageWorkMs(): number | null {
    for (const entry of this.entries.values()) if (entry.client) return entry.client.pageWorkMs;
    return null;
  }

  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    this.queue.dispose();
    this.watcher?.disconnect();
    for (const entry of this.entries.values()) {
      entry.stopListening?.();
      this.close(entry);
    }
    this.entries.clear();
    this.byTile.clear();
  }

  private close({ id, client, pictured }: Entry) {
    const { last } = this.options;
    if (last && pictured) client?.close((picture) => { if (picture) last(id, picture); });
    else client?.close();
  }

  private detach(entry: Entry) {
    if (this.entries.get(entry.id) !== entry) return;
    this.entries.delete(entry.id);
    this.byTile.delete(entry.tile);
    this.queue.remove(entry.id);
    this.watcher?.unobserve(entry.tile);
    entry.stopListening?.();
    this.close(entry);
    entry.client = undefined;
    if (entry.pictured) this.options.pictured?.(entry.id, false);
    if (entry.unplayable) this.options.unplayable?.(entry.id, null);
  }

  private report(changes: readonly { target: Element; inView: boolean }[]) {
    if (this.disposed) return;
    const starting: string[] = [];
    for (const { target, inView } of changes) {
      const entry = this.byTile.get(target);
      if (!entry || entry.inView === inView) continue;
      entry.inView = inView;
      if (inView) {
        if (!entry.client) {
          if (!entry.failed) starting.push(entry.id);
        } else if (entry.paused) {
          entry.paused = false;
          entry.client.resume(0);
        }
      } else if (!entry.client) this.queue.remove(entry.id);
      else if (!entry.paused) {
        entry.paused = true;
        entry.client.pause(0);
      }
    }
    if (starting.length) this.queue.add(...starting);
  }

  private start(id: string) {
    const entry = this.entries.get(id);
    if (!entry || entry.client || entry.failed || this.disposed) return;
    entry.startedAt = this.clock.now();
    let client: PictureClient;
    try {
      client = this.options.open(id, entry.canvas, this.places.get(id)?.place);
    } catch (error) {
      entry.failed = true;
      entry.startedAt = null;
      if (this.options.failed) this.options.failed(id, error);
      else console.error(`The live picture of camera ${id} could not start.`, error);
      return;
    }
    entry.client = client;
    entry.stopListening = client.onChange((change) => {
      if (change.index !== 0) return;
      if (change.kind === 'first-picture') this.firstPicture(entry);
      else if (!this.disposed && this.entries.get(entry.id) === entry) {
        entry.unplayable = change.streams !== null;
        this.options.unplayable?.(entry.id, change.streams);
      }
    });
  }

  private firstPicture(entry: Entry) {
    if (this.disposed || entry.pictured || this.entries.get(entry.id) !== entry) return;
    entry.pictured = true;
    this.options.pictured?.(entry.id, true);
  }
}
