// Where Settings → Storage gets its data:
// - the storage locations, cameras, presets and defaults from the admin mirror;
// - the server's sampled figures from `GET /status`, which no mirror carries: one feed per session, read while
//   something in Settings watches it (the sidebar's dot or the page), every `STATUS_POLL_MS`. It reads only while this
//   person is an admin with access current, the server answers and the page is visible; losing any of them cancels a
//   read in flight. A 403 asks the session to check access. An answer from another sign-in is never shown: the figures
//   are cleared when the feed starts again and when access is lost, and a read gets `STATUS_DEADLINE_MS` before the
//   next poll is scheduled without it.
// - `/server-settings` (capability server.settings), read by the page when it opens and when the server answers again,
//   since the cap changes while the server runs and nothing announces it.
// - The write adapter for one location (`/storage/{id}`): `purpose` and `reserve_bytes` are always sent, as the API
//   requires them on every PUT.
import { derived, get, readable, type Readable } from 'svelte/store';
import type { Camera, Item_for_Storage, PutStorage, Status, Storage } from '../../lib/sw/api';
import type { MirrorState } from '../../lib/sw/mirror';
import { versionTag, type Precondition, type Result } from '../../lib/sw/control';
import { itemsIn } from '../mirror-items';
import type { SessionStore } from '../session';
import type { Change, Item, ReplaceAdapter } from './engine';
import { pathField } from './fields';
import type { Attention } from './sections';
import { storageAttention, type CameraAt, type Location } from './storage';

/** How often `/status` is read while it is watched. The server samples it every second. */
export const STATUS_POLL_MS = 5_000;
/** How long one `/status` read may take before it is given up and the next poll scheduled. */
export const STATUS_DEADLINE_MS = 10_000;

/** What the feed knows: the last `/status` answer (null before one), and whether the last read failed. */
export type StatusFigures = { readonly status: Status | null; readonly failed: boolean };

const NOTHING: StatusFigures = { status: null, failed: false };
const feeds = new WeakMap<SessionStore, Readable<StatusFigures> & { refresh(): void }>();

type Visibility = EventTarget & { readonly visibilityState: string };
type StatusFeedOptions = { readonly pollMs?: number; readonly visibility?: Visibility | null };

/** The session's `/status` feed, shared by Storage's sidebar dot and its page. */
export function statusFeedFor(session: SessionStore, options: StatusFeedOptions = {}): Readable<StatusFigures> & { refresh(): void } {
  const knownFeed = feeds.get(session);
  if (knownFeed) return knownFeed;
  const pollMs = options.pollMs ?? STATUS_POLL_MS;
  const visibility = options.visibility === undefined ? (typeof document === 'undefined' ? null : document) : options.visibility;
  let refreshNow: (() => void) | null = null;

  const store = readable<StatusFigures>(NOTHING, (set) => {
    let current = NOTHING;
    const publish = (next: StatusFigures) => {
      current = next;
      set(next);
    };
    // Starting again (a new subscriber after the last left, perhaps another sign-in) starts from nothing known.
    publish(NOTHING);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let deadline: ReturnType<typeof setTimeout> | undefined;
    let out: AbortController | null = null;
    let run = 0;
    let generation: number | null = null;
    let was = false;

    const allowed = () => session.signInGeneration() !== null && get(session.recorder)?.session.role === 'admin' && get(session.access) === 'current';
    const visible = () => (visibility?.visibilityState ?? 'visible') === 'visible';
    const active = () => allowed() && !get(session.connection).down && visible();

    const halt = () => {
      clearTimeout(timer);
      clearTimeout(deadline);
      timer = undefined;
      run++;
      out?.abort();
      out = null;
    };

    function read() {
      clearTimeout(timer);
      if (!active()) {
        halt();
        return;
      }
      const mine = ++run;
      const asked = session.signInGeneration();
      out?.abort();
      const controller = new AbortController();
      out = controller;
      const stillAsked = () => mine === run && !controller.signal.aborted && session.signInGeneration() === asked;
      clearTimeout(deadline);
      deadline = setTimeout(() => {
        if (!stillAsked()) return;
        // No answer in time: given up, and the next poll asks again.
        controller.abort();
        out = null;
        publish({ ...current, failed: true });
        timer = setTimeout(read, pollMs);
      }, STATUS_DEADLINE_MS);
      void session.client.status(controller.signal).then((result: Result<Status>) => {
        if (!stillAsked()) return;
        clearTimeout(deadline);
        out = null;
        if (!result.ok && result.kind === 'api' && result.status === 403) {
          halt();
          publish({ ...current, failed: true });
          void session.checkAccess();
          return;
        }
        publish(result.ok ? { status: result.value, failed: false } : { ...current, failed: true });
        timer = setTimeout(read, pollMs);
      });
    }
    refreshNow = () => { if (active()) read(); };

    // The sign-in (its generation: another one starts afresh, empty), its access, the event socket and visibility.
    const follow = () => {
      const next = allowed() ? session.signInGeneration() : null;
      if (next !== null && generation !== null && next !== generation) {
        halt();
        was = false;
        publish(NOTHING);
      }
      if (next !== null) generation = next;
      // Access lost (signed out, demoted, being checked): nothing of the figures stays on screen.
      if (!allowed() && current !== NOTHING) publish(NOTHING);
      const now = active();
      if (now && !was) read();
      if (!now && was) halt();
      was = now;
    };
    const stops = [
      session.subscribe(follow),
      session.recorder.subscribe(follow),
      session.access.subscribe(follow),
      session.connection.subscribe(follow),
    ];
    const onVisibility = () => follow();
    visibility?.addEventListener('visibilitychange', onVisibility);
    return () => {
      halt();
      refreshNow = null;
      visibility?.removeEventListener('visibilitychange', onVisibility);
      for (const stop of stops) stop();
    };
  });

  const feed = { subscribe: store.subscribe, refresh: () => refreshNow?.() };
  feeds.set(session, feed);
  return feed;
}

