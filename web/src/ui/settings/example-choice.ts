// Which picture Settings → Viewing's example draws: a stored detection snapshot from one of the server's own
// cameras, with the boxes the server stored for that moment, so the painter draws real detections in the chosen style;
// the sample driveway only when there is no suitable one. Plain TypeScript; the reads are passed in.
//
// How it finds one, with the reads the server already offers (no new query):
// 1. `GET /incidents?kinds=object&order=desc&limit=40`: the newest object incidents of every camera the person may play
//    back (the server leaves out the rest), each with its best snapshot.
// 2. Each snapshot once, newest first, from a camera the catalog names; for at most `MOST_LOOKS` of them,
//    `GET /cameras/{id}/tracks` from `LOOK_BACK_US` before the snapshot's moment to just after it: every track of the
//    camera then, not only the incident's, so a car parked beside it is there too, with each sample's still bit where
//    the server has tracks.still_samples (`boxesAt` says which boxes are drawn).
// 3. The newest of the best rank (`rankOf`); the first parked vehicle with something moving ends the looking, since
//    nothing older can beat it.
// 4. Its picture, fetched (never from the browser's cache) and decoded before it is shown; one that fails gives way to
//    the next eligible. Any other failure (no analysis, no grant, a read refused or not answered, every picture
//    unreadable, the time up) gives null: the illustration.
import type { CameraTrack, CameraTracks, CameraTracksQuery, IncidentItem, IncidentPage, IncidentsQuery, SnapshotRef, TrackClass } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import type { DrawnBox } from '../../lib/sw/overlays';
import { thumbWidth } from '../events/thumbs';
import { formatDayLabel, formatTime } from '../timeline/timezone';

/** The most boxes a suitable picture has, so the example stays readable at 480 px. */
export const MOST_BOXES = 6;
/** How many incidents are read. */
const INCIDENTS_READ = 40;
/** How many snapshots' boxes are read at most. */
export const MOST_LOOKS = 8;
/** The camera view's width in CSS px, which the picture asked for covers. */
const CAMERA_VIEW_PX = 480;
/** How far before a snapshot's moment a track's last sample may be. */
export const LOOK_BACK_US = 10_000_000;

/** Samples and confidences are 16-bit fractions on the wire. */
const FRACTION = 65_535;
const TOP_LEVEL = ['unknown', 'person', 'vehicle', 'animal'];
const PERSON = 1;
const VEHICLE = 2;

/** A decoded picture: what a canvas draws, with its size, closed once it is let go. */
export type ExampleImage = CanvasImageSource & { readonly width: number; readonly height: number; close(): void };

export type ExampleSources = {
  /** `GET /incidents`. */
  incidents(query: IncidentsQuery, signal: AbortSignal): Promise<Result<IncidentPage>>;
  /** `GET /cameras/{id}/tracks`. */
  tracks(cameraId: string, query: CameraTracksQuery, signal: AbortSignal): Promise<Result<CameraTracks>>;
  /** The snapshot's picture fetched and decoded, or null when it can't be read or won't decode. */
  picture(snapshot: SnapshotRef, signal: AbortSignal): Promise<ExampleImage | null>;
};

type ChoiceInput = {
  /** The server has analysis.v1: without it there are no snapshots, and nothing is asked. */
  readonly analysis: boolean;
  /**
   * The server has tracks.still_samples, so a sample says whether its track was still. Without it no box is drawn
   * still and none ranks as a parked vehicle.
   */
  readonly stillSamples: boolean;
  /** `/info.classes`. */
  readonly classes: readonly TrackClass[];
  /** The camera's name from the catalog as it is now, or null for a camera it doesn't hold (asked again before use). */
  readonly named: (cameraId: string) => string | null;
  /**
   * Watches the catalog for the camera: `then` is called once the catalog confirms it is gone (at once if it already
   * has). Returns what stops the watching.
   */
  readonly gone: (cameraId: string, then: () => void) => () => void;
};

/** 0 a parked vehicle and something moving, 1 a person, 2 any boxes. */
type Rank = 0 | 1 | 2;

/** The picture chosen, decoded, with its boxes. */
export type ChosenExample = {
  readonly cameraId: string;
  readonly snapshotId: string;
  readonly atUs: number;
  readonly rank: Rank;
  readonly boxes: readonly DrawnBox[];
  readonly image: ExampleImage;
};

export type Candidate = { readonly cameraId: string; readonly snapshot: SnapshotRef };

/** How suitable a picture with these boxes is, or null when it isn't: no boxes, or more than `MOST_BOXES`. */
export function rankOf(boxes: readonly Pick<DrawnBox, 'parent' | 'still'>[]): Rank | null {
  if (!boxes.length || boxes.length > MOST_BOXES) return null;
  if (boxes.some((box) => box.parent === VEHICLE && box.still) && boxes.some((box) => !box.still)) return 0;
  if (boxes.some((box) => box.parent === PERSON)) return 1;
  return 2;
}

