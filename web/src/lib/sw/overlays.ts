import type { TrackClass } from './api';
import { pictureRatio, type CanvasContext, type PictureView } from './decoder';
import type { Box, Tracks } from './wire';

// The box model: every track's samples for the stretch a lane has loaded, and
// for each picture the box of every track at that picture's time, with how sure it is.

/**
 * Past the newest measured sample an estimated box is drawn solid this long (`--sw-box-predicted-after`): the server looks at
 * something it knows every 300 ms, and the next look takes up to a tenth of a second to get here...
 */
export const SOLID_US = 400_000;
/** ...then dashed, and not at all past this (`--sw-box-predicted-max`). */
export const ESTIMATE_US = 600_000;
/** An estimate past the newest measured sample is a line fitted to the measured samples this far behind it. */
export const FIT_US = 150_000;
/** Opacity rises from 0 over this at a track's first sample (`--sw-box-in`)... */
export const FADE_IN_US = 120_000;
/** ...and falls to 0 over this at its end, at its last measured box (`--sw-box-out`). */
export const FADE_OUT_US = 200_000;
/** An estimated box is hidden where a box of the same parent class overlaps it this much (intersection over union). */
export const OVERLAP_IOU = 0.3;
/** "Not moving": the box's centre stayed within this fraction of the picture width... */
export const STILL_RADIUS = 0.02;
/** ...for this long. */
export const STILL_US = 30_000_000;
/** Samples are kept this far behind the picture asked for: the "not moving" rule looks back 30 s. */
export const KEEP_US = 40_000_000;
/** The history is trimmed when the picture asked for is this far from the last trim, either way... */
const TRIM_EVERY_US = 1_000_000;
/** ...and when records come in this far past it with no picture asked for (a lane waiting for a key picture). */
const TRIM_UNPAINTED_US = 5_000_000;

/**
 * One track's box at one picture.
 *
 * - `status`: `measured` when a measured sample is within 400 ms of the picture (on a sample, or interpolated between
 *   two that bracket it), and for a track that is not moving, at its last measured box; otherwise `estimated`.
 * - `dashed`: estimated and more than 400 ms from a measured sample, or resting on a predicted sample (operation 2).
 * - `still`: the track is not moving at this picture. On a recorded lane that asked for operation 6 (analysis.still),
 *   from that alone: still from a sample followed by operation 6 until a sample without it. Otherwise from the server's
 *   `stationary_since_us` or, when the page knows none, from the samples (it moved less than 2 % of the picture width
 *   in 30 s).
 * - `opacity`: the fades, 0 to 1 (a still box's faintness is the painter's, not in here).
 */
export type DrawnBox = {
  /** The track's first ID: the same across handovers, so colour, label and number can stay with it. */
  readonly identity: string;
  /** The ID the track has at this picture (after a handover, the successor's), as events and `/tracks` know it. */
  readonly trackId: string;
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly classCode: number;
  /** The top-level class (0 unknown, 1 person, 2 vehicle, 3 animal) that colours and filters it. */
  readonly parent: number;
  /** The class's name from `/info.classes` (or the contract's word for a top-level code), null when unknown. */
  readonly className: string | null;
  readonly confidence: number;
  readonly status: 'measured' | 'estimated';
  readonly dashed: boolean;
  readonly still: boolean;
  readonly opacity: number;
  /** Its number among the tracks of its class, in the order they appeared, from 1. */
  readonly number: number;
  /** The time of the track's first sample, and of the measured sample this box rests on. */
  readonly firstUs: number;
  readonly measuredUs: number;
  /** Set on a `left_object` or `object_removed` event region box, never on a track box. */
  readonly eventRegion?: 'left_object' | 'object_removed';
};

/** `still`: operation 6 followed the sample (a recorded lane that asked for it). */
type Sample = { readonly t: number; readonly box: Box; readonly predicted: boolean; readonly still?: true };
type Track = {
  readonly identity: string;
  /** Wire IDs in order, with the time each one took over (the first at -Infinity). */
  readonly ids: { at: number; id: string }[];
  /** Sorted by time; a late sample is put in its place. */
  samples: Sample[];
  /** The time of its first sample: earlier when a late sample or a handover brings an earlier one, never later. */
  firstUs: number;
  classCode: number;
  number: number;
  endUs?: number;
  ended: boolean;
  still?: { measuredUs: number; aspect: number; value: boolean };
  /**
   * What the page last said about this track while it said it was not moving: since when, and the centre of its box
   * at that time (the first measured sample at or after `since`, which is the server's anchor when the history goes
   * back that far). The mirror drops a track's entry the moment it ends, before the lane's operation 3 (held back
   * with the picture) arrives, so the track stays not moving after its entry has gone while its box stays within 2 %
   * of that centre. An entry still in the mirror whose `stationary_since_us` the server cleared ends it at once.
   */
  told?: { since: number; cx: number; cy: number };
};

