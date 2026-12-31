// The filters every events screen shares (cameras, classes, kinds, zones), how they become query parameters, and how an incident from the mirror is matched against them the way the server matches a stored one. Plain TypeScript.
import type { IncidentItem, Info, TrackClass } from '../../lib/sw/api';
import { localDayKeyOf, type LocalDate, type LocalDayKey } from '../timeline/timezone';

/** The capability that gates every incident request and the mirror's incident kind. */
const ANALYSIS_CAPABILITY = 'analysis.v1';

/** The capability that lets zones watch for left and removed objects. */
export const LEFT_OBJECTS_CAPABILITY = 'incidents.left_objects';

/** Whether an incident kind is a left or removed object. */
export function isLeftObjectKind(kind: string): boolean {
  return kind === 'left_object' || kind === 'object_removed';
}

/** Whether the server's `/info` advertises analysis; false for no information at all. */
export function analysisAvailable(info: Pick<Info, 'capabilities'> | null | undefined): boolean {
  return info?.capabilities.includes(ANALYSIS_CAPABILITY) ?? false;
}

/**
 * Filters as the contract has them. An empty or absent list means no filter on that field: all permitted cameras, every class, every zone, and for kinds the server's default (object and motion). Plain motion is the `motion` kind: the screen decides whether to list it, and says so here.
 */
export type IncidentFilter = {
  readonly cameras?: readonly string[];
  readonly classes?: readonly number[];
  readonly kinds?: readonly string[];
  readonly zones?: readonly string[];
  /**
   * With `classes`: what the camera reported itself is listed beside them. Such an event has no class, and the server asks for both a kind and a class, so it is asked for the kinds alone and the classes are kept to on this side.
   */
  readonly cameraToo?: boolean;
  /**
   * Cameras whose incidents are left out on this side, never sent: the cameras that left the catalog during this
   * sign-in. The server no longer lists a removed camera's incidents, but rows and
   * counts already loaded still hold them; naming them here makes a different filter, so the counts are asked for
   * again, and leaves them out of every row at once (`narrowedByRemoval`).
   */
  readonly removed?: readonly string[];
  /**
   * An outline on the one camera's picture, as the request has it (`areaQuery`): only what reached it. The server alone
   * can tell, and says so with `area_us` on each incident; one from the mirror never has that.
   */
  readonly area?: string;
};

/** A filter with every list sorted and without repeats, so two filters that mean the same compare equal. */
export type NormalFilter = {
  readonly cameras: readonly string[];
  readonly classes: readonly number[];
  readonly kinds: readonly string[];
  readonly zones: readonly string[];
  readonly removed: readonly string[];
  readonly cameraToo?: true;
  readonly area?: string;
};

/** The kinds the server lists when `kinds` is absent. */
export const DEFAULT_KINDS: readonly string[] = ['motion', 'object'];

/** Object incidents plus left and removed objects, in sorted order. */
export const OBJECT_AND_LEFT_KINDS: readonly string[] = ['left_object', 'object', 'object_removed'];

/** All event kinds listed when plain motion is shown too, in sorted order. */
export const ALL_EVENT_KINDS: readonly string[] = ['left_object', 'motion', 'object', 'object_removed'];

const sortedUnique = <T extends string | number>(values: readonly T[] | undefined): readonly T[] =>
  [...new Set(values ?? [])].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));

export function normalizeFilter(filter: IncidentFilter): NormalFilter {
  return {
    cameras: sortedUnique(filter.cameras),
    classes: sortedUnique(filter.classes),
    kinds: sortedUnique(filter.kinds),
    zones: sortedUnique(filter.zones),
    removed: sortedUnique(filter.removed),
    ...(filter.cameraToo && filter.classes?.length ? { cameraToo: true } : {}),
    ...(filter.area ? { area: filter.area } : {}),
  };
}

/** One string per distinct filter: the key of every cache in this folder. */
export function filterKey(filter: IncidentFilter): string {
  const f = normalizeFilter(filter);
  const key = `c=${f.cameras.join(',')};k=${f.classes.join(',')};n=${f.kinds.join(',')};z=${f.zones.join(',')}${f.cameraToo ? ';o' : ''}${f.area ? `;a=${f.area}` : ''}`;
  return f.removed.length ? `${key};r=${f.removed.join(',')}` : key;
}

/**
 * Whether `next` is `previous` with only more cameras left out (a camera left the catalog): the rows already loaded
 * for `previous` are still right for `next` once that camera's are taken out, so a list keeps them, its extent and its
 * place instead of starting again.
 */
export function narrowedByRemoval(previous: IncidentFilter, next: IncidentFilter): boolean {
  const a = normalizeFilter(previous);
  const b = normalizeFilter(next);
  const same = (x: readonly (string | number)[], y: readonly (string | number)[]) => x.length === y.length && x.every((v, i) => v === y[i]);
  return same(a.cameras, b.cameras) && same(a.classes, b.classes) && same(a.kinds, b.kinds) && same(a.zones, b.zones) && a.cameraToo === b.cameraToo && a.area === b.area &&
    b.removed.length > a.removed.length && a.removed.every((id) => b.removed.includes(id));
}

