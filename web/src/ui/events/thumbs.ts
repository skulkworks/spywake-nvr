// Event thumbnails: the incident's best snapshot, fetched once at the stored width that fits the row's drawn size, decoded once, and kept by snapshot ID, crop and width for every row that shows it (the camera's list, the events browser). A snapshot with a subject crop is shown by its crop: the part of the picture around what caused the event, 16:9 like the row's box, so it fills it. The server stores each snapshot at a few widths and answers `GET /snapshots/{id}?width=` with the smallest stored width at or above the one asked for (immutable, docs/api.md), so no decode of a full-size picture is ever needed here. Plain TypeScript; the fetch and the decode are passed in.
import type { SnapshotRef } from '../../lib/sw/api';

/**
 * The width to ask for: the smallest stored width that covers the drawn width in device pixels, else the largest stored width (a picture a little soft beats a request the server would answer with the same image). Asking for a stored width exactly, rather than the drawn width, makes rows of different sizes share one request and one cache entry. With no widths listed, the drawn width in device pixels (the server then picks).
 */
export function thumbWidth(widths: readonly number[], drawnCssPx: number, ratio: number): number {
  const need = Math.max(1, Math.ceil(drawnCssPx * Math.max(1, ratio)));
  const stored = widths.filter((width) => Number.isInteger(width) && width > 0);
  if (!stored.length) return need;
  let best: number | null = null;
  let largest = 0;
  for (const width of stored) {
    largest = Math.max(largest, width);
    if (width >= need && (best === null || width < best)) best = width;
  }
  return best ?? largest;
}

/** Which image of a snapshot: its subject crop, or (null) the whole picture. */
export type ThumbCrop = 'subject' | null;

/** The image a row asks for: the crop or the whole picture, at a stored width. */
type ThumbAsk = { readonly crop: ThumbCrop; readonly width: number };

/**
 * What to ask for a snapshot drawn `drawnCssPx` wide: its subject crop when it has one with a stored width (at the crop's stored width that fits, by `thumbWidth`), else the whole picture at its own. A crop the server turned down (`cropMissing`) falls back to the whole picture. The crop's widths are short of the whole picture's (one width in v1, at most 320, as little as 214 for the smallest crop): a crop a little soft still shows the subject better than the whole picture does.
 */
export function thumbChoice(snapshot: SnapshotRef, drawnCssPx: number, ratio: number, cropMissing = false): ThumbAsk {
  const subject = snapshot.subject;
  if (subject && subject.widths.length && !cropMissing) return { crop: 'subject', width: thumbWidth(subject.widths, drawnCssPx, ratio) };
  return { crop: null, width: thumbWidth(snapshot.widths, drawnCssPx, ratio) };
}

/** The cache's key for one snapshot's image at one width: the crop has a key of its own. */
export const thumbKey = (id: string, width: number, crop: ThumbCrop = null): string => (crop ? `${id}/${crop}@${width}` : `${id}@${width}`);

/** `rendition`: what `X-Snapshot-Rendition` said the picture is (`main`, or why the snapshot's own width came instead), null when the server said nothing. */
export type ThumbReply = { readonly ok: true; readonly blob: Blob; readonly rendition?: string | null } | { readonly ok: false; readonly status: number };
type ThumbFetcher = (id: string, width: number, crop: ThumbCrop) => Promise<ThumbReply>;
/** What the cache keeps: a decoded picture, closed when it is let go. */
export type ThumbPicture = { readonly width: number; readonly height: number; close(): void };
type ThumbDecoder = (blob: Blob) => Promise<ThumbPicture>;

/**
 * Pictures kept. A decoded picture takes four bytes a pixel: 120 at the 320 × 180 the server stores most thumbnails at
 * is about 26 MiB (240 would be 53 MiB, too much for a phone), and at 640 × 360, asked for only above 3.3 device pixels
 * per CSS pixel, four times that. 120 is more than a page of the events browser's rows. Each drawn row's canvas,
 * sized to its slot in device pixels, comes on top: about 14 KiB for an 80 × 45 CSS-pixel slot at 1 device pixel per
 * CSS pixel, and about 127 KiB for the same slot at 3 (a phone).
 */