// What the page tells the media worker: the tracks the mirror shows and whether each is moving, and the classes.
let stillSince: ReadonlyMap<string, number | null> = new Map();
const classes = new Map<number, { name: string; parent: number }>();
const TOP_LEVEL = ['unknown', 'person', 'vehicle', 'animal'];

/**
 * Every track the mirror shows now: track ID → `stationary_since_us`, null while it is moving. Replaces the last set.
 * A track missing from it is one the mirror has not confirmed yet, or one whose entry left at its end.
 */
export function setStillTracks(tracks: Iterable<readonly [string, number | null]>) {
  stillSince = new Map(tracks);
}

/** Class names and parents from `/info.classes`. */
export function setTrackClasses(list: readonly TrackClass[] | undefined) {
  classes.clear();
  for (const { code, name, parent } of list ?? []) classes.set(code, { name, parent: parent ?? code });
}

function classOf(code: number) {
  const known = classes.get(code);
  if (known) return { name: known.name, parent: known.parent <= 3 ? known.parent : 0 };
  if (code <= 3) return { name: TOP_LEVEL[code], parent: code };
  // A code `/info` doesn't list (a newer server's kind) is shown under its class, by the contract's parent × 100 + n.
  const parent = Math.floor(code / 100);
  return parent >= 1 && parent <= 3 ? { name: TOP_LEVEL[parent], parent } : { name: null, parent: 0 };
}

/** The index of the last sample at or before `t`, or -1. */
function atOrBefore(samples: readonly Sample[], t: number) {
  let low = 0;
  let high = samples.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (samples[middle].t <= t) low = middle + 1;
    else high = middle;
  }
  return low - 1;
}

/** The first measured sample at or after `t`, or the last measured one when none is that late. */
function anchorAt(samples: readonly Sample[], t: number) {
  for (let i = atOrBefore(samples, t - 1) + 1; i < samples.length; i++) if (!samples[i].predicted) return samples[i];
  return samples.findLast((sample) => !sample.predicted) ?? samples[samples.length - 1];
}

type Geometry = [number, number, number, number];
const geometry = ({ x, y, width, height }: Box): Geometry => [x + width / 2, y + height / 2, width, height];

function place([cx, cy, w, h]: Geometry) {
  const width = Math.min(1, Math.max(1e-6, w));
  const height = Math.min(1, Math.max(1e-6, h));
  return { x: Math.min(1 - width, Math.max(0, cx - width / 2)), y: Math.min(1 - height, Math.max(0, cy - height / 2)), width, height };
}

/**
 * A weighted least-squares line through the samples (predicted ones at half weight, as the S3 client did), as its
 * value and slope per µs at `anchor`; null with fewer than two distinct times.
 */
function fit(samples: readonly Sample[], anchor: number): [Geometry, Geometry] | null {
  let sw = 0, sx = 0, sxx = 0;
  const sy = [0, 0, 0, 0];
  const sxy = [0, 0, 0, 0];
  for (const sample of samples) {
    const time = (sample.t - anchor) / FIT_US;
    const weight = (sample.predicted ? 0.5 : 1) / (1 + Math.abs(time));
    sw += weight;
    sx += weight * time;
    sxx += weight * time * time;
    geometry(sample.box).forEach((value, i) => { sy[i] += weight * value; sxy[i] += weight * time * value; });
  }
  const det = sw * sxx - sx * sx;
  if (det <= 1e-12) return null;
  const value = sy.map((_, i) => (sxx * sy[i] - sx * sxy[i]) / det) as Geometry;
  const slope = sy.map((_, i) => (sw * sxy[i] - sx * sy[i]) / det / FIT_US) as Geometry;
  return [value, slope];
}

function iou(a: Pick<DrawnBox, 'x' | 'y' | 'width' | 'height'>, b: Pick<DrawnBox, 'x' | 'y' | 'width' | 'height'>) {
  const w = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
  const h = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
  if (w <= 0 || h <= 0) return 0;
  const inter = w * h;
  return inter / (a.width * a.height + b.width * b.height - inter);
}

