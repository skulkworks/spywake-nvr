// The events browser's filters and day strip ("Day strip" and "Compound filters"):
// what the address says (`/events?days=…&classes=…&cams=…`), what it means (the days listed, the incident filter
// sent to the server), how a click or a key changes it, and what each strip tile and the summary show. Plain
// TypeScript, no Svelte or DOM.
import type { ActivityDay, CameraState, Health, IncidentItem, TrackClass } from '../../lib/sw/api';
import type { EventsQuery, RouteChange } from '../router';
import { localDaySpan } from '../timeline/days';
import type { PlainMotionSetting } from '../timeline/events';
import { addCalendarDays, diffCalendarDays, formatDayLabel, localDateKey, type LocalDayKey } from '../timeline/timezone';
import { ALL_EVENT_KINDS, classParents, dateOf, incidentDay, OBJECT_AND_LEFT_KINDS, topClass, type IncidentFilter } from './filter';
import { daysEndingWith } from './history';
import { rowIndexOf, type EventRow, type EventTag } from './list-model';
import { capital, namesText } from '../words';

/** The days the browser reaches back: today and the 29 before it ("All · 30 days"). */
export const BROWSER_DAYS = 30;
/** Day tiles in the strip at once on a wide screen; the arrows page by this many. */
const STRIP_DAYS = 7;
/** Rows asked for per page of the list. */
export const BROWSER_PAGE_ROWS = 100;

/**
 * The class chips: the address's slug, the contract's code, the chip's words and the key that toggles it. Other is what
 * the detector had no class for (code 0), as in the Boxes menu; it has no key.
 */
export const BROWSER_CLASS_CHIPS = [
  { slug: 'person', code: 1, label: 'People', plural: 'people', key: 'p' },
  { slug: 'vehicle', code: 2, label: 'Vehicles', plural: 'vehicles', key: 'v' },
  { slug: 'animal', code: 3, label: 'Animals', plural: 'animals', key: 'a' },
  { slug: 'other', code: 0, label: 'Other', plural: 'other things', key: null },
] as const;

/**
 * The Motion chip, there only while plain motion is listed. It is a choice of kind, not a class: chosen, the
 * list holds plain motion only. The server matches classes and kinds together (an incident must pass both), so
 * "people or motion" cannot be one request; the Motion chip and the class chips therefore take turns, choosing one
 * clears the other (`toggleClass`). In the address it is `classes=motion`, a slug no class may take.
 */
export const MOTION_CHIP = { slug: 'motion', label: 'Motion', plural: 'plain motion', key: 'm' } as const;
/** The code the Motion chip's choice carries: no class has it, and it never reaches a request. */
const MOTION_CODE = -1;

/**
 * The browser's filters as the address holds them, cleaned: `days` is `'all'` or the chosen local days, newest first and never empty; `classes` are class slugs (a chip's `person`, or a species such as `deer` or `mountain-lion` from `/info.classes`), sorted; `cams` are camera IDs, sorted. None chosen means all.
 */
export type BrowserFilters = {
  readonly days: 'all' | readonly LocalDayKey[];
  readonly classes: readonly string[];
  readonly cams: readonly string[];
};

/** The oldest day the browser reaches, for `today`. */
export function firstDay(today: LocalDayKey): LocalDayKey {
  return localDateKey(addCalendarDays(dateOf(today), -(BROWSER_DAYS - 1)));
}

/** `day` moved by `delta` calendar days. */
export function shiftDay(day: LocalDayKey, delta: number): LocalDayKey {
  return localDateKey(addCalendarDays(dateOf(day), delta));
}

/** Whole calendar days from `a` to `b` (positive when `b` is later). */
function daysBetween(a: LocalDayKey, b: LocalDayKey): number {
  return diffCalendarDays(dateOf(b), dateOf(a));
}

const inWindow = (day: LocalDayKey, today: LocalDayKey): boolean => day <= today && day >= firstDay(today);
const newestFirstKeys = (days: Iterable<LocalDayKey>): LocalDayKey[] => [...new Set(days)].sort().reverse();
const sortedUnique = (values: readonly string[]): string[] => [...new Set(values)].sort();

/**
 * The filters an address means on `today`: no `days` is today, or with a search every day (a search begun on the plain Today looks back over all of them, and `days` stays out of the address, so ending it is on Today again); days outside the 30 (or in the future) are dropped, and today stands in when none is left. Classes and cameras are taken as they are (the router has already checked their form).
 */
export function filtersFromQuery(query: EventsQuery, today: LocalDayKey): BrowserFilters {
  let days: BrowserFilters['days'];
  if (query.days === 'all' || (query.days === undefined && isSearch(query))) days = 'all';
  else {
    const kept = newestFirstKeys((query.days ?? []).filter((day) => inWindow(day, today)));
    days = kept.length ? kept : [today];
  }
  return { days, classes: sortedUnique(query.classes ?? []), cams: sortedUnique(query.cams ?? []) };
}