/** The filter's query parameters, absent where the filter has none (cameras, classes, zones, kinds, area, in that order). */
export function filterParams(filter: IncidentFilter): {
  cameras?: string;
  classes?: string;
  zones?: string;
  kinds?: string;
  area?: string;
} {
  const f = normalizeFilter(filter);
  const params: ReturnType<typeof filterParams> = {};
  if (f.cameras.length) params.cameras = f.cameras.join(',');
  if (f.classes.length && !f.cameraToo) params.classes = f.classes.join(',');
  if (f.zones.length) params.zones = f.zones.join(',');
  if (f.kinds.length) params.kinds = f.kinds.join(',');
  if (f.area) params.area = f.area;
  return params;
}

/** The class each code belongs to, from `/info.classes`. */
export type ClassParents = ReadonlyMap<number, number | null>;

export function classParents(classes: readonly TrackClass[] | null | undefined): ClassParents {
  const parents = new Map<number, number | null>();
  for (const entry of classes ?? []) parents.set(entry.code, entry.parent ?? null);
  return parents;
}

/** The top-level class of a code: its parent from `/info.classes`, or by the contract's rule (parent × 100 + n) for a code `/info` does not list. */
export function topClass(code: number, parents: ClassParents): number {
  const parent = parents.get(code);
  if (parent != null) return parent;
  if (parent === null) return code;
  return code >= 100 ? Math.floor(code / 100) : code;
}

/** The riders' classes, cyclist and motorcyclist: kinds of person that count as vehicles too. */
const RIDERS: readonly number[] = [101, 102];
const VEHICLE = 2;

/** Whether a class counts under Vehicles: a vehicle, any kind of vehicle, or a rider (`counted_under` in the server's `sw_geom`). */
export function countsAsVehicle(code: number, parents: ClassParents): boolean {
  return topClass(code, parents) === VEHICLE || RIDERS.includes(code);
}

/**
 * Whether an incident passes the filter, by the server's rules: its camera is one of `cameras`; its kind is one of `kinds` (object or motion when none); one of its classes is a chosen class or counts under a chosen top-level class (a parent matches its species, a species only itself, and Vehicles matches riders as People does); one of its zones is a chosen zone; with an area, the server said when it was reached.
 */
export function matchesFilter(incident: IncidentItem, filter: NormalFilter, parents: ClassParents): boolean {
  if (filter.cameras.length && !filter.cameras.includes(incident.camera_id)) return false;
  if (filter.removed.length && filter.removed.includes(incident.camera_id)) return false;
  const kinds = filter.kinds.length ? filter.kinds : DEFAULT_KINDS;
  if (!kinds.includes(incident.kind)) return false;
  if (filter.classes.length && !(filter.cameraToo && incident.kind === 'camera')) {
    let any = false;
    for (const code of incident.classes) {
      if (filter.classes.includes(code)) { any = true; break; }
      const top = topClass(code, parents);
      if (top !== code && filter.classes.includes(top)) { any = true; break; }
      if (filter.classes.includes(VEHICLE) && countsAsVehicle(code, parents)) { any = true; break; }
    }
    if (!any) return false;
  }
  if (filter.area && incident.area_us == null) return false;
  if (filter.zones.length && !incident.zone_ids.some((zone) => filter.zones.includes(zone))) return false;
  return true;
}

/**
 * The local day an incident belongs to: the day its `start_us` falls in, in the server's zone. This is the day `GET /activity/days` counts it on ("incidents starting that day"), so an incident from 23:58 to 00:03 is listed and counted on the day it started, and only there.
 */
export function incidentDay(incident: Pick<IncidentItem, 'start_us'>, timeZone: string): LocalDayKey {
  return localDayKeyOf(incident.start_us, timeZone);
}

/** Newest first by `start_us`, then by ID descending. The ID is only the client's own tie-break for a stable order: the server breaks ties by its internal row order, which the client does not see. */
export function newestFirst(a: Pick<IncidentItem, 'start_us' | 'id'>, b: Pick<IncidentItem, 'start_us' | 'id'>): number {
  return b.start_us - a.start_us || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0);
}

/** Whether two lists hold the same values in the same order; an absent one is empty. */
export function sameList<T>(a: readonly T[] | undefined, b: readonly T[] | undefined): boolean {
  if (a === b) return true;
  const n = a?.length ?? 0;
  if (n !== (b?.length ?? 0)) return false;
  for (let i = 0; i < n; i++) if (a![i] !== b![i]) return false;
  return true;
}

/** Whether two filters are written alike. */
export function sameFilter(a: IncidentFilter, b: IncidentFilter): boolean {
  return a === b || (sameList(a.cameras, b.cameras) && sameList(a.classes, b.classes) &&
    sameList(a.kinds, b.kinds) && sameList(a.zones, b.zones) && sameList(a.removed, b.removed) && !!a.cameraToo === !!b.cameraToo && (a.area ?? '') === (b.area ?? ''));
}

/** A day's key as its calendar date. */
export function dateOf(key: LocalDayKey): LocalDate {
  const [year, month, day] = key.split('-').map(Number);
  return { year, month, day };
}
