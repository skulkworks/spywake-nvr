import type { Direction, Info, Profile, Range, StreamHealth } from './api';
import type { PictureView, TilePlace } from './decoder';
import type { LiveMeasurement, LiveStats, LiveTarget } from './live-engine';
import type { BoxFocus, BoxProbe, HitAnswer, HitGeometry } from './box-paint';
import type { TextSettings } from './text-overlay-format';
import type { TextInsets } from './text-overlays';
import type { BoxSettings } from './box-settings';
import type { EventRegion } from './event-regions';
import type { LaneCensus } from './media';
import type { PlaybackStatus } from './playback';
import type { HeldPicture, Snapshot, SnapshotPart } from './snapshot';
import type { SoundFault } from './sound-feed';
import type { DeviceSize } from './stream-choice';

export type WorkerRequest =
  /** `connections`: the number of live connections, when one is set for a comparison (`CONNECTIONS_KEY`). */
  | { type: 'init'; origin: string; connections?: number }
  | { type: 'visibility'; visible: boolean }
  /** The tracks the mirror shows not moving, as track ID and `stationary_since_us`: the whole set, sent when it changes. */
  | { type: 'still'; tracks: [string, number | null][] }
  /** A recording may be asked for soon: the socket for it is opened, or kept, ready. */
  | { type: 'warm' }
  /** The owner's box settings: on or off, the classes, the live hold, and how boxes look (things not moving, labels, tiles). */
  | { type: 'boxes'; settings: BoxSettings }
  | { type: 'camera-text'; settings: TextSettings }
  | { type: 'text-insets'; id: number; insets: TextInsets }
  /**
   * Test build only: codecs the worker treats as unplayable, a share (0 to 1) of pictures every live view counts as
   * late, and streams whose key pictures fail in the decoder, for the browser specs of the camera view's notes.
   */
  | { type: 'test'; refuse?: string[]; late?: number; failKeys?: Profile[] }
  | { type: 'live'; id: number; info: Info; targets: LiveTarget[]; started: number }
  | { type: 'archive'; id: number; info: Info; camera: string; profile: Profile; range: Range;
      canvas: OffscreenCanvas; fps?: number; coverage?: readonly Range[]; follow?: boolean; scrubCard?: boolean; tile?: boolean; place?: TilePlace }
  /** `last`: answered with `last-picture`, whatever the view held. */
  | { type: 'close'; id: number; keep?: boolean; last?: boolean }
  | { type: 'measure'; id: number; request: number }
  | { type: 'resize'; id: number; index: number; size: DeviceSize }
  | { type: 'profile'; id: number; index: number; profile?: Profile }
  | { type: 'retry'; id: number; index: number }
  /** Asks target `index` for its main stream again after a step down for late pictures (the note's "Try 4K again"). */
  | { type: 'try-main'; id: number; index: number }
  | { type: 'health'; id: number; index: number; health?: Record<Profile, StreamHealth> }
  | { type: 'activity'; id: number; index: number; active: boolean }
  | { type: 'play'; id: number; rate?: number; at?: number; sequence?: number }
  | { type: 'pause' | 'hold'; id: number }
  /** Play stops before the first picture at or after `at` (a clip's end), or nowhere for null. */
  | { type: 'stop-at'; id: number; at: number | null }
  | { type: 'step'; id: number; direction: Direction }
  | { type: 'seek'; id: number; at: number; rate?: number }
  | { type: 'scrub'; id: number; at: number }
  /** A snapshot of the picture on screen (target `index` of a live view; a recorded lane has one), or `part` of it, its boxes on it when `boxes`. */
  | { type: 'snapshot'; id: number; request: number; index: number; boxes?: boolean; text?: boolean; part?: SnapshotPart | null }
  /** The picture target `index` of a live view was paused on, and `part` of it as a file, `most` pixels a side at most. */
  | { type: 'held'; id: number; request: number; index: number; part: PictureView | null; most: number }
  /** That picture is no longer shown. */
  | { type: 'let-go'; id: number; index: number }
  /** The view's boxes are away for as long as its picture is compared with an enhanced one. A snapshot still has them when asked. */
  | { type: 'hide-boxes'; id: number; hidden: boolean }
  /**
   * What a grid tile's canvas holds, all of it in one message, applied before anything more is drawn; `framing` while a
   * live tile's picture is dragged to frame it. `serial` counts a recorded tile's, for its status to say which was drawn.
   */
  | { type: 'place'; id: number; index: number; place: TilePlace; framing?: boolean; serial?: number }
  /** A recorded view's picture is no longer shown (the scrub card after its drag): its frame is let go. */
  | { type: 'put-away'; id: number }
  /** For tests: the boxes last drawn on a view's canvas (`probeBoxes`). */
  | { type: 'probe'; id: number; index: number; request: number }
  /**
   * A press on a view's canvas at `x`, `y` (fractions of it), made at `at` (`sharedNow`'s clock): what it is on in the
   * drawing on the canvas then (`BoxPainter.hit`).
   */
  | { type: 'hit'; id: number; index: number; request: number; x: number; y: number; touch: boolean; against: HitGeometry | null; at: number | null }
  /** The box under the pointer, or none: drawn at once on the picture on screen with its fill and full label. */
  | { type: 'focus'; id: number; index: number; focus: BoxFocus | null }
  /** The events player's event by its tracks' IDs, or null: other tracks drawn faint and unlabelled. */
  | { type: 'event-tracks'; id: number; index: number; tracks: string[] | null }
  /** Active camera's `left_object` and `object_removed` event regions to draw over video pictures. */
  | { type: 'event-regions'; id: number; index: number; regions: EventRegion[] }
  /** Hear target `index` of a live view, or a recorded lane: its decoded sound goes to `port` (the audio worklet's), with times that count from `baseUs`. Null: no more. */
  | { type: 'sound'; id: number; index: number; port: MessagePort | null; baseUs: number };

