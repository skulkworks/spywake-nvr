// The selected event in the camera screen's address (`/camera/<id>?ev=<incident>`), so a row in the events browser on a phone opens the camera view at its event and a reload or a shared link opens it again. Plain TypeScript.
import type { RowSpan, SavePick } from './camera-save';
import type { IncidentItem } from '../lib/sw/api';
import { itemOpensUs } from './area-search';
import { isLeftObjectKind } from './events/filter';
import { formatRoute, isValidSegment, type Route } from './router';
import type { EventClass, TimelineEvent } from './timeline/events';

/** The event the address asks this camera's screen to open, or null. */
export function eventInRoute(route: Route, cameraId: string): string | null {
  return route.screen === 'camera' && route.id === cameraId ? route.query.ev ?? null : null;
}

/**
 * Whether the address's event was opened from a row of a list (`pick=row`: a row tapped in the events browser on a
 * phone, "Open camera ›" from the player's header), which Save event saves whole.
 */
export function rowPickInRoute(route: Route, cameraId: string): boolean {
  return eventInRoute(route, cameraId) !== null && route.screen === 'camera' && route.query.pick === 'row';
}

/**
 * The address with `ev` set to `eventId` (or taken out for null) and `pick=row` while it was picked as a row (taken
 * out for anything else: a clip, another event, none), everything else kept; null when it would not change or the
 * route is not this camera's.
 */
export function addressWithEvent(route: Route, cameraId: string, eventId: string | null, row = false): string | null {
  if (route.screen !== 'camera' || route.id !== cameraId || !isValidSegment(route.id)) return null;
  const pick = eventId !== null && row ? 'row' : undefined;
  if ((route.query.ev ?? null) === eventId && route.query.pick === pick) return null;
  const query = { ...route.query };
  if (eventId !== null && isValidSegment(eventId)) query.ev = eventId;
  else delete query.ev;
  if (pick && query.ev) query.pick = pick;
  else delete query.pick;
  return formatRoute({ ...route, query });
}

/**
 * The camera view at an event with the panel up: where a row opens on a phone, or from the player's header
 * (`/camera/<id>?ev=<incident>&pick=row&panel=1`; `pick` only for a row).
 */
export function cameraEventAddress(cameraId: string, eventId: string, pick?: 'row'): string | null {
  if (!isValidSegment(cameraId) || !isValidSegment(eventId)) return null;
  return formatRoute({ screen: 'camera', id: cameraId, query: { ev: eventId, ...(pick ? { pick } : {}), panel: true } });
}

/**
 * How the screen picks the event the address names: as a row when it was opened from one (its row from the camera's
 * list when the list holds it yet, else taken once it does), else as a clip on its own.
 */
export function linkedPick(route: Route, cameraId: string, target: EventTarget, rows: readonly RowSpan[]): SavePick {
  if (!rowPickInRoute(route, cameraId)) return { kind: 'clip', id: target.id, target };
  return { kind: 'row', id: target.id, row: rows.find((row) => row.members.some((member) => member.id === target.id)) ?? null };
}

/** What the screen opens an event from: a row, a mark, the address or the events browser. */
export type EventTarget = {
  readonly id: string;
  readonly startUs: number;
  readonly endUs: number | null;
  readonly active?: boolean;
  /** The start of the row the event belongs to, when it is a later clip of a grouped row: the timeline fits from it. */
  readonly rowStartUs?: number;
  /** An object left behind or taken away: the timeline shows the moment, not the hours it stayed. */
  readonly leftObject?: boolean;
  /** What it was, where that is known as it opens: its colour on the play bar until the timeline has it. */
  readonly classes?: readonly EventClass[];
  /** Where it opens in an area search, a moment before it reached the area; absent, at its start. */
  readonly opensUs?: number;
};

type Incident = { readonly id: string; readonly start_us: number; readonly end_us?: number | null; readonly kind?: IncidentItem['kind']; readonly area_us?: IncidentItem['area_us'] };

/** An incident as the screen opens it: at its first picture, up to its end, or open-ended while active. */
export function eventTarget(item: Incident): EventTarget {
  const endUs = item.end_us ?? null;
  const opensUs = itemOpensUs(item);
  return { id: item.id, startUs: item.start_us, endUs, active: endUs === null, ...(opensUs === undefined ? {} : { opensUs }), ...(item.kind && isLeftObjectKind(item.kind) ? { leftObject: true } : {}) };
}

/** An event of the timeline, or a stop of [ and ], as the screen opens it. */
export function markTarget(event: TimelineEvent): EventTarget {
  return { ...event, ...(event.classes.includes('left_object') ? { leftObject: true } : {}) };
}

/**
 * An incident opened from the row that holds it (a grouped row holds several): at the incident's first picture, with
 * the row's start and end, so the timeline fits the whole row and an active row stays open-ended. Without a row, the
 * incident alone.
 */
export function rowTarget(
  item: Incident,
  row: { readonly startUs: number; readonly endUs: number | null; readonly active: boolean } | null,
): EventTarget {
  if (!row) return eventTarget(item);
  return { ...eventTarget(item), endUs: row.endUs, active: row.active, rowStartUs: row.startUs };
}

/** How much of an object left behind or taken away the timeline shows. */
export const LEFT_OBJECT_US = 60_000_000;

/**
 * The bounds of the row the selected incident belongs to, for fitting the timeline to it once they are known: the
 * embedding events browser's, when it names the same incident, else the row of the camera's own list that holds it.
 * Null when neither knows it yet.
 */
export function rowBoundsFor(
  selectedId: string | null,
  embedded: EventTarget | null | undefined,
  rows: readonly { readonly members: readonly { readonly id: string }[]; readonly startUs: number; readonly endUs: number | null; readonly active: boolean }[],
): { startUs: number; endUs: number | null; active: boolean } | null {
  if (selectedId === null) return null;
  if (embedded && embedded.id === selectedId) {
    return { startUs: Math.min(embedded.rowStartUs ?? embedded.startUs, embedded.startUs), endUs: embedded.endUs, active: embedded.active ?? false };
  }
  const row = rows.find((candidate) => candidate.members.some((member) => member.id === selectedId));
  return row ? { startUs: row.startUs, endUs: row.endUs, active: row.active } : null;
}

/**
 * The row bounds an explicit pick fits the timeline to, as known at that moment: the row's own when the pick came from
 * a row (`rowStartUs` is set), else the row of the camera's list that holds the incident (a mark of a grouped clip),
 * else the incident alone.
 */
export function pickBounds(
  target: EventTarget,
  rows: readonly { readonly members: readonly { readonly id: string }[]; readonly startUs: number; readonly endUs: number | null; readonly active: boolean }[],
): { startUs: number; endUs: number | null; active: boolean } {
  if (target.rowStartUs === undefined) {
    const row = rows.find((candidate) => candidate.members.some((member) => member.id === target.id));
    if (row) return { startUs: row.startUs, endUs: row.endUs, active: row.active };
  }
  return { startUs: Math.min(target.rowStartUs ?? target.startUs, target.startUs), endUs: target.endUs, active: target.active ?? false };
}