/**
 * The day to show for an event the address names (a notification link, or a link from another screen) once it is
 * found: its own day, in the server's time zone, when the address names no days and that day is not today but is in
 * the browser's window. Null keeps the days as they are: days the person chose are never changed.
 */
export function linkedEventDay(
  query: EventsQuery, item: Pick<IncidentItem, 'start_us'>, timeZone: string, today: LocalDayKey,
): LocalDayKey | null {
  if (query.days !== undefined || isSearch(query)) return null;
  const day = incidentDay(item, timeZone);
  return day !== today && inWindow(day, today) ? day : null;
}

/** Whether an address asks for a search, in words or for events like one. */
const isSearch = (query: Pick<EventsQuery, 'q' | 'like'>): boolean => !!query.q || !!query.like;

/**
 * The address for these filters, in canonical form: today alone is left out (so a bookmark of "today" stays today), as are empty lists; `ev` is the selected event. `from` is the address they were changed on: its search goes on, with every day still left out when nobody chose them, and Today written out when someone did.
 */
export function queryFromFilters(filters: BrowserFilters, today: LocalDayKey, ev?: string | null, from: EventsQuery = {}): EventsQuery {
  const query: { -readonly [K in keyof EventsQuery]: EventsQuery[K] } = {};
  const searching = isSearch(from);
  if (filters.days === 'all') {
    if (!searching || from.days !== undefined) query.days = 'all';
  } else if (searching || !(filters.days.length === 1 && filters.days[0] === today)) query.days = [...filters.days].sort();
  if (filters.classes.length) query.classes = filters.classes;
  if (filters.cams.length) query.cams = filters.cams;
  if (from.q) query.q = from.q;
  else if (from.like) query.like = from.like;
  if (ev) query.ev = ev;
  return query;
}

/** The class and camera filters kept between visits (`DeviceSettings.eventsClasses` and `eventsCameras`). */
export type RememberedFilters = { readonly classes: readonly string[]; readonly cams: readonly string[] };

/** Whether an address names nothing of its own: no days, class, camera, search or event. Only such an address opens on the remembered filters. */
export function isBareEventsQuery(query: EventsQuery): boolean {
  return query.days === undefined && !query.classes?.length && !query.cams?.length && !isSearch(query) && !query.ev;
}

/**
 * Whether the screen is being opened fresh, which is when the remembered filters apply: an arrival that pushed an entry
 * (the Events tab, a link in the app), or a page just loaded by typing or following an address (`navigation` is the
 * browser's navigation type, `navigate`), with no place of its own in the entry's state. Never Back or Forward
 * (`pop`), a reload, a replace (but the return from signing in, `arrival`, is the page's own opening), or an entry holding the list's place (`swEventsPlace`), which is the same list again.
 */
export function opensFresh(change: RouteChange | null, navigation: string | undefined, state: unknown, arrival = false): boolean {
  // Signing in returns to the address the page was opened on by a replace: that is the page's own opening, judged as one.
  if (change !== null && !(change === 'replace' && arrival)) return change === 'push';
  if ((navigation ?? 'navigate') !== 'navigate') return false;
  return !(state !== null && typeof state === 'object' && 'swEventsPlace' in state);
}

/**
 * The address for opening the screen: when it is a bare /events (no days, class, camera or event), the remembered class and camera filters go into it. An address that names any of them is the person's or a link's own and is kept as it is, so a link to one event, one camera or one day is never narrowed by an earlier visit; the days are never remembered, so the screen opens on today. The same object comes back when nothing is added.
 */
export function withRememberedFilters(query: EventsQuery, remembered: RememberedFilters): EventsQuery {
  if (!isBareEventsQuery(query)) return query;
  if (!remembered.classes.length && !remembered.cams.length) return query;
  return {
    ...query,
    ...(remembered.classes.length ? { classes: sortedUnique(remembered.classes) } : {}),
    ...(remembered.cams.length ? { cams: sortedUnique(remembered.cams) } : {}),
  };
}

/** What to keep of these filters: the classes and cameras, in the order the address writes them. */
export function rememberedFrom(filters: Pick<BrowserFilters, 'classes' | 'cams'>): RememberedFilters {
  return { classes: sortedUnique(filters.classes), cams: sortedUnique(filters.cams) };
}

/**
 * What to remember after a change from `current` to `next`: the new classes and cameras when either changed or the
 * change is Clear (which forgets, whatever the address held), and nothing for a change of days alone, so the filters a
 * link carried, or the remembered ones it did not apply, are not taken for a choice the person made.
 */