export const MAX_THUMBS = 120;

type Entry = {
  picture: ThumbPicture | null;
  /** The fetch and decode under way, shared by every row that asks meanwhile. */
  loading: Promise<ThumbPicture | null> | null;
  /** The server has no such snapshot (404) or refused it: not asked for again. */
  missing: boolean;
  /** The camera of the event the snapshot belongs to, when the asker said: to let it go when the camera does. */
  camera: string | null;
};

export type ThumbStats = {
  /** Requests sent, by key, in order. */
  readonly requested: readonly string[];
  /** Answers from the cache without a request. */
  readonly hits: number;
};

/**
 * Snapshot pictures by ID, crop and width, at most MAX_THUMBS (the least recently used are closed and let go). One request per key, however many rows ask; a key the server answered 4xx is not asked for again; a network failure lets the next ask try again. `dispose()` (the session's end) closes everything.
 */
export class ThumbnailCache {
  private readonly fetchThumb: ThumbFetcher;
  private readonly decode: ThumbDecoder;
  private readonly max: number;
  /** Runs `run` in a later task: a picture let go is closed only after every row it was just handed to has drawn it. */
  private readonly defer: (run: () => void) => void;
  private readonly entries = new Map<string, Entry>();
  private readonly requestedKeys: string[] = [];
  private hitCount = 0;
  private disposed = false;
  private generation = 0;
  private readonly goneCameras = new Set<string>();

  constructor(options: { fetch: ThumbFetcher; decode: ThumbDecoder; max?: number; defer?: (run: () => void) => void }) {
    this.fetchThumb = options.fetch;
    this.decode = options.decode;
    this.max = options.max ?? MAX_THUMBS;
    this.defer = options.defer ?? ((run) => { setTimeout(run, 0); });
  }

  get stats(): ThumbStats {
    return { requested: [...this.requestedKeys], hits: this.hitCount };
  }

  /** The picture if it is here already (no request); counts as a hit when it is. */
  peek(id: string, width: number, crop: ThumbCrop = null): ThumbPicture | null {
    const key = thumbKey(id, width, crop);
    const entry = this.entries.get(key);
    if (!entry?.picture) return null;
    this.touch(key, entry);
    if (__SW_TEST_HOOKS__) this.hitCount++;
    return entry.picture;
  }

  /** Whether the server said it has no such snapshot. */
  missing(id: string, width: number, crop: ThumbCrop = null): boolean {
    return this.entries.get(thumbKey(id, width, crop))?.missing ?? false;
  }

  /**
   * The picture for snapshot `id` (its crop, or the whole picture) at `width`: from the cache, from a request already
   * under way, or from a new one. Null when it cannot be had, or when `camera` (the event's) has left the catalog.
   */
  get(id: string, width: number, crop: ThumbCrop = null, camera: string | null = null): Promise<ThumbPicture | null> {
    if (this.disposed || (camera !== null && this.goneCameras.has(camera))) return Promise.resolve(null);
    const key = thumbKey(id, width, crop);
    const entry = this.entries.get(key);
    if (entry) {
      this.touch(key, entry);
      if (entry.picture) {
        if (__SW_TEST_HOOKS__) this.hitCount++;
        return Promise.resolve(entry.picture);
      }
      if (entry.loading) return entry.loading;
      if (entry.missing) return Promise.resolve(null);
    }
    const fresh: Entry = entry ?? { picture: null, loading: null, missing: false, camera };
    fresh.camera ??= camera;
    const generation = this.generation;
    if (__SW_TEST_HOOKS__) this.requestedKeys.push(key);
    fresh.loading = this.load(id, width, crop).then((result) => {
      fresh.loading = null;
      if (generation !== this.generation || this.entries.get(key) !== fresh) {
        if (result.picture) result.picture.close();
        return null;
      }
      if (result.missing) fresh.missing = true;
      if (!result.picture) {
        if (!fresh.missing) this.entries.delete(key);
        return null;
      }
      fresh.picture = result.picture;
      // The picture just decoded is the most recently used: the bound lets others go, never it.
      this.touch(key, fresh);
      this.evict();
      return result.picture;
    });
    this.entries.set(key, fresh);
    return fresh.loading;
  }