/** The incidents' snapshots, each once, newest first, from cameras `named` knows. */
export function candidatesOf(items: readonly IncidentItem[], named: (cameraId: string) => string | null): Candidate[] {
  const seen = new Set<string>();
  const found: Candidate[] = [];
  for (const item of items) {
    const snapshot = item.snapshot;
    if (!snapshot || seen.has(snapshot.id) || named(item.camera_id) === null) continue;
    seen.add(snapshot.id);
    found.push({ cameraId: item.camera_id, snapshot });
  }
  return found.sort((a, b) => b.snapshot.at_us - a.snapshot.at_us);
}

/** A class's name and the top-level class that colours it, as the media worker's painter has them (`overlays.ts`). */
function classOf(code: number, classes: readonly TrackClass[]) {
  const known = classes.find((entry) => entry.code === code);
  if (known) {
    const parent = known.parent ?? code;
    return { name: known.name, parent: parent <= 3 ? parent : 0 };
  }
  return code <= 3 ? { name: TOP_LEVEL[code], parent: code } : { name: null, parent: 0 };
}

/**
 * The boxes at `atUs` from a camera's tracks: each track confirmed by then (`confirmed_us <= atUs`) and alive then,
 * measured and at full strength. A moving track is drawn only from a sample at `atUs` itself: the snapshot is taken at
 * a detector run, and a track measured then normally has a stored sample at its time, but under write pressure the
 * server can drop that run's samples while keeping the snapshot, and the example then shows fewer boxes or tries
 * another snapshot, which is acceptable. A still track is drawn from its last still sample within
 * `LOOK_BACK_US` (a parked car's samples are stored every 5 s). Still is the bit the server stored with that sample
 * (`stillKnown`, a server with tracks.still_samples asked for it), never the track's `stationary_since_us`, which says
 * only what is true at its last update. Without the bits every box is moving. Numbered within its class by when it
 * appeared.
 */
export function boxesAt(tracks: readonly CameraTrack[], atUs: number, classes: readonly TrackClass[], stillKnown: boolean): DrawnBox[] {
  const alive = tracks.flatMap((track) => {
    if (track.confirmed_us == null || track.confirmed_us > atUs || track.start_us > atUs || (track.end_us != null && track.end_us < atUs)) return [];
    const sample = (track.samples ?? []).findLast(([t]) => t <= atUs && t >= atUs - LOOK_BACK_US);
    if (!sample) return [];
    const still = stillKnown && sample[6] === 1;
    if (sample[0] !== atUs && !still) return [];
    return [{ track, sample, still, kind: classOf(track.class, classes) }];
  });
  return alive.map(({ track, sample: [t, x, y, width, height, confidence], still, kind }) => {
    const number = 1 + alive.filter((other) => other.kind.parent === kind.parent &&
      (other.track.start_us < track.start_us || (other.track.start_us === track.start_us && other.track.id < track.id))).length;
    return {
      identity: track.id, trackId: track.id, x: x / FRACTION, y: y / FRACTION, width: width / FRACTION, height: height / FRACTION,
      classCode: track.class, parent: kind.parent, className: kind.name, confidence: confidence / FRACTION, status: 'measured',
      dashed: false, still, opacity: 1, number, firstUs: track.start_us, measuredUs: t,
    } satisfies DrawnBox;
  });
}

/**
 * `promise`'s answer, or `stopped` at once when `signal` ends first; what arrives after is handed to `late`, exactly
 * once: the abort is the one owner of a late answer, and an answer that came first is the caller's.
 */
function untilStopped<T, S>(promise: Promise<T>, signal: AbortSignal, stopped: S, late: (value: T) => void = () => {}): Promise<T | S> {
  if (signal.aborted) {
    void promise.then(late, () => {});
    return Promise.resolve(stopped);
  }
  return new Promise((done) => {
    let settled = false;
    const stop = () => {
      if (settled) return;
      settled = true;
      void promise.then(late, () => {});
      done(stopped);
    };
    signal.addEventListener('abort', stop, { once: true });
    promise.then((value) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', stop);
      done(value);
    }, () => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', stop);
      done(stopped);
    });
  });
}

type Found = { readonly candidate: Candidate; readonly rank: Rank; readonly boxes: DrawnBox[] };
/** Better rank first, then the newer. */
const order = (a: Found, b: Found) => a.rank - b.rank || b.candidate.snapshot.at_us - a.candidate.snapshot.at_us;