export function filtersToKeep(current: BrowserFilters, next: BrowserFilters, clearing: boolean): RememberedFilters | null {
  const chosen = rememberedFrom(next);
  return clearing || !sameRemembered(chosen, rememberedFrom(current)) ? chosen : null;
}

/**
 * The remembered filters with what this server no longer has taken out. The classes are judged as an address naming
 * them would be (`listPlainMotion`), not by the address the person happens to be on, so a link that names no Motion
 * does not cost a remembered Motion choice; and a Motion choice is only dropped for a setting known to be Hidden,
 * while every other class is judged against the server's classes at once. Cameras are dropped when they are not in
 * `cameraIds` (the catalog as this person may play it back), once that is in (null until then).
 */
export function knownRemembered(
  kept: RememberedFilters,
  classes: readonly TrackClass[] | null | undefined,
  setting: PlainMotionSetting,
  settingKnown: boolean,
  cameraIds: ReadonlySet<string> | null,
): RememberedFilters {
  // Until the setting is known a Motion choice is taken as listed, so it stays; every other class is judged at once.
  const choices = classChoices(classes, listPlainMotion(setting, settingKnown, { classes: kept.classes }));
  const known = knownFilters({ days: 'all', classes: kept.classes, cams: kept.cams }, choices, cameraIds);
  return { classes: known.classes, cams: known.cams };
}

/** Whether two lists of remembered filters hold the same classes and cameras. */
export function sameRemembered(a: RememberedFilters, b: RememberedFilters): boolean {
  const same = (x: readonly string[], y: readonly string[]) => x.length === y.length && x.every((each, i) => each === y[i]);
  return same(a.classes, b.classes) && same(a.cams, b.cams);
}

/**
 * Whether the player's previous (`newer`, ↑) or next (`older`, ↓) button has somewhere to go from the selected incident: a row on that side of the one that holds it, and for next also another page still to load or on its way (`moreToCome`), as `stepSelection` goes. Nothing in the list holds the selection (it was not found, or is on a day not listed): next goes to the first row when there is one (or waits on a page, as the key does), previous goes nowhere.
 */
export function canStepFrom(
  rows: readonly EventRow[], selectedId: string | null, moreToCome: boolean, direction: 'older' | 'newer',
): boolean {
  const index = rowIndexOf(rows, selectedId);
  if (direction === 'newer') return index > 0;
  if (index + 1 < rows.length) return true;
  if (index < 0 && selectedId !== null && rows.length > 0) return true;
  return moreToCome && selectedId !== null;
}

/** The default: today, every class, every camera. Clear (X) shows whenever the filters differ from it. */
export function isDefaultFilters(filters: BrowserFilters, today: LocalDayKey): boolean {
  return filters.days !== 'all' && filters.days.length === 1 && filters.days[0] === today &&
    filters.classes.length === 0 && filters.cams.length === 0;
}

function defaultFilters(today: LocalDayKey): BrowserFilters {
  return { days: [today], classes: [], cams: [] };
}

/** The local days the list asks for, newest first: the chosen days, or all 30 for "All". */
export function listDays(filters: BrowserFilters, today: LocalDayKey): LocalDayKey[] {
  return filters.days === 'all' ? daysEndingWith(today, BROWSER_DAYS) : [...filters.days];
}

/** A class name from `/info.classes` as the address writes it: lower case, words joined by `-` ("mountain lion" → "mountain-lion"). */
export function classSlug(name: string): string {
  return name.trim().toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 32);
}

/** One class slug: its code, the words for it, and the top-level class it belongs to (itself for a top-level class). */
type ClassChoice = { readonly slug: string; readonly code: number; readonly name: string; readonly top: number };

/**
 * The classes the address can name: the chips by their fixed codes, then every other class in `/info.classes` by its slug (species under their parents, such as deer under animals). The first class with a slug wins. With plain motion listed, the Motion chip too (`MOTION_CHIP`); otherwise `motion` names nothing, so the address loses it.
 */
export function classChoices(
  classes: readonly TrackClass[] | null | undefined,
  plainMotion: PlainMotionSetting = 'faint',
): ReadonlyMap<string, ClassChoice> {
  const parents = classParents(classes);
  const out = new Map<string, ClassChoice>();
  for (const chip of BROWSER_CLASS_CHIPS) out.set(chip.slug, { slug: chip.slug, code: chip.code, name: chip.label, top: chip.code });
  if (plainMotion === 'listed') out.set(MOTION_CHIP.slug, { slug: MOTION_CHIP.slug, code: MOTION_CODE, name: MOTION_CHIP.label, top: MOTION_CODE });
  for (const entry of classes ?? []) {
    const slug = classSlug(entry.name);
    if (!slug || slug === MOTION_CHIP.slug || out.has(slug) || entry.code === 0) continue;
    const name = entry.name.trim();
    out.set(slug, { slug, code: entry.code, name: capital(name) || slug, top: topClass(entry.code, parents) });
  }
  return out;
}