/**
 * Every track's samples on one lane epoch. `push` takes each Tracks record as it arrives, in any order (a record older
 * than the pictures already shown, such as a seed or stored samples that come after their picture, goes into the
 * history like any other); `at` gives the boxes for one picture and can be asked again for the same or an earlier
 * picture (a repaint, a step back over a handover). `clear` at an epoch or reset.
 */
export class Overlays {
  /**
   * The lane sends operation 6 (a recorded lane that asked for it, analysis.still): whether a track is not moving comes
   * from it alone, never from the mirror (which says what is true now) nor from the samples.
   */
  private readonly stillOps: boolean;
  private readonly tracks = new Map<string, Track>();
  private readonly byId = new Map<string, Track>();
  private readonly numbering = new Map<number, { next: number; live: number }>();
  private firstPaint?: number;
  /** The aspect of the last picture asked for, for the "not moving" radius outside a paint. */
  private aspect = 9 / 16;
  /** The time the history was last trimmed back from: a picture asked for, or a record's time. */
  private trimmedAt = -Infinity;

  constructor({ stillOps = false }: { stillOps?: boolean } = {}) {
    this.stillOps = stillOps;
  }

  clear() {
    this.tracks.clear();
    this.byId.clear();
    this.numbering.clear();
    this.firstPaint = undefined;
    this.trimmedAt = -Infinity;
  }

  /** How many tracks are kept, ended ones included until they are trimmed. */
  get size() { return this.tracks.size; }

  push({ sampleUs: t, entries }: Tracks) {
    if (t - this.trimmedAt >= TRIM_UNPAINTED_US) this.trim(t);
    for (const entry of entries) {
      if (entry.op === 'end') this.end(entry.id, t);
      else if (entry.op === 'handover') this.handover(entry.id, entry.next, t);
      else if (entry.op === 'still') this.markStill(entry.id, t);
      // Tentative sightings are never asked for, and never drawn.
      else if (entry.op !== 'tentative') this.sample(entry.id, t, entry.box, entry.op === 'predicted');
    }
  }

  private sample(id: string, t: number, box: Box, predicted: boolean) {
    let track = this.byId.get(id);
    if (!track) {
      track = this.start(id, box.classCode);
    }
    if (track.endUs !== undefined && t > track.endUs) return;
    if (t < track.firstUs) track.firstUs = t;
    const samples = track.samples;
    // A track's class can change: a person found to be riding becomes a cyclist, and an animal gets its name once it is
    // sure, or loses it again. The newest sample says it.
    if (box.classCode !== track.classCode && !track.ended && t >= (samples.at(-1)?.t ?? -Infinity)) this.reclass(track, box.classCode);
    const index = atOrBefore(samples, t) + 1;
    // A sample sent again (a server may during a hold) replaces the one of its kind held at that time.
    let same = index - 1;
    while (same >= 0 && samples[same].t === t && samples[same].predicted !== predicted) same--;
    if (same >= 0 && samples[same].t === t) samples[same] = { t, box, predicted };
    else if (index === samples.length) samples.push({ t, box, predicted });
    else samples.splice(index, 0, { t, box, predicted });
    track.still = undefined;
  }

  /** Operation 6: the track's measured sample at `t` (sent just before, perhaps in the record before) was still. */
  private markStill(id: string, t: number) {
    const track = this.byId.get(id);
    if (!track) return;
    for (let i = atOrBefore(track.samples, t); i >= 0 && track.samples[i].t === t; i--) {
      if (track.samples[i].predicted) continue;
      track.samples[i] = { ...track.samples[i], still: true };
      track.still = undefined;
      return;
    }
  }

  /** The next number of a class, counted among its live tracks. */
  private count(classCode: number) {
    const count = this.numbering.get(classCode) ?? { next: 1, live: 0 };
    this.numbering.set(classCode, count);
    count.live++;
    return count.next++;
  }

  private uncount(classCode: number) {
    const count = this.numbering.get(classCode);
    if (count && --count.live <= 0) this.numbering.delete(classCode);
  }

  private reclass(track: Track, classCode: number) {
    this.uncount(track.classCode);
    track.classCode = classCode;
    track.number = this.count(classCode);
  }

