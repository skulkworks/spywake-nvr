// The one camera order: the order every list of cameras uses. With the server's
// `camera_order` item (capability camera.order) the catalog follows it (`orderCatalog` in cameras.ts); without one (an
// older server) it goes by name, as it always did (`catalogOrder`). Groups and each device's saved grid arrangement filter or override it as
// before: they read the catalog in this order. An admin sets it by dragging in Settings → Cameras, which sends the
// whole list (`PUT /camera-order` with If-Match).
//
// The order's version is a hash of the list, compared only for equality (api.md, Viewing and camera order), while the
// save engine orders versions by number. `OrderVersions` gives each item the page learns of a number of its own, in
// the order it learnt of them, and keeps the server's hash for the If-Match.
import type { Item_for_CameraOrder, PutCameraOrder } from '../lib/sw/api';
import type { Result } from '../lib/sw/control';
import type { Item, Outcome, ReplaceAdapter } from './settings/engine';
import { UNCONFIRMED, type RowLine } from './settings/lines';

/**
 * The whole order after `id` was dragged to place `to` among the cameras a list shows (`shown`, a filter of the order,
 * with `id` in it): the camera moves relative to its visible neighbours, just after the one now before it (or just
 * before the first, when it goes first), and every camera the list doesn't show keeps its place.
 */
export function moveCamera(order: readonly string[], shown: readonly string[], id: string, to: number): string[] {
  const others = shown.filter((each) => each !== id);
  const rest = order.filter((each) => each !== id);
  if (!others.length || !order.includes(id)) return [...order];
  const place = Math.max(0, Math.min(to, others.length));
  const at = place === 0 ? rest.indexOf(others[0]) : rest.indexOf(others[place - 1]) + 1;
  if (at < 0) return [...order];
  return [...rest.slice(0, at), id, ...rest.slice(at)];
}

/** The IDs a list shows, in the order, after `id` moved `by` places among them (the grip's ↑ and ↓). */
export function stepCamera(order: readonly string[], shown: readonly string[], id: string, by: -1 | 1): string[] {
  const from = shown.indexOf(id);
  if (from < 0) return [...order];
  return moveCamera(order, shown, id, from + by);
}

/** The order as the engine sees it: one field, the list. */
export type Order = { readonly camera_ids: readonly string[] };

/**
 * Numbers for the order's hashed versions, so the save engine can tell newer from older: each item the page learns of
 * (from the mirror, a read or a write's answer) gets the next number, and the server's hash is kept for its If-Match.
 * The mirror's entry keeps its number while it stays the same entry.
 */
export class OrderVersions {
  private next = 1;
  private readonly hashes = new Map<number, number>();
  private mirrored: { readonly hash: number; readonly ids: readonly string[]; readonly item: Item<Order> } | null = null;

  /** A new item, numbered after every one before it. */
  learn(hash: number, ids: readonly string[]): Item<Order> {
    const version = this.next++;
    this.hashes.set(version, hash);
    return { version, value: { camera_ids: [...ids] } };
  }

  /** The mirror's entry as an item: the same number while it is the same entry, a new one when it changed. */
  fromMirror(hash: number, ids: readonly string[]): Item<Order> {
    const last = this.mirrored;
    if (last && last.hash === hash && sameIds(last.ids, ids)) return last.item;
    const item = this.learn(hash, ids);
    this.mirrored = { hash, ids: [...ids], item };
    return item;
  }

  /** The server's version for a number this page gave out. */
  hash(version: number): number | undefined {
    return this.hashes.get(version);
  }
}

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/** What the order's writer needs from the API client. */
export type OrderClient = {
  cameraOrder(signal?: AbortSignal): Promise<Result<Item_for_CameraOrder>>;
  putCameraOrder(body: PutCameraOrder, match: string, signal?: AbortSignal): Promise<Result<Item_for_CameraOrder>>;
};

/** The order's one field, for the engine's comparisons: the whole list is what a drag touches and depends on. */
const ORDER_FIELD = 'camera_ids';

/** The replace adapter for the camera order (Replace), with `versions` translating its hashes. */
export function orderAdapter(client: OrderClient, versions: OrderVersions,
  mirrored: () => { readonly version: number; readonly ids: readonly string[] } | null): ReplaceAdapter<Order> {
  const item = (result: Result<Item_for_CameraOrder>): Result<Item<Order>> =>
    result.ok ? { ...result, value: versions.learn(result.value.version, result.value.value.camera_ids) } : result;
  return {
    read: async (signal) => item(await client.cameraOrder(signal)),
    write: async (value, version, signal) => {
      const hash = versions.hash(version);
      if (hash === undefined) return { ok: false, kind: 'protocol', message: 'This order’s version isn’t known.' };
      return item(await client.putCameraOrder({ camera_ids: [...value.camera_ids] }, `"${hash}"`, signal));
    },
    target: { key: 'camera-order', href: '/settings/cameras', setting: 'Camera order' },
    mirrorVersion: (version) => versions.hash(version) ?? version,
    fields: (value, key) => (key === ORDER_FIELD ? value.camera_ids : undefined),
    mirrored: () => {
      const entry = mirrored();
      return entry ? versions.fromMirror(entry.version, entry.ids) : null;
    },
  };
}

/** The change a drag makes: the whole list, which it touches and depends on, so a reorder elsewhere is never overwritten. */
export function orderChange(next: readonly string[]) {
  return { fields: [ORDER_FIELD], apply: (): Order => ({ camera_ids: [...next] }) };
}

/**
 * The line a drag leaves under the list, or null when it leaves none (saved, or not
 * sent while the server isn't answering: the banner says that). `name` is the camera that was moved.
 */
export function orderLine(outcome: Outcome<Order>, name: string): RowLine | null {
  switch (outcome.kind) {
    case 'conflict':
    case 'review':
      return { tone: 'slow', text: `The order was changed on another device a moment ago, so moving ${name} wasn’t done. This is the order now.` };
    case 'refused':
      return { tone: 'bad', text: `The server didn’t accept the new order, so ${name} is where it was.` };
    case 'unclear':
      return { tone: 'bad', text: outcome.observed && outcome.observed !== 'gone' ? `${UNCONFIRMED} This is the server’s order now.` : UNCONFIRMED };
    default:
      return null;
  }
}