/**
 * The plain motion setting the Events screen works with: the server's once it is known
 * (`viewingKnown`); until then Listed when the address asks for motion alone, since a Motion link is made where plain
 * motion is listed, so its filter holds and the address is left as it is. Once the setting is known, a Motion link on a
 * server where plain motion is not listed loses its slug, as any class the server does not offer.
 */
export function eventsPlainMotion(setting: PlainMotionSetting, known: boolean, asked: Pick<BrowserFilters, 'classes'>): PlainMotionSetting {
  if (known) return setting;
  return motionAlone(asked) ? 'listed' : setting;
}

const motionAlone = (asked: Pick<BrowserFilters, 'classes'>) => asked.classes.length === 1 && asked.classes[0] === MOTION_CHIP.slug;

/**
 * The plain motion setting the Events list itself works with, for its chips and its filter: Listed
 * when the address asks for motion alone and plain motion is not Hidden, so a Motion bookmark keeps its chip and lists
 * plain motion under Faint too (Faint keeps motion out of the ordinary list, not out of a list that asks for it); a
 * Motion link loses its slug only once Hidden is known. Otherwise as `eventsPlainMotion`.
 */
export function listPlainMotion(setting: PlainMotionSetting, known: boolean, asked: Pick<BrowserFilters, 'classes'>): PlainMotionSetting {
  if (motionAlone(asked) && (!known || setting !== 'hidden')) return 'listed';
  return eventsPlainMotion(setting, known, asked);
}

/** A camera the checklist offers. */
type ChecklistCamera = { readonly id: string; readonly name: string };

/**
 * The cameras the checklist offers, in the catalog's order: only those this person may play back (an admin every
 * camera; a viewer those granted playback, not live alone), since the server refuses a filtered request naming any
 * other. Current cameras (Active and Hidden) first; Disabled ones, whose old events stay listed, in a group of their
 * own.
 */
export function checklistCameras(
  catalog: readonly { readonly id: string; readonly name: string; readonly state: CameraState }[],
  session: { readonly role: string; readonly grants: readonly { readonly camera_id: string; readonly playback: boolean }[] } | null,
): { readonly current: readonly ChecklistCamera[]; readonly disabled: readonly ChecklistCamera[] } {
  const admin = session?.role === 'admin';
  const playable = new Set((session?.grants ?? []).filter((grant) => grant.playback).map((grant) => grant.camera_id));
  const current: ChecklistCamera[] = [];
  const disabled: ChecklistCamera[] = [];
  for (const camera of catalog) {
    if (!admin && !playable.has(camera.id)) continue;
    (camera.state === 'disabled' ? disabled : current).push({ id: camera.id, name: camera.name });
  }
  return { current, disabled };
}

/** The events player's camera: playable, Disabled (the note with the snapshot, no playback) or gone from the catalog (the event isn't available). */
type PlayerCamera = 'playable' | 'disabled' | 'gone';

export function playerCamera(cameraId: string, disabled: ReadonlySet<string>, gone: ReadonlySet<string>): PlayerCamera {
  if (gone.has(cameraId)) return 'gone';
  return disabled.has(cameraId) ? 'disabled' : 'playable';
}

/**
 * The filters with what this server does not know taken out: class slugs it has no class for, and (once the catalog is in) cameras it does not list. Motion named with classes gives way to them, since the chips take turns. The page writes the result back to the address, so a stale bookmark loses only what no longer exists.
 */
export function knownFilters(
  filters: BrowserFilters,
  choices: ReadonlyMap<string, ClassChoice>,
  cameraIds: ReadonlySet<string> | null,
): BrowserFilters {
  let classes = filters.classes.filter((slug) => choices.has(slug));
  // The Motion chip and the class chips take turns (the server matches classes and kinds together): a link that names
  // both keeps its classes.
  if (classes.length > 1 && classes.includes(MOTION_CHIP.slug)) classes = classes.filter((slug) => slug !== MOTION_CHIP.slug);
  const cams = cameraIds ? filters.cams.filter((id) => cameraIds.has(id)) : filters.cams;
  if (classes.length === filters.classes.length && cams.length === filters.cams.length) return filters;
  return { ...filters, classes, cams };
}

/**
 * The incident filter for the list and the strip's counts: the chosen cameras and the chosen classes' codes, and the cameras that left the catalog during this sign-in (`gone`, left out on this side only) (a parent matches its species on the server, so "animals" finds deer); kinds include the cameras' own events and left and removed objects unless a class chip or Motion narrows the list, and plain motion when listed, as the camera's list does (`listFilterFor`). The Motion chip, there only while plain motion is listed, adds motion-only: kinds `motion`.
 */
