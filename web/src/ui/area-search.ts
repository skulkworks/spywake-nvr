// Search an area: the outline drawn on an open camera's picture, what a
// hand does to it, where it is on a zoomed picture, and its words. The apps have the same (`AreaSearch.swift` in
// SpywakeKit), and the tests of both read `shared-fixtures/area-search.json`. Plain TypeScript, no DOM.
import type { IncidentItem, Point } from '../lib/sw/api';
import type { PictureBox } from './picture-gestures';
import { pictureAt, type Zoom } from './picture-zoom';
import { cleaned, inside, moveAll, movePoint, outlineProblem, point } from './settings/polygon';
import { localDaySpan } from './timeline/days';
import { formatDayLabel, formatTime, type LocalDayKey } from './timeline/timezone';
import { SEC_US } from './timeline/units';

/** The capability that gates `area`, `area_us` and GET /movement. */
export const AREA_CAPABILITY = 'incidents.area';

export const AREA_WORDS = {
  button: 'Search an area',
  hint: 'Drag over the part of the picture to search.',
  chip: 'In area',
  stop: 'Stop searching this area',
  saveAsZone: 'Save as Zone',
  otherMovement: 'Other movement',
  noOtherMovement: 'No other movement.',
  movementFailed: 'Movement could not be loaded.',
  tryAgain: 'Try again',
} as const;

/** A search with nothing on any day. `chosen`: the classes the chips keep it to, in the plural. */
export function areaEmptyMessage(chosen: readonly string[]): string {
  if (!chosen.length) return 'No events in this area in the last 30 days.';
  const what = chosen.length === 1 ? chosen[0] : `${chosen.slice(0, -1).join(', ')} or ${chosen[chosen.length - 1]}`;
  return `No ${what} in this area in the last 30 days.`;
}

/**
 * Under Other movement, when the server's record began after the day did; null when it has all of the day. `motion`: it has
 * the plain motion events too, which are all that is known from before the record.
 */
export function recordedSince(fromUs: number | null, day: LocalDayKey, nowUs: number, timeZone: string, motion: boolean): string | null {
  const span = localDaySpan(day, timeZone);
  if (motion) {
    if (fromUs === null || fromUs >= span.endUs) return 'Only motion events';
    return fromUs <= span.startUs ? null : `Only motion events before ${formatTime(fromUs, timeZone)}`;
  }
  if (fromUs === null || fromUs <= span.startUs) return null;
  const label = formatDayLabel(fromUs, nowUs, timeZone);
  const time = formatTime(fromUs, timeZone);
  if (fromUs < span.endUs) return `Recorded since ${time}`;
  return `Recorded since ${label === 'Today' || label === 'Yesterday' ? label.toLowerCase() : label} ${time}`;
}

/** The outline as `area` in a request and as `outline` in an address: four decimals, a fortieth of a pixel at HD. */
export function areaQuery(points: readonly Point[]): string {
  const number = (value: number) => String(Math.round(value * 10_000) / 10_000);
  return points.flatMap((p) => [number(p.x), number(p.y)]).join(',');
}

/** The key of the outline in the address of a camera's page in Settings: its zone editor opens on it. */
export const OUTLINE_KEY = 'outline';

/** An outline from an address, or null for anything that isn't one the server would take. */
export function outlineFrom(raw: string | null | undefined): Point[] | null {
  const parts = raw?.split(',') ?? [];
  if (parts.length < 6 || parts.length % 2 !== 0 || parts.length > 128 || !parts.every((part) => /^\d(\.\d{1,6})?$/.test(part))) return null;
  const points: Point[] = [];
  for (let i = 0; i < parts.length; i += 2) points.push({ x: Number(parts[i]), y: Number(parts[i + 1]) });
  return outlineProblem(points, true) === null ? points : null;
}

/** A search opens an event this long before something reached the area, so one sees it come in. */
export const AREA_LEAD_US = SEC_US;

/** Where an event opens: a moment before something reached the area, not before the event began. */
export function opensAtUs(startUs: number, areaUs: number | null | undefined): number {
  return areaUs == null ? startUs : Math.max(startUs, areaUs - AREA_LEAD_US);
}

/** The same for an incident as the server lists it; undefined without an area. */
export const itemOpensUs = (item: Pick<IncidentItem, 'start_us' | 'area_us'>): number | undefined =>
  item.area_us == null ? undefined : opensAtUs(item.start_us, item.area_us);

/** Whether a search goes on: only on the camera it was drawn on, and while the server and the account allow it. */
export function areaGoesOn(began: string, open: string | null, allowed: boolean): boolean {
  return allowed && open === began;
}

/** How near a press has to be to a corner, in CSS pixels, by what presses: the zone editor's. */
export const AREA_REACH: Readonly<Record<string, number>> = { mouse: 10, pen: 14, touch: 22 };
/** How far a press goes before it draws a box (a zoom selection's), and before it moves a corner or all of the outline, by what presses: a finger's tap is never quite still. */
export const AREA_BOX_SLOP = 12;
export const AREA_CHANGE_SLOP: Readonly<Record<string, number>> = { mouse: 4, pen: 4, touch: 8 };

/** Where the whole picture is, in CSS pixels, and how it is zoomed: what turns a place on the screen into one on it. */
export type PicturePlace = { readonly box: PictureBox; readonly zoom: Zoom };
type At = { readonly x: number; readonly y: number };