  private start(id: string, classCode: number) {
    const track: Track = { identity: id, ids: [{ at: -Infinity, id }], samples: [], firstUs: Infinity, classCode, number: this.count(classCode), ended: false };
    this.tracks.set(id, track);
    this.byId.set(id, track);
    return track;
  }

  /** The track's last count of its class: when no track of a class is left, numbering starts again at 1. */
  private release(track: Track) {
    if (track.ended) return;
    track.ended = true;
    this.uncount(track.classCode);
  }

  private end(id: string, t: number) {
    const track = this.byId.get(id);
    if (!track || track.endUs !== undefined) return;
    // A handed-over ID ends with the handover; only the ID in force ends the track.
    if (track.ids.at(-1)!.id !== id) return;
    track.endUs = t;
    track.samples = track.samples.filter((sample) => sample.t <= t);
    this.release(track);
  }

  private handover(id: string, next: string, t: number) {
    const track = this.byId.get(id);
    if (!track || track.endUs !== undefined) return;
    const other = this.byId.get(next);
    if (other === track) return;
    if (other) {
      // The successor's records came first: its samples join the history they continue, with its IDs (any it handed
      // over to since included) and its end if it has ended.
      for (const sample of other.samples) {
        const index = atOrBefore(track.samples, sample.t) + 1;
        track.samples.splice(index, 0, sample);
      }
      track.firstUs = Math.min(track.firstUs, other.firstUs);
      this.tracks.delete(other.identity);
      this.release(other);
      for (const entry of other.ids) {
        track.ids.push({ at: Math.max(entry.at, t), id: entry.id });
        this.byId.set(entry.id, track);
      }
      track.ids.sort((a, b) => a.at - b.at);
      if (other.endUs !== undefined) {
        track.endUs = other.endUs;
        track.samples = track.samples.filter((sample) => sample.t <= other.endUs!);
        this.release(track);
      }
    } else {
      track.ids.push({ at: t, id: next });
      this.byId.set(next, track);
    }
    track.still = undefined;
  }

  /**
   * The boxes for the picture at `pts`. `aspect` is the picture's height over its width, for the "not moving" radius.
   * `playing` false for a still picture (paused, held, stepped, sought, a card): the fade-in is motion over the pictures
   * that follow a track's first sample, so a still picture shows a box that has come in at full strength. The fade-out
   * stays, since a box past its track's end is no longer measured there.
   */
  /**
   * The time of the newest sample of the tracks still going and moving (not ended, and not still at the last picture
   * drawn) whose newest sample is after `since`, or null when there is none: how late a live view's samples are.
   */
  newestMovingUs(since = -Infinity): number | null {
    let newest: number | null = null;
    for (const track of this.tracks.values()) {
      if (track.ended) continue;
      const samples = track.samples;
      let measured = samples.length - 1;
      while (measured >= 0 && samples[measured].predicted) measured--;
      const t = samples[samples.length - 1]?.t;
      if (t === undefined || t <= since || (newest !== null && t <= newest)) continue;
      // Not moving by the same decision the painter makes (the mirror's word first, then the samples): a parked car
      // the server measures again only every few seconds says nothing about how late analysis is.
      if (measured >= 0 && this.still(track, samples[measured], samples[measured].t, track.still?.aspect ?? this.aspect)) continue;
      newest = t;
    }
    return newest;
  }

  at(pts: number, aspect = 9 / 16, playing = true): DrawnBox[] {
    this.firstPaint ??= pts;
    this.aspect = aspect;
    // Relative to the picture asked for, so one far ahead does not stop trimming once pictures come back to now.
    if (Math.abs(pts - this.trimmedAt) >= TRIM_EVERY_US) this.trim(pts);
    const boxes: DrawnBox[] = [];
    for (const track of this.tracks.values()) {
      const box = this.boxOf(track, pts, aspect, playing);
      if (box) boxes.push(box);
    }
    return hideOverlappedEstimates(boxes, pts);
  }

  private trim(now: number) {
    this.trimmedAt = now;
    const before = now - KEEP_US;
    for (const track of [...this.tracks.values()]) {
      const newest = track.samples.at(-1)?.t ?? -Infinity;
      // A track that has not ended goes when it has had no sample for 40 s, unless it is not moving: a parked car
      // rests on its last measured box until its operation 3, however long that is.
      if (track.endUs === undefined ? newest < before && !this.held(track) : track.endUs < before) {
        for (const { id } of track.ids) this.byId.delete(id);
        this.tracks.delete(track.identity);
        this.release(track);
        continue;
      }
      // Keep the newest two samples whatever their age: a still track rests on its last measured box.
      const keep = Math.min(atOrBefore(track.samples, before - 1) + 1, track.samples.length - 2);
      if (keep > 0) track.samples = track.samples.slice(keep);
    }
  }