export function browserIncidentFilter(
  filters: BrowserFilters,
  choices: ReadonlyMap<string, ClassChoice>,
  plainMotion: PlainMotionSetting = 'faint',
  gone: ReadonlySet<string> = NO_GONE,
): IncidentFilter {
  const motionOnly = plainMotion === 'listed' && filters.classes.includes(MOTION_CHIP.slug) && choices.has(MOTION_CHIP.slug);
  const codes = motionOnly ? [] : filters.classes.map((slug) => choices.get(slug)?.code).filter((code): code is number => code !== undefined && code !== MOTION_CODE);
  const kinds = motionOnly
    ? (['motion'] as const)
    : codes.length > 0
      ? (['object'] as const)
      : plainMotion === 'listed'
        ? ['camera', ...ALL_EVENT_KINDS]
        : ['camera', ...OBJECT_AND_LEFT_KINDS];
  return {
    ...(filters.cams.length ? { cameras: filters.cams } : {}),
    ...(codes.length ? { classes: codes } : {}),
    kinds,
    ...(gone.size ? { removed: [...gone].sort() } : {}),
  };
}

const NO_GONE: ReadonlySet<string> = new Set();

/** The list's identity for keeping its place: the filter without the cameras that left the catalog, which narrow a list rather than make another. */
export function listIdentity(filter: IncidentFilter, days: readonly string[]): string {
  const { removed: _removed, ...rest } = filter;
  return `${JSON.stringify(rest)}|${days.join(',')}`;
}

/** The same filter without cameras: the camera checklist's counts (each camera's count for the current days and classes). */
export function checklistFilter(filter: IncidentFilter): IncidentFilter {
  const { cameras: _cameras, ...rest } = filter;
  return rest;
}

/** What the camera checklist counts: every camera for the chosen days and classes while it is open, and no day at all while it is closed, so nothing is asked for. */
export function checklistQuery(open: boolean, filter: IncidentFilter, days: readonly LocalDayKey[]): { filter: IncidentFilter; days: LocalDayKey[] } {
  return { filter: checklistFilter(filter), days: open ? [...days] : [] };
}

/** Toggles one class slug. The Motion chip and the class chips take turns: choosing one clears the other (`MOTION_CHIP`). */
export function toggleClass(filters: BrowserFilters, slug: string): BrowserFilters {
  if (filters.classes.includes(slug)) return { ...filters, classes: filters.classes.filter((each) => each !== slug) };
  const motion = slug === MOTION_CHIP.slug;
  const kept = filters.classes.filter((each) => (each === MOTION_CHIP.slug) === motion);
  return { ...filters, classes: sortedUnique([...kept, slug]) };
}

/** Toggles one camera; `null` chooses all cameras again. */
export function toggleCamera(filters: BrowserFilters, id: string | null): BrowserFilters {
  if (id === null) return filters.cams.length ? { ...filters, cams: [] } : filters;
  const cams = filters.cams.includes(id) ? filters.cams.filter((each) => each !== id) : sortedUnique([...filters.cams, id]);
  return { ...filters, cams };
}

/** Clear (X): classes and cameras back to all, and the days back to today. */
export function clearFilters(today: LocalDayKey): BrowserFilters {
  return defaultFilters(today);
}

type DayClick = { readonly shift?: boolean; readonly toggle?: boolean; readonly range?: boolean };

/**
 * A click on a day tile: a plain click chooses that day alone and makes it the anchor; Shift-click chooses every day from the anchor to this one, both ends included; ⌘ or Ctrl-click adds or takes away one day (the last chosen day cannot be taken away; the selection would mean nothing). `range` is a click in the menu's Date range: the first starts a range, the second ends it, a third starts the next. From "All", every click starts from the clicked day alone. `anchor` is the day a range grows from, always one of the chosen days: the last one clicked without Shift, else the newest chosen.
 */
export function clickDay(
  filters: BrowserFilters,
  anchor: LocalDayKey | null,
  day: LocalDayKey,
  click: DayClick,
): { filters: BrowserFilters; anchor: LocalDayKey | null } {
  const chosen = filters.days === 'all' ? null : filters.days;
  const start = anchor ?? chosen?.[0];
  // A range waits for its second click while its first day is all that is chosen.
  const ends = click.range && anchor !== null && chosen?.length === 1 && chosen[0] === anchor;
  if (start && chosen && (click.shift || ends)) {
    const [from, to] = start <= day ? [start, day] : [day, start];
    const span = daysBetween(from, to);
    const days = Array.from({ length: span + 1 }, (_, i) => shiftDay(to, -i));
    // One day clicked twice is a whole range of its own, not a start.
    return { filters: { ...filters, days }, anchor: ends && day === start ? null : start };
  }
  if (click.toggle && chosen) {
    if (chosen.includes(day)) {
      if (chosen.length === 1) return { filters, anchor: day };
      return { filters: { ...filters, days: chosen.filter((each) => each !== day) }, anchor: null };
    }
    return { filters: { ...filters, days: newestFirstKeys([...chosen, day]) }, anchor: day };
  }
  return { filters: { ...filters, days: [day] }, anchor: day };
}