// --- The mirror's items ---------------------------------------------------------------------------------------------

const byName = (a: Location, b: Location) => a.item.value.name.localeCompare(b.item.value.name, 'en-GB') || a.id.localeCompare(b.id);

/** The storage locations in the mirror (admin only: their paths are), by name. */
export function storageLocations(state: MirrorState | null): Location[] {
  return [...itemsIn(state, 'storage')].map(([id, item]) => ({ id, item })).sort(byName);
}

/** The cameras in the catalog's order, each with its admin item (for its policy), for "who records here". */
export function camerasFor(items: ReadonlyMap<string, Camera>, catalog: readonly { readonly id: string; readonly name: string; readonly state: string }[] | null): CameraAt[] {
  return (catalog ?? []).map((camera) => ({ name: camera.name, disabled: camera.state === 'disabled', camera: items.get(camera.id) ?? null }));
}

/** Storage's attention in the sidebar from `/status`. */
export function storageAttentionFor(session: SessionStore): Readable<Attention> {
  return derived([statusFeedFor(session), session.entries], ([figures, entries]) => storageAttention(figures.status, storageLocations(entries)));
}

// --- Writes ----------------------------------------------------------------------------------------------------------

/** What the location writes need from the API client (`Control`). */
export type StorageClient = {
  storage(id: string, signal?: AbortSignal): Promise<Result<Item_for_Storage>>;
  putStorage(id: string, body: PutStorage, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Storage>>;
  deleteStorage(id: string, match: string, signal?: AbortSignal): Promise<Result<unknown>>;
};

const itemOf = (result: Result<Item_for_Storage>): Result<Item<Storage>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

/** The PUT for a location: its four fields, `purpose` and `reserve_bytes` always among them. */
export function storagePut(value: Storage): PutStorage {
  return { name: value.name, directory: value.directory, purpose: value.purpose, reserve_bytes: value.reserve_bytes };
}

/** The replace and delete adapter for one location. `mirrored` is the mirror's item, which a 412 uses when newer. */
export function storageAdapter(client: StorageClient, id: string, mirrored: () => Item<Storage> | null): ReplaceAdapter<Storage> {
  return {
    target: { key: `storage/${id}`, href: '/settings/storage', setting: 'Storage location', name: mirrored()?.value.name },
    read: async (signal) => itemOf(await client.storage(id, signal)),
    write: async (value, version, signal) => itemOf(await client.putStorage(id, storagePut(value), { match: versionTag(version) }, signal)),
    remove: (version, signal) => client.deleteStorage(id, versionTag(version), signal),
    fields: (value, key) => pathField(value, key),
    mirrored,
  };
}

/** Keep free, saved at once from its field. */
export function reserveChange(bytes: number): Change<Storage> {
  return { fields: ['reserve_bytes'], apply: (value) => ({ ...value, reserve_bytes: bytes }) };
}