/**
 * The channel on which the windows of one browser say they have let a media slot go (too many windows), each
 * notice `{ type: 'freed', principal }` naming the credential it was admitted with.
 */
export const SLOT_CHANNEL = 'sw-media-slots';
/** A notice on `SLOT_CHANNEL`: a window of credential `principal` let its slot go. */
export type SlotNotice = { readonly type: 'freed'; readonly principal: string };

/** What the media worker holds open: the lanes the server accepted and has not closed, and video decoders alive. */
export type MediaCensus = { lanes: LaneCensus[]; decoders: number };

/** Where one view stands, every 100 ms. */
export type ViewReport =
  | { type: 'live'; id: number; stats: LiveStats[] }
  | { type: 'archive'; id: number; status: PlaybackStatus };

/**
 * The last picture a live view drew, reduced and without its boxes: the part `view` of the camera's picture (null: all of
 * it), taken at `atMs` (this device's clock).
 */
export type LastPicture = { readonly bitmap: ImageBitmap; readonly view: PictureView | null; readonly atMs: number };

export type WorkerReply =
  | { type: 'signed-out' }
  | { type: 'census'; census: MediaCensus }
  /**
   * Whether a media socket is open, sent when that changes, with the credential its window was
   * admitted with once known (null before), for the notice the page gives when it closes.
   */
  | { type: 'media-link'; open: boolean; principal: string | null }
  /** Whether this window waits for a media slot: its credential already streams in as many windows as it may. */
  | { type: 'slots'; waiting: boolean }
  | { type: 'error'; id: number; detail: string }
  /** Every open view's report, in one message: a page of many tiles wakes once for all of them. */
  | { type: 'views'; reports: ViewReport[] }
  | { type: 'measurement'; id: number; request: number; value: LiveMeasurement }
  | { type: 'snapshot'; id: number; request: number; value: Snapshot | null }
  | { type: 'held'; id: number; request: number; value: HeldPicture | null }
  | { type: 'probe'; id: number; request: number; value: BoxProbe | null }
  | { type: 'hit'; id: number; request: number; value: HitAnswer }
  | { type: 'last-picture'; id: number; picture: LastPicture | null }
  /** Target `index` can't be heard: the server refused (`code`), or this browser can't play what comes. */
  | { type: 'sound-fault'; id: number; index: number; fault: SoundFault | { code: string } };