/** What a plain click on a day does, from the calendar menu: single days and ranges without a keyboard. */
export type DayMode = 'single' | 'separate' | 'range';
export const DAY_MODES: readonly { readonly mode: DayMode; readonly label: string }[] = [
  { mode: 'single', label: 'One day' },
  { mode: 'separate', label: 'Separate days' },
  { mode: 'range', label: 'Date range' },
];

/** A click on a day in this mode, with the keys held: a key held wins over the mode. */
export function dayClickFor(mode: DayMode, held: DayClick): DayClick {
  if (held.shift || held.toggle) return held;
  if (mode === 'single') return {};
  return mode === 'range' ? { range: true } : { toggle: true };
}

/** "All · 30 days". */
export function chooseAllDays(filters: BrowserFilters): BrowserFilters {
  return filters.days === 'all' ? filters : { ...filters, days: 'all' };
}

/**
 * ← and → with the list focused: with one day chosen, the day before or after it, within the 30 days; with several days or "All", the newest chosen day (today for "All"), so the next press moves from there.
 */
export function stepDay(filters: BrowserFilters, direction: -1 | 1, today: LocalDayKey): BrowserFilters {
  if (filters.days === 'all') return { ...filters, days: [today] };
  if (filters.days.length > 1) return { ...filters, days: [filters.days[0]] };
  const next = shiftDay(filters.days[0], direction);
  if (!inWindow(next, today)) return filters;
  return { ...filters, days: [next] };
}

/** The newest day of the strip's week: today's week first. Clamped so a week never runs past today or before the first day. */
function clampWeekEnd(weekEnd: LocalDayKey, today: LocalDayKey): LocalDayKey {
  const oldestEnd = shiftDay(firstDay(today), STRIP_DAYS - 1);
  if (weekEnd > today) return today;
  if (weekEnd < oldestEnd) return oldestEnd;
  return weekEnd;
}

/** The arrows (and a sideways swipe): a week older (-1) or newer (1). */
export function pageWeek(weekEnd: LocalDayKey, direction: -1 | 1, today: LocalDayKey): LocalDayKey {
  return clampWeekEnd(shiftDay(clampWeekEnd(weekEnd, today), direction * STRIP_DAYS), today);
}

export function canPageWeek(weekEnd: LocalDayKey, direction: -1 | 1, today: LocalDayKey): boolean {
  return pageWeek(weekEnd, direction, today) !== clampWeekEnd(weekEnd, today);
}

/** The week to show after the selection changed: kept while any chosen day is in it, else the week ending with the newest. */
export function weekFor(weekEnd: LocalDayKey, filters: BrowserFilters, today: LocalDayKey): LocalDayKey {
  const current = clampWeekEnd(weekEnd, today);
  if (filters.days === 'all') return current;
  const oldestShown = shiftDay(current, -(STRIP_DAYS - 1));
  if (filters.days.some((day) => day <= current && day >= oldestShown)) return current;
  return clampWeekEnd(filters.days[0], today);
}

/** The days the strip shows, oldest first (time runs left to right): seven ending with `weekEnd`, or all 30 on a phone. */
export function stripDays(weekEnd: LocalDayKey, today: LocalDayKey, all: boolean): LocalDayKey[] {
  if (all) return daysEndingWith(today, BROWSER_DAYS).reverse();
  return daysEndingWith(clampWeekEnd(weekEnd, today), STRIP_DAYS).reverse();
}

/** One coloured part of a tile's bar: a top-level class and its height as a fraction of the busiest day in view. */
type BarPart = { readonly cls: 'person' | 'vehicle' | 'animal' | 'other'; readonly fraction: number };

type StripTile = {
  readonly key: LocalDayKey;
  /** "Today", "Yest." or the weekday ("Mon"). */
  readonly weekday: string;
  /** Day of the month ("15"). */
  readonly date: string;
  /** The full day for a title and a screen reader ("Today", "Yesterday", "Mon 7"). */
  readonly label: string;
  /** The server's count for the current classes and cameras, or null while it loads (the tile sheens). */
  readonly count: number | null;
  readonly bar: readonly BarPart[];
  readonly pressed: boolean;
  /** Chosen and inside a range, between its two ends: drawn with a lighter tint. */
  readonly between: boolean;
};

