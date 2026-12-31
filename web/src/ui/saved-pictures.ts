// The picture a grid tile shows while its live one is on the way: the last it drew in this page, or on a fresh load the
// server's recent frame (`GET /cameras/{id}/frame`). In memory only, at most SAVED_BYTES_MAX of it, and gone with the
// session, with a camera that leaves the grid or may no longer be watched live, and once the live picture is up.
import { get, writable, type Readable } from 'svelte/store';
import type { PictureView } from '../lib/sw/decoder';
import type { LastPicture } from '../lib/sw/media-protocol';
import { partCovers } from './tile-picture';

/**
 * `view`: the part of the camera's picture it holds, null for all of it. `atMs`: when it was taken, on this device's clock.
 * `fetched`: the server has just sent it, rather than that it was drawn earlier in this page.
 */
export type SavedPicture = LastPicture & { readonly fetched?: true };

/** What the saved pictures may take together, as decoded pixels: sixteen of 960×540. The oldest go first. */
export const SAVED_BYTES_MAX = 32 * 1024 * 1024;
/** A saved picture stands for its camera this long; after that it is dimmed and has no colour, as in the apps. */
export const OLD_AFTER_MS = 300_000;
/** A frame not answered within this long is given up: the live picture is long there, or the server is not. */
const FRAME_DEADLINE_MS = 8_000;

/** Whether a picture taken at `atMs` is too old at `now` to stand for its camera. */
export const isOld = (atMs: number, now: number) => now - atMs > OLD_AFTER_MS;

/** The active cameras this person may watch live: every one for an admin, and none while nobody is signed in. */
export function mayBeSaved(cameras: readonly { readonly id: string; readonly state?: string }[],
  session: { readonly role: string; readonly grants: readonly { readonly camera_id: string; readonly live: boolean }[] } | null): string[] {
  if (!session) return [];
  const live = new Set(session.grants.filter((grant) => grant.live).map((grant) => grant.camera_id));
  return cameras.filter(({ id, state }) => state === 'active' && (session.role === 'admin' || live.has(id))).map(({ id }) => id);
}

const bytesOf = ({ bitmap }: SavedPicture) => bitmap.width * bitmap.height * 4;

export class SavedPictures implements Readable<ReadonlyMap<string, SavedPicture>> {
  private readonly pictures = writable<ReadonlyMap<string, SavedPicture>>(new Map());
  private readonly asked = new Map<string, AbortController>();
  private allowed: ReadonlySet<string> = new Set();
  readonly subscribe = this.pictures.subscribe;

  constructor(private readonly send: typeof fetch = (...request) => fetch(...request)) {}

  /** The cameras that may have one: those in the grid that this person may watch live. Every other's is dropped. */
  allow(ids: Iterable<string>) {
    this.allowed = new Set(ids);
    for (const id of this.asked.keys()) if (!this.allowed.has(id)) this.stopAsking(id);
    this.change((next) => {
      for (const id of next.keys()) if (!this.allowed.has(id)) next.delete(id);
    });
  }

  put(id: string, picture: SavedPicture) {
    if (!this.allowed.has(id)) {
      picture.bitmap.close();
      return;
    }
    this.change((next) => {
      next.delete(id);
      next.set(id, picture);
      let bytes = [...next.values()].reduce((sum, kept) => sum + bytesOf(kept), 0);
      for (const [oldest, kept] of next) {
        if (bytes <= SAVED_BYTES_MAX) break;
        next.delete(oldest);
        bytes -= bytesOf(kept);
      }
    });
  }

  /** Drops the picture of `id`, if it is still `picture`: a newer one stays. */
  drop(id: string, picture: SavedPicture) {
    this.change((next) => { if (next.get(id) === picture) next.delete(id); });
  }

  /**
   * Asks the server for a recent frame of `id`, unless there is a picture that will do: not old, and holding all of the
   * part `view` its tile shows. `offsetMs`: the server's clock minus this device's.
   */
  async ask(id: string, view: PictureView | null, offsetMs: number): Promise<void> {
    const kept = get(this.pictures).get(id);
    if (!this.allowed.has(id) || this.asked.has(id) || (kept && !isOld(kept.atMs, Date.now()) && partCovers(kept.view, view))) return;
    const abort = new AbortController();
    this.asked.set(id, abort);
    try {
      const answer = await this.send(`/v0/cameras/${encodeURIComponent(id)}/frame?look=${Date.now()}`, {
        // The live video comes first.
        priority: 'low', signal: AbortSignal.any([abort.signal, AbortSignal.timeout(FRAME_DEADLINE_MS)]),
      });
      const takenUs = Number(answer.headers.get('x-frame-us'));
      if (!answer.ok || !takenUs) return;
      const bitmap = await createImageBitmap(await answer.blob());
      if (abort.signal.aborted) bitmap.close();
      else this.put(id, { bitmap, view: null, atMs: takenUs / 1000 - offsetMs, fetched: true });
    } catch {
      // No frame: the tile waits for its live picture as it is.
    } finally {
      if (this.asked.get(id) === abort) this.asked.delete(id);
    }
  }

  /** Its live picture is there, or its grid has gone (every camera's, without `id`): a frame still on its way is not wanted. */
  stopAsking(id?: string) {
    for (const [asked, abort] of this.asked) {
      if (id !== undefined && asked !== id) continue;
      this.asked.delete(asked);
      abort.abort();
    }
  }

  /** The session has ended: nothing of it stays. */
  clear() {
    this.stopAsking();
    this.change((next) => next.clear());
  }

  /** Changes a copy, tells it if it differs, and gives back the memory of the pictures that went. */
  private change(edit: (next: Map<string, SavedPicture>) => void) {
    const before = get(this.pictures);
    const next = new Map(before);
    edit(next);
    if (next.size === before.size && [...next].every(([id, picture]) => before.get(id) === picture)) return;
    this.pictures.set(next);
    for (const [id, picture] of before) if (next.get(id) !== picture) picture.bitmap.close();
  }
}

/** The page's own: kept while other screens are open, dropped with the session (`SessionRoot`). */
export const savedPictures = new SavedPictures();
