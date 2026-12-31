// The zones and masks editor's writes over the save engine. A zone and a
// mask are one kind of value here, an **area**: a name and an outline on one camera, with a zone's classes or a mask's
// `applies_to`. A new one is a create (`If-None-Match: *` with one client-chosen ID for the whole attempt, so saving
// again after no answer never makes a second); an edit is a form (`FormDraft`) sent whole with If-Match of the version
// the editor opened, and a 412 always goes to review, never sent again by itself.
import type { Item_for_Mask, Item_for_Zone, Mask, MaskAppliesTo, Point, PutMask, PutZone } from '../../lib/sw/api';
import type { Precondition, Result } from '../../lib/sw/control';
import { create, sameValue, type ActionOutcome, type EngineContext, type Item, type ReplaceAdapter } from './engine';
import { pathField } from './fields';
import { cleaned } from './polygon';

export type AreaKind = 'zone' | 'mask';

/** The server capability for zones watching for left and removed objects. */
export const LEFT_OBJECTS_CAPABILITY = 'incidents.left_objects';

/** A zone or a mask as the editor holds it. `classes` and `left_objects` are a zone's (`left_objects` absent on older servers), `applies_to` a mask's. */
export type Area = {
  readonly camera_id: string;
  readonly name: string;
  readonly polygon: readonly Point[];
  readonly classes?: readonly number[];
  readonly left_objects?: boolean;
  readonly applies_to?: MaskAppliesTo;
};

/** What the editor's writes need from the API client. */
export type AreaClient = {
  zone(id: string, signal?: AbortSignal): Promise<Result<Item_for_Zone>>;
  putZone(id: string, body: PutZone, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Zone>>;
  mask(id: string, signal?: AbortSignal): Promise<Result<Item_for_Mask>>;
  putMask(id: string, body: PutMask, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Mask>>;
};

/** The fields the editor edits and a review compares, by kind. */
export const AREA_FIELDS: Readonly<Record<AreaKind, readonly string[]>> = {
  zone: ['name', 'polygon', 'classes', 'left_objects'],
  mask: ['name', 'polygon', 'applies_to'],
};

/** An area value as the server gave it, with a zone's missing `classes` as none (any), keeping `left_objects` only when present. */
export function areaOf(kind: AreaKind, value: Area): Area {
  return kind === 'zone'
    ? {
      camera_id: value.camera_id,
      name: value.name,
      polygon: value.polygon,
      classes: value.classes ?? [],
      ...(value.left_objects !== undefined ? { left_objects: value.left_objects } : {}),
    }
    : { camera_id: value.camera_id, name: value.name, polygon: value.polygon, applies_to: (value as Mask).applies_to };
}

/** The PUT body: the area's whole writable value (its camera never changes). */
export function areaPut(kind: AreaKind, value: Area): PutZone | PutMask {
  const polygon = value.polygon.map((p) => ({ x: p.x, y: p.y }));
  return kind === 'zone'
    ? {
      camera_id: value.camera_id,
      name: value.name.trim(),
      polygon,
      classes: [...(value.classes ?? [])],
      ...(value.left_objects !== undefined ? { left_objects: value.left_objects } : {}),
    }
    : { camera_id: value.camera_id, name: value.name.trim(), polygon, applies_to: value.applies_to ?? 'motion' };
}

/** Whether two areas are the same as the server keeps them: names trimmed, outlines cleaned (`cleaned`), and a zone's absent `left_objects` equal to `false`. */
export function sameArea(kind: AreaKind, a: Area, b: Area): boolean {
  const kept = (value: Area) => {
    const put = areaPut(kind, { ...value, polygon: cleaned(value.polygon) });
    return kind === 'zone' ? { ...put, left_objects: Boolean((put as PutZone).left_objects) } : put;
  };
  return sameValue(kept(a), kept(b));
}

/**
 * What an unclear save turns out to be, from what the server has (`observed`, from the read after it or a later one):
 * `saved` when it has what was sent (as it keeps it), `gone` when the item isn't there, `different` when it has
 * something else, `unknown` while it couldn't be read.
 */
export function unclearSettled(kind: AreaKind, observed: Item<Area> | 'gone' | null, sent: Area): 'saved' | 'gone' | 'different' | 'unknown' {
  if (observed === null) return 'unknown';
  if (observed === 'gone') return 'gone';
  return sameArea(kind, observed.value, sent) ? 'saved' : 'different';
}

/** Sets one of the editor's fields on an area (the `FormDraft` setter). */
export function setAreaField(value: Area, key: string, field: unknown): Area {
  return { ...value, [key]: field };
}

export const areaField = pathField as (value: Area, key: string) => unknown;

function itemOf(kind: AreaKind, result: Result<Item_for_Zone | Item_for_Mask>): Result<Item<Area>> {
  return result.ok ? { ...result, value: { version: result.value.version, value: areaOf(kind, result.value.value) } } : result;
}

function get(client: AreaClient, kind: AreaKind, id: string, signal?: AbortSignal) {
  return kind === 'zone' ? client.zone(id, signal) : client.mask(id, signal);
}

function put(client: AreaClient, kind: AreaKind, id: string, value: Area, condition: Precondition, signal?: AbortSignal) {
  return kind === 'zone'
    ? client.putZone(id, areaPut('zone', value) as PutZone, condition, signal)
    : client.putMask(id, areaPut('mask', value) as PutMask, condition, signal);
}

export function areaTarget(kind: AreaKind, id: string, cameraId: string, name?: string) {
  return { key: `${kind}/${id}`, href: `/settings/cameras/${cameraId}`, setting: kind === 'zone' ? 'Zone' : 'Mask', name };
}

/** The replace adapter for one zone or mask (4.6 Replace and Delete's reads): the mirror's item when it has one. */
export function areaAdapter(client: AreaClient, kind: AreaKind, id: string, mirrored: () => Item<Area> | null,
  known = mirrored()?.value): ReplaceAdapter<Area> {
  return {
    target: known ? areaTarget(kind, id, known.camera_id, known.name) : undefined,
    read: async (signal) => itemOf(kind, await get(client, kind, id, signal)),
    write: async (value, version, signal) => itemOf(kind, await put(client, kind, id, value, { match: `"${version}"` }, signal)),
    fields: areaField,
    mirrored,
  };
}

/**
 * Creates a zone or mask under `id` (4.6 Create): `If-None-Match: *`. A 412 means the ID exists (this attempt's own
 * earlier send went through), and an unclear outcome shows what the server has under that ID.
 */
export function createArea(context: EngineContext, client: AreaClient, kind: AreaKind, id: string, value: Area): Promise<ActionOutcome<Item<Area>>> {
  return create(context, {
    target: areaTarget(kind, id, value.camera_id, value.name),
    confirms: (found: Area) => sameArea(kind, found, value),
    put: async (signal) => itemOf(kind, await put(client, kind, id, value, { create: true }, signal)),
    read: async (signal) => itemOf(kind, await get(client, kind, id, signal)),
  });
}