/**
 * The picture the example draws, or null for the illustration. `signal` ends the choice (the page left, the time up):
 * it settles at once then, whatever read or decode is still out, and a picture decoded after is closed.
 *
 * Snapshots are looked at newest first, at most `MOST_LOOKS`; the first parked vehicle with something moving stops the
 * looking, as nothing older can beat it. The best found is then fetched; one that can't be read or decoded, or whose
 * camera has left the catalog, gives way to the next in rank and time order, looking further first while an unseen
 * snapshot could still beat what is left. A camera the catalog confirms gone ends its candidate's read or decode at
 * once, and the choice moves on within the same time and looks.
 */
export async function chooseExample(sources: ExampleSources, input: ChoiceInput, signal: AbortSignal): Promise<ChosenExample | null> {
  if (!input.analysis || signal.aborted) return null;
  const page = await untilStopped(sources.incidents({ kinds: 'object', order: 'desc', limit: INCIDENTS_READ }, signal), signal, null);
  if (!page?.ok || signal.aborted) return null;
  const unseen = candidatesOf(page.value.items, input.named).slice(0, MOST_LOOKS);
  const found: Found[] = [];
  /**
   * One candidate's reads: they end with the choice, or as soon as the catalog confirms its camera gone, so a removed
   * camera's read or decode never holds the choice up.
   */
  const lifeOf = (cameraId: string) => {
    const life = new AbortController();
    const end = () => life.abort();
    signal.addEventListener('abort', end, { once: true });
    const unwatch = input.gone(cameraId, end);
    return {
      signal: life.signal,
      done() {
        unwatch();
        signal.removeEventListener('abort', end);
      },
    };
  };
  for (;;) {
    if (signal.aborted) return null;
    // Look further while nothing found is certainly best (a parked vehicle with something moving) and looks remain. A
    // candidate whose camera goes while it is read counts as a look.
    if (unseen.length && !found.some((f) => f.rank === 0)) {
      const candidate = unseen.shift()!;
      const atUs = candidate.snapshot.at_us;
      const query = { start_us: atUs - LOOK_BACK_US, end_us: atUs + 1, samples: true, ...(input.stillSamples ? { still: true } : {}) };
      const life = lifeOf(candidate.cameraId);
      const read = life.signal.aborted ? null : await untilStopped(sources.tracks(candidate.cameraId, query, life.signal), life.signal, null);
      life.done();
      if (!read?.ok || life.signal.aborted) continue;
      const boxes = boxesAt(read.value.tracks, atUs, input.classes, input.stillSamples);
      const rank = rankOf(boxes);
      if (rank !== null) found.push({ candidate, rank, boxes });
      continue;
    }
    found.sort(order);
    const best = found.shift();
    if (!best) return null;
    if (input.named(best.candidate.cameraId) === null) continue;
    const close = (image: ExampleImage | null) => image?.close();
    const life = lifeOf(best.candidate.cameraId);
    const image = life.signal.aborted ? null : await untilStopped(sources.picture(best.candidate.snapshot, life.signal), life.signal, null, close);
    life.done();
    if (signal.aborted) {
      close(image);
      return null;
    }
    if (!image) continue;
    // The camera may have been removed as its picture arrived.
    if (input.named(best.candidate.cameraId) === null) {
      image.close();
      continue;
    }
    return {
      cameraId: best.candidate.cameraId, snapshotId: best.candidate.snapshot.id, atUs: best.candidate.snapshot.at_us, rank: best.rank,
      boxes: best.boxes, image,
    };
  }
}

/**
 * Fetches a snapshot (`GET /v0/snapshots/{id}?width=`, at the stored width that covers the camera view at `ratio`) from
 * the page's own origin with the session cookie, and decodes it with the browser's own decoder. Null when it is
 * refused, not reachable, stopped, or won't decode.
 */
export function snapshotPictures(origin: string, ratio: number, send: typeof fetch = fetch.bind(globalThis),
  decode: (blob: Blob) => Promise<ExampleImage> = (blob) => createImageBitmap(blob)): ExampleSources['picture'] {
  return async (snapshot, signal) => {
    try {
      const width = thumbWidth(snapshot.widths, CAMERA_VIEW_PX, ratio);
      const response = await send(`${origin}/v0/snapshots/${encodeURIComponent(snapshot.id)}?width=${width}`, {
        credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store', signal,
      });
      if (!response.ok) return null;
      return await decode(await response.blob());
    } catch {
      return null;
    }
  };
}

/** The words on the example: "From Driveway, today at 14:05" for a camera's picture, "Illustration" for the art. */
export function sourceLabel(real: { readonly cameraName: string; readonly atUs: number } | null, nowUs: number, timeZone: string): string {
  if (!real) return 'Illustration';
  const day = formatDayLabel(real.atUs, nowUs, timeZone);
  const when = day === 'Today' || day === 'Yesterday' ? day.toLowerCase() : day;
  return `From ${real.cameraName}, ${when} at ${formatTime(real.atUs, timeZone)}`;
}