/** The point of the picture at a place on the screen: outside 0 to 1 beside the picture. */
export function toPicture({ box, zoom }: PicturePlace, at: At): At {
  return pictureAt(zoom, { x: (at.x - box.left) / box.width, y: (at.y - box.top) / box.height });
}

/** Where a point of the picture is on the screen. */
export function toScreen({ box, zoom }: PicturePlace, p: At): At {
  return { x: box.left + (p.x - zoom.x) * zoom.level * box.width, y: box.top + (p.y - zoom.y) * zoom.level * box.height };
}

/** The box between two points of the picture, clockwise from its top left; null for one the server wouldn't take. */
export function areaBox(from: At, to: At): Point[] | null {
  const a = point(Math.min(from.x, to.x), Math.min(from.y, to.y)), b = point(Math.max(from.x, to.x), Math.max(from.y, to.y));
  const box = [a, { x: b.x, y: a.y }, b, { x: a.x, y: b.y }];
  return outlineProblem(box, true) === null ? box : null;
}

/** The outline with a corner moved, or as it was where its edges would cross, it would be on a neighbour or the outline too small. */
export function moveCorner(points: readonly Point[], index: number, to: At): readonly Point[] {
  const next = movePoint(points, index, { x: to.x, y: to.y });
  return outlineProblem(next, true) === null && cleaned(next).length === next.length ? next : points;
}

export type AreaHold = { readonly takes: 'corner'; readonly index: number } | { readonly takes: 'inside' | 'outside' };

/** What a press at a place on the screen takes hold of. */
export function areaHold(points: readonly Point[] | null, place: PicturePlace, at: At, reach: number): AreaHold {
  if (!points) return { takes: 'outside' };
  let index = -1, nearest = reach;
  points.forEach((p, i) => {
    const corner = toScreen(place, p), distance = Math.hypot(corner.x - at.x, corner.y - at.y);
    if (distance <= nearest) {
      index = i;
      nearest = distance;
    }
  });
  if (index >= 0) return { takes: 'corner', index };
  return { takes: inside(points, toPicture(place, at)) ? 'inside' : 'outside' };
}

export type AreaPointer = At & { readonly id: number; readonly kind: string };

/** What a hand does to the outline, on the same pointer events as `PictureGestures`. */
export class AreaDraw {
  private press: { readonly id: number; readonly from: At; readonly hold: AreaHold; readonly before: readonly Point[] | null; moved: boolean } | null = null;

  constructor(private readonly host: {
    /** Where the picture is now, or null while there is none. */
    place(): PicturePlace | null;
    points(): readonly Point[] | null;
    /** What to draw: while a hand is at it, and as it was when that comes to nothing. */
    show(points: readonly Point[] | null): void;
    /** The hand let go of an outline it changed: it is searched for. */
    done(points: readonly Point[]): void;
  }) {}

  /** The outline is being drawn or changed: past the slop, not merely pressed. */
  get dragging(): boolean {
    return this.press?.moved ?? false;
  }

  /** `alone`: no other finger is on the picture. With one it is a pinch, also when that one stayed down from the last. */
  down(p: AreaPointer, alone = true): boolean {
    const place = this.host.place();
    if (this.press || !alone) {
      this.putBack();
      return false;
    }
    if (!place) return false;
    const before = this.host.points();
    this.press = { id: p.id, from: { x: p.x, y: p.y }, hold: areaHold(before, place, p, AREA_REACH[p.kind] ?? AREA_REACH.mouse), before, moved: false };
    return true;
  }

  move(p: AreaPointer): void {
    const press = this.press, place = this.host.place();
    if (!press || press.id !== p.id || !place) return;
    const { hold, before, from } = press;
    if (!press.moved && Math.hypot(p.x - from.x, p.y - from.y) <= (hold.takes === 'outside' ? AREA_BOX_SLOP : AREA_CHANGE_SLOP[p.kind] ?? AREA_CHANGE_SLOP.mouse)) return;
    press.moved = true;
    const at = toPicture(place, p), start = toPicture(place, from);
    const dx = at.x - start.x, dy = at.y - start.y;
    if (hold.takes === 'outside') this.host.show(areaBox(start, at));
    // By as much as the hand moves: a corner taken hold of beside its middle doesn't jump under the finger.
    else if (hold.takes === 'corner') this.host.show(moveCorner(this.host.points()!, hold.index, { x: before![hold.index].x + dx, y: before![hold.index].y + dy }));
    else this.host.show(moveAll(before!, dx, dy));
  }

  /** True when the press was a drag: then it is no tap. */
  up(p: AreaPointer): boolean {
    this.move(p);
    const press = this.press;
    if (!press || press.id !== p.id) return false;
    this.press = null;
    if (!press.moved) return false;
    const points = this.host.points();
    if (points) this.host.done(points);
    // Too small for a box: the outline from before stays.
    else this.host.show(press.before);
    return true;
  }

  /** The press is taken away (`id` absent: whatever there is): the outline is as it was. Whether one was being changed. */
  putBack(id?: number): boolean {
    const press = this.press;
    if (!press || (id !== undefined && press.id !== id)) return false;
    this.press = null;
    if (press.moved) this.host.show(press.before);
    return press.moved;
  }
}