  /** Not moving at the last picture asked for: by operation 6 on its newest measured sample, the page's word, or the samples. */
  private held(track: Track) {
    if (this.stillOps) return track.samples.findLast((sample) => !sample.predicted)?.still === true;
    return track.ids.some(({ id }) => stillSince.get(id) != null) || track.told !== undefined || track.still?.value === true;
  }

  private idAt(track: Track, pts: number) {
    let id = track.ids[0].id;
    for (const entry of track.ids) if (entry.at <= pts) id = entry.id;
    return id;
  }

  /**
   * Whether the track is not moving at the measured sample `measured`: from operation 6 on it (`stillOps`), or from
   * the page, or from 30 s of samples.
   */
  private still(track: Track, measured: Sample, pts: number, aspect: number) {
    if (this.stillOps) return measured.still === true;
    let said = false;
    let moving = false;
    for (const { id } of track.ids) {
      const since = stillSince.get(id);
      if (since === undefined) continue;
      said = true;
      if (since === null) {
        // In the mirror and moving: the server cleared stationary_since_us, which no box held from before outlasts.
        moving = true;
        continue;
      }
      if (track.told?.since !== since) {
        const [cx, cy] = geometry(anchorAt(track.samples, since).box);
        track.told = { since, cx, cy };
      }
      if (since <= pts) return true;
    }
    if (moving) {
      track.told = undefined;
      return false;
    }
    const told = track.told;
    if (!said && told && told.since <= pts) {
      const [x, y] = geometry(measured.box);
      if (Math.hypot(x - told.cx, (y - told.cy) * aspect) <= STILL_RADIUS) return true;
      track.told = undefined;
    }
    const cached = track.still;
    if (cached && cached.measuredUs === measured.t && cached.aspect === aspect) return cached.value;
    const [cx, cy] = geometry(measured.box);
    let earliest = measured.t;
    for (let i = atOrBefore(track.samples, measured.t); i >= 0; i--) {
      const sample = track.samples[i];
      if (sample.predicted) continue;
      const [x, y] = geometry(sample.box);
      if (Math.hypot(x - cx, (y - cy) * aspect) > STILL_RADIUS) break;
      earliest = sample.t;
      if (measured.t - earliest >= STILL_US) break;
    }
    const value = measured.t - earliest >= STILL_US;
    track.still = { measuredUs: measured.t, aspect, value };
    return value;
  }

