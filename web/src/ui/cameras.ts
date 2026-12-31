// What screens read about the cameras: the catalog (names, enabled, state) in the catalog's order, and health,
// footage and zones by ID; for an admin, each camera's version and the removals under way. All come from the session's
// one mirror (session.ts); these are the plain projections of its state.
import type { CameraState, Footage, TextOverlay, Health, Removal, Talking, Zone } from '../lib/sw/api';
import { resources, type MirrorState } from '../lib/sw/mirror';
import { itemIn } from './mirror-items';

export type { CameraState };

/** One camera as the catalog describes it to this user. */
export type CatalogCamera = {
  readonly id: string;
  readonly name: string;
  readonly enabled: boolean;
  readonly textOverlays?: TextOverlay[];
  /**
   * Active (in the grid), Hidden (not in the grid, otherwise as Active) or Disabled (not recording, no video; its old
   * events still listed). A removed camera is not in the catalog at all.
   */
  readonly state: CameraState;
  /** What is taken of its sound: `live` or `off`; absent from an older server, which takes none. */
  readonly sound?: string;
  /** It has a speaker this server can talk through, and that is on; absent otherwise. */
  readonly talk?: true;
};

/** The catalog entry's state; a server that names none (before camera.states) goes by `enabled`. */
export function stateOf(data: { readonly enabled: boolean; readonly state?: CameraState | null }): CameraState {
  const state = data.state;
  return state === 'active' || state === 'hidden' || state === 'disabled' ? state : data.enabled ? 'active' : 'disabled';
}

const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

/**
 * The order without the server's (an older server, before camera.order): by name as a person reads it ("Camera 2"
 * before "Camera 10"), then by ID so equal names keep one order. Such a server gives no order of its own (a snapshot is
 * sorted by ID, a new camera arrives last), and an order that changed with a resnapshot would move tiles.
 */
export function catalogOrder(a: CatalogCamera, b: CatalogCamera): number {
  return byName.compare(a.name, b.name) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/**
 * The catalog in the server's order: cameras the order names in its order, then any it doesn't name (a camera that
 * arrived before its order did) by name. Without an order, by name.
 */
export function orderCatalog(cameras: readonly CatalogCamera[], order: readonly string[] | null): CatalogCamera[] {
  if (!order) return [...cameras].sort(catalogOrder);
  const at = new Map(order.map((id, index) => [id, index] as const));
  return [...cameras].sort((a, b) => {
    const ai = at.get(a.id);
    const bi = at.get(b.id);
    if (ai !== undefined && bi !== undefined) return ai - bi;
    if (ai !== undefined) return -1;
    if (bi !== undefined) return 1;
    return catalogOrder(a, b);
  });
}

/**
 * The catalog in the order every list uses: the server's `camera_order` item when it has one
 * (capability camera.order: each person's own part of the one order), otherwise by name (`catalogOrder`).
 */
export function catalogFrom(state: MirrorState): CatalogCamera[] {
  const cameras = resources(state, 'catalog')
    .map(({ id, resource: { data } }) => ({ id, name: data.name, enabled: data.enabled, state: stateOf(data), ...(data.text_overlays ? { textOverlays: data.text_overlays } : {}), ...(data.sound ? { sound: data.sound } : {}), ...(data.talk ? { talk: true as const } : {}) }));
  return orderCatalog(cameras, cameraOrderFrom(state)?.ids ?? null);
}

/** The `camera_order` item (capability camera.order): its version, a hash compared only for equality, and its IDs. */
export function cameraOrderFrom(state: MirrorState | null): { readonly version: number; readonly ids: readonly string[] } | null {
  const item = itemIn(state, 'camera_order');
  return item && { version: item.version, ids: item.value.camera_ids };
}

/** The same cameras in the same order, each with the same name and settings, camera text included. */
export function sameCatalog(a: readonly CatalogCamera[], b: readonly CatalogCamera[]): boolean {
  return a.length === b.length && a.every((camera, index) => {
    const other = b[index];
    return camera.id === other.id && camera.name === other.name && camera.enabled === other.enabled && camera.state === other.state && camera.sound === other.sound && camera.talk === other.talk
      && JSON.stringify(camera.textOverlays) === JSON.stringify(other.textOverlays);
  });
}

export function healthFrom(state: MirrorState): ReadonlyMap<string, Health> {
  return new Map(resources(state, 'health').map(({ id, resource }) => [id, resource.data]));
}

/** Footage entries by camera ID: for each camera that has footage kept or is recording, what it has. */
export function footageFrom(state: MirrorState): ReadonlyMap<string, Footage> {
  return new Map(resources(state, 'footage').map(({ id, resource }) => [id, resource.data]));
}

/** Zones by zone ID from the mirror: names used in event headlines without a separate request. */
export function zonesFrom(state: MirrorState): ReadonlyMap<string, Zone> {
  return new Map(resources(state, 'zone').map(({ id, resource }) => [id, resource.data]));
}

/** The `removal` entries (admins only): each camera being removed, by its ID. */
export function removalsFrom(state: MirrorState): ReadonlyMap<string, Removal> {
  return new Map(resources(state, 'removal').map(({ id, resource }) => [id, resource.data]));
}

/** Who is talking through a camera now, by its ID: for each camera this person may see live. */
export function talkingFrom(state: MirrorState): ReadonlyMap<string, Talking> {
  return new Map(resources(state, 'talking').map(({ id, resource }) => [id, resource.data]));
}

/** Each camera's version (admins only, from the `camera` entries): what a state change sends as its If-Match. */
export function cameraVersionsFrom(state: MirrorState): ReadonlyMap<string, number> {
  return new Map(resources(state, 'camera').map(({ id, version }) => [id, version]));
}