const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const CLASS_BY_CODE: Record<string, BarPart['cls']> = { 1: 'person', 2: 'vehicle', 3: 'animal' };
const BAR_ORDER: readonly BarPart['cls'][] = ['person', 'vehicle', 'animal', 'other'];

/** A bar's parts from a day's `by_class` (codes as keys), stacked in class order and scaled to `max`. */
export function barParts(day: Pick<ActivityDay, 'by_class' | 'count'> | undefined, max: number): BarPart[] {
  if (!day || max <= 0 || day.count <= 0) return [];
  const sums = new Map<BarPart['cls'], number>();
  let counted = 0;
  for (const [code, n] of Object.entries(day.by_class)) {
    const cls = CLASS_BY_CODE[code] ?? 'other';
    sums.set(cls, (sums.get(cls) ?? 0) + n);
    counted += n;
  }
  // An incident with two classes is counted under each, so the parts are scaled to share the day's own height.
  const height = day.count / max;
  if (counted <= 0) return [{ cls: 'other', fraction: height }];
  return BAR_ORDER.filter((cls) => (sums.get(cls) ?? 0) > 0).map((cls) => ({ cls, fraction: (height * sums.get(cls)!) / counted }));
}

/**
 * The strip's tiles for `days` (oldest first): the weekday, the date, the count and the bar (scaled to the busiest day in view), pressed when chosen and tinted between a range's ends. Counts not loaded are null.
 */
export function stripTiles(
  days: readonly LocalDayKey[],
  filters: BrowserFilters,
  counts: ReadonlyMap<LocalDayKey, Pick<ActivityDay, 'by_class' | 'count'>>,
  today: LocalDayKey,
  timeZone: string,
  nowUs: number,
): StripTile[] {
  const chosen = filters.days === 'all' ? null : new Set(filters.days);
  const sorted = chosen ? [...chosen].sort() : [];
  const lo = sorted[0];
  const hi = sorted[sorted.length - 1];
  let max = 0;
  for (const day of days) max = Math.max(max, counts.get(day)?.count ?? 0);
  return days.map((key) => {
    const date = dateOf(key);
    const weekdayIndex = new Date(Date.UTC(date.year, date.month - 1, date.day)).getUTCDay();
    const delta = daysBetween(key, today);
    const weekday = delta === 0 ? 'Today' : delta === 1 ? 'Yest.' : WEEKDAYS[weekdayIndex];
    const pressed = chosen?.has(key) ?? false;
    const count = counts.get(key);
    return {
      key,
      weekday,
      date: String(date.day),
      label: formatDayLabel(localDaySpan(key, timeZone).startUs + 1, nowUs, timeZone),
      count: count ? count.count : null,
      bar: barParts(count, max),
      pressed,
      between: pressed && sorted.length > 2 && key !== lo && key !== hi,
    };
  });
}

/** The sum of the counts over `days`, or null while any of them is loading. */
export function totalOf(days: readonly LocalDayKey[], counts: ReadonlyMap<LocalDayKey, Pick<ActivityDay, 'count'>>): number | null {
  let total = 0;
  for (const day of days) {
    const count = counts.get(day);
    if (!count) return null;
    total += count.count;
  }
  return total;
}

/** Each camera's count summed over `days` (from `by_camera`), or null while any day is loading. */
export function cameraCounts(
  days: readonly LocalDayKey[],
  counts: ReadonlyMap<LocalDayKey, Pick<ActivityDay, 'by_camera'>>,
): ReadonlyMap<string, number> | null {
  const out = new Map<string, number>();
  for (const day of days) {
    const count = counts.get(day);
    if (!count) return null;
    for (const [camera, n] of Object.entries(count.by_camera)) out.set(camera, (out.get(camera) ?? 0) + n);
  }
  return out;
}

/** The cameras in the summary: "All cameras", the one camera's name, or "3 cameras". */
export function camerasLabel(cams: readonly string[], names: ReadonlyMap<string, string>): string {
  if (cams.length === 0) return 'All cameras';
  if (cams.length === 1) return names.get(cams[0]) ?? '1 camera';
  return `${cams.length} cameras`;
}

/** What the chosen classes are, in words: "animals", "people or animals", "deer", "plain motion", or "people, vehicles and animals" (and "and motion" while plain motion is listed) when none is chosen. */
export function classesWords(classes: readonly string[], choices: ReadonlyMap<string, ClassChoice>): string {
  if (classes.length === 0) return choices.has(MOTION_CHIP.slug) ? 'people, vehicles, animals and motion' : 'people, vehicles and animals';
  const words = classes.map((slug) => {
    if (slug === MOTION_CHIP.slug) return MOTION_CHIP.plural;
    const chip = BROWSER_CLASS_CHIPS.find((each) => each.slug === slug);
    return chip ? chip.plural : (choices.get(slug)?.name.toLowerCase() ?? slug);
  });
  if (words.length === 1) return words[0];
  return `${words.slice(0, -1).join(', ')} or ${words[words.length - 1]}`;
}