  private boxOf(track: Track, pts: number, aspect: number, playing: boolean): DrawnBox | null {
    // Ended and faded out: kept for a step back until it is trimmed, and no work at later pictures.
    if (track.endUs !== undefined && pts >= track.endUs + FADE_OUT_US) return null;
    const samples = track.samples;
    const index = atOrBefore(samples, pts);
    if (index < 0) return null;
    const first = track.firstUs;
    const fadeIn = playing && this.firstPaint !== undefined && first > this.firstPaint ? Math.min(1, (pts - first) / FADE_IN_US) : 1;
    let mIndex = index;
    while (mIndex >= 0 && samples[mIndex].predicted) mIndex--;
    const m: Sample | undefined = samples[mIndex];

    const end = track.endUs;
    if (end !== undefined && pts >= end) {
      // Ended: a box that was drawn when the end came fades out where it was last measured; nothing drifts on.
      if (!m) return null;
      const still = this.still(track, m, end, aspect);
      if (!still && end - m.t >= ESTIMATE_US) return null;
      const opacity = Math.min(fadeIn, 1 - (pts - end) / FADE_OUT_US);
      if (opacity <= 0) return null;
      return this.drawn(track, pts, place(geometry(m.box)), m, 'measured', false, still, opacity, first);
    }

    let n: Sample | undefined;
    for (let i = index + 1; i < samples.length && !n; i++) if (!samples[i].predicted) n = samples[i];
    if (m && n) {
      // Interpolated between the measured samples around the picture.
      const k = (pts - m.t) / (n.t - m.t);
      const a = geometry(m.box);
      const b = geometry(n.box);
      const still = this.still(track, m, pts, aspect);
      // A recorded still box holds its measured rectangle until the next sample's time, as live holds a parked car.
      if (still && this.stillOps) return this.drawn(track, pts, place(a), m, 'measured', false, true, fadeIn, first);
      const nearest = Math.min(pts - m.t, n.t - pts);
      if (!still && nearest > ESTIMATE_US) return null;
      const measured = still || nearest <= SOLID_US;
      const value = a.map((v, i) => v + k * (b[i] - v)) as Geometry;
      return this.drawn(track, pts, place(value), pts - m.t <= n.t - pts ? m : n, measured ? 'measured' : 'estimated', !measured, still, fadeIn, first);
    }

    const newest = samples[index];
    if (!m) {
      // Only predicted samples so far: estimated from the newest one.
      if (pts - newest.t > ESTIMATE_US) return null;
      return this.drawn(track, pts, place(geometry(newest.box)), newest, 'estimated', true, false, fadeIn, first);
    }
    const still = this.still(track, m, pts, aspect);
    if (still) return this.drawn(track, pts, place(geometry(m.box)), m, 'measured', false, true, fadeIn, first);
    const age = pts - m.t;
    if (age === 0) return this.drawn(track, pts, place(geometry(m.box)), m, 'measured', false, false, fadeIn, first);
    if (age > ESTIMATE_US) return null;
    // Past the newest measured sample: a line through the samples of the last 150 ms (at least three when there are),
    // with the predicted samples after it, its slope fading to nothing over 300 ms so an estimate never runs away.
    const points: Sample[] = [];
    let previous = m.t;
    for (let i = mIndex; i >= 0; i--) {
      const sample = samples[i];
      if (previous - sample.t > ESTIMATE_US || (sample.t < m.t - FIT_US && points.length >= 3)) break;
      points.push(sample);
      previous = sample.t;
    }
    for (let i = mIndex + 1; i <= index; i++) points.push(samples[i]);
    const line = fit(points, m.t);
    const value = line ? line[0] : geometry(m.box);
    if (line) {
      const elapsed = Math.min(age, 300_000) / 1e6;
      const travel = elapsed * (1 - elapsed / 0.6) * 1e6;
      value[0] += line[1][0] * travel;
      value[1] += line[1][1] * travel;
    }
    const predicted = newest.predicted;
    return this.drawn(track, pts, place(value), m, 'estimated', predicted || age > SOLID_US, false, fadeIn, first);
  }

  private drawn(track: Track, pts: number, rect: ReturnType<typeof place>, rest: Sample, status: DrawnBox['status'],
    dashed: boolean, still: boolean, opacity: number, firstUs: number): DrawnBox | null {
    if (opacity <= 0) return null;
    const kind = classOf(track.classCode);
    return { identity: track.identity, trackId: this.idAt(track, pts), ...rect, classCode: track.classCode, parent: kind.parent,
      className: kind.name, confidence: rest.box.confidence, status, dashed, still, opacity, number: track.number, firstUs,
      measuredUs: rest.t };
  }
}

/**
 * The rule decided for all clients (api.md, tracks on media lanes): an estimated box is hidden where a measured box of
 * the same parent class overlaps it at IoU 0.30 or more; of two such estimated boxes, the one resting on the sample
 * nearer the picture stays (the higher track ID on ties). A box that is not moving, held at a sample further from the
 * picture than the estimate's, hides nothing: a parked car seen seconds ago must not hide a car passing in front of it.
 */
function hideOverlappedEstimates(boxes: DrawnBox[], pts: number) {
  const distance = (box: DrawnBox) => Math.abs(pts - box.measuredUs);
  return boxes.filter((box) => box.status !== 'estimated' || !boxes.some((other) => other !== box &&
    other.parent === box.parent && iou(box, other) >= OVERLAP_IOU &&
    (other.status === 'measured' ? !other.still || distance(other) <= distance(box) :
      distance(other) < distance(box) || (distance(other) === distance(box) && other.trackId > box.trackId))));
}

/**
 * The boxes for the picture at `pts` on this canvas, which holds the part `view` of it, for `BoxPainter` to draw. Whether an
 * object moves goes by the whole picture's proportions, not the canvas's: a cropped tile has its own.
 */
export function boxesAt(context: CanvasContext, view: PictureView | null, overlays: Overlays, pts: number, playing = true): DrawnBox[] {
  return overlays.at(pts, pictureRatio(context, view), playing);
}