  /** Closes every picture and asks for nothing more: the session that owns the cache has ended. A picture decoded later is closed as it lands. */
  dispose(): void {
    this.disposed = true;
    this.clear();
  }

  /**
   * Cameras that left the catalog: their pictures are closed and forgotten, a reply still under way
   * for one of them is closed as it lands, and they are not asked for again.
   */
  forgetCameras(cameras: Iterable<string>): void {
    for (const camera of cameras) this.goneCameras.add(camera);
    const letGo: ThumbPicture[] = [];
    for (const [key, entry] of [...this.entries]) {
      if (entry.camera === null || !this.goneCameras.has(entry.camera)) continue;
      this.entries.delete(key);
      if (entry.picture) letGo.push(entry.picture);
    }
    // As in evict: a row may be about to draw one of these, so they are closed in a later task.
    if (letGo.length) this.defer(() => { for (const picture of letGo) picture.close(); });
  }

  /** Closes every picture and forgets every key (a new sign-in starts empty). */
  clear(): void {
    this.generation++;
    for (const entry of this.entries.values()) entry.picture?.close();
    this.entries.clear();
  }

  private async load(id: string, width: number, crop: ThumbCrop): Promise<{ picture: ThumbPicture | null; missing: boolean }> {
    let reply: ThumbReply;
    try {
      reply = await this.fetchThumb(id, width, crop);
    } catch {
      return { picture: null, missing: false };
    }
    if (!reply.ok) return { picture: null, missing: reply.status >= 400 && reply.status < 500 && reply.status !== 408 && reply.status !== 429 };
    try {
      return { picture: await this.decode(reply.blob), missing: false };
    } catch {
      return { picture: null, missing: true };
    }
  }

  private touch(key: string, entry: Entry): void {
    this.entries.delete(key);
    this.entries.set(key, entry);
  }

  private evict(): void {
    let pictures = 0;
    for (const entry of this.entries.values()) if (entry.picture) pictures++;
    if (pictures <= this.max) return;
    const letGo: ThumbPicture[] = [];
    for (const [key, entry] of this.entries) {
      if (pictures <= this.max) break;
      if (!entry.picture) continue;
      letGo.push(entry.picture);
      this.entries.delete(key);
      pictures--;
    }
    // A row may hold one of these from a reply not yet drawn (its promise resolved, its draw still to run): close
    // them in a later task, after every such draw.
    if (letGo.length) this.defer(() => { for (const picture of letGo) picture.close(); });
  }
}

/** Fetches `GET /v0/snapshots/{id}?width=` (with `crop=subject` for the crop) from the page's own origin with the session cookie, as the control client does. */
export function snapshotFetcher(origin: string, send: typeof fetch = fetch.bind(globalThis)): ThumbFetcher {
  return async (id, width, crop) => {
    const query = crop ? `crop=${crop}&width=${width}` : `width=${width}`;
    const response = await send(`${origin}/v0/snapshots/${encodeURIComponent(id)}?${query}`, {
      credentials: 'same-origin', mode: 'same-origin', redirect: 'error',
    });
    if (!response.ok) return { ok: false, status: response.status };
    return { ok: true, blob: await response.blob(), rendition: response.headers.get('X-Snapshot-Rendition') };
  };
}

/** Decodes with the browser's own image decoder. */
export const decodeBitmap: ThumbDecoder = (blob) => createImageBitmap(blob);