/** The days in words: "Today", "Yesterday", "Mon 7", "3 days" or "30 days". */
export function daysWords(filters: BrowserFilters, timeZone: string, nowUs: number): string {
  if (filters.days === 'all') return `${BROWSER_DAYS} days`;
  if (filters.days.length === 1) return formatDayLabel(localDaySpan(filters.days[0], timeZone).startUs + 1, nowUs, timeZone);
  return `${filters.days.length} days`;
}

/** The summary line: "260 · animals · All cameras · 3 days" (the number is left out while counts load). */
export function summaryText(
  total: number | null,
  filters: BrowserFilters,
  choices: ReadonlyMap<string, ClassChoice>,
  cameraNames: ReadonlyMap<string, string>,
  timeZone: string,
  nowUs: number,
): string {
  const parts = [classesWords(filters.classes, choices), camerasLabel(filters.cams, cameraNames), daysWords(filters, timeZone, nowUs)];
  return (total === null ? parts : [String(total), ...parts]).join(' · ');
}

/** The count badge on the Filters button: classes and cameras chosen (days have their own strip). */
export function filterBadge(filters: BrowserFilters): number {
  return filters.classes.length + filters.cams.length;
}

/** The chips a row shows: only the classes its title leaves out ("Person · Porch" needs no Person beside it). */
export function untitledTags(row: Pick<EventRow, 'headline' | 'tags'>): readonly EventTag[] {
  return row.tags.filter((tag) => row.headline !== tag.label && !row.headline.startsWith(`${tag.label} · `));
}

/** "Nothing matches": "No vehicles on Orchard today.", "No people or animals on 3 cameras on those days." */
export function noMatchesMessage(
  filters: BrowserFilters,
  choices: ReadonlyMap<string, ClassChoice>,
  cameraNames: ReadonlyMap<string, string>,
  timeZone: string,
  nowUs: number,
): string {
  const what = filters.classes.length ? classesWords(filters.classes, choices) : 'events';
  const where = filters.cams.length ? ` on ${camerasLabel(filters.cams, cameraNames)}` : '';
  let when: string;
  if (filters.days === 'all') when = `in the last ${BROWSER_DAYS} days`;
  else if (filters.days.length === 1) {
    const label = daysWords(filters, timeZone, nowUs);
    when = label === 'Today' || label === 'Yesterday' ? label.toLowerCase() : `on ${label}`;
  } else when = 'on those days';
  return `No ${what}${where} ${when}.`;
}

/** The banner over the list while detection is not running ("Analysis unavailable"), or null. */
type DetectionBanner = { readonly title: string; readonly detail: string };

/**
 * The banner for the cameras this person may play back, from their health. A camera's analysis is
 * `failed` with no model when the server's detector is down (it fails for every camera at once), and `failed` with its
 * model named when the camera's own analysis could not be written. The detector down is the server's state, so the
 * banner says "on this server"; otherwise it names the failed cameras among those this person sees, never more. It
 * promises nothing about movement: health has no field saying a camera's motion is still watched,
 * and `failed` with no model is also a camera whose decoder could not be made, which watches nothing. Null while none
 * has failed, and for cameras without analysis or paused by setting (the owner's choice, not a fault).
 */
export function detectionBanner(
  health: ReadonlyMap<string, Pick<Health, 'analysis'>>,
  cameras: readonly ChecklistCamera[],
): DetectionBanner | null {
  const failed: { readonly camera: ChecklistCamera; readonly noModel: boolean }[] = [];
  for (const camera of cameras) {
    const analysis = health.get(camera.id)?.analysis;
    if (analysis?.state === 'failed') failed.push({ camera, noModel: analysis.model == null && analysis.detector?.on !== 'camera' });
  }
  if (!failed.length) return null;
  const footage = 'Recorded footage still plays.';
  if (failed.every((each) => each.noModel)) {
    return { title: 'Detection is paused on this server', detail: `No new people, vehicles or animals are found until it runs again. ${footage}` };
  }
  return { title: `Detection isn’t running on ${namesList(failed.map((each) => each.camera.name))}`, detail: footage };
}

/** "Garden", "Garden and Porch", "Garden, Porch and Gate", "Garden, Porch, Gate and 2 more". */
function namesList(names: readonly string[]): string {
  return namesText(names.length <= 3 ? names : [...names.slice(0, 3), `${names.length - 3} more`]);
}
