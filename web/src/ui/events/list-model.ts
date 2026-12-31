// Reusable events list model (plain TypeScript, no Svelte or DOM) for the camera screen and the events browser,
// with plain-motion input.
//
// Builds newest-first rows and day sections in the server's time zone, computes headlines (top class or animal species
// plus first known zone name), adds seconds only when two rows share a minute, pages 2 days then +3 up to 30 through
// IncidentHistory, freezes the top while scrolled down with Arrivals counting hidden arrivals for the "N new events ↑"
// pill, and lets active events count up every second without rebuilding the list.
import type { IncidentItem, SnapshotRef, TrackClass, Zone } from '../../lib/sw/api';
import { areaEmptyMessage } from '../area-search';
import type { Clock } from '../grid-pictures';
import { localDaySpan } from '../timeline/days';
import { onTimeFormat, untrackedTimeFormat, type TimeFormat } from '../time-format';
import { formatDayLabel, formatDuration, formatTime, localDayKeyOf, type LocalDayKey } from '../timeline/timezone';
import { MARK_CLASS_ORDER, type EventClass, type MarkEventClass, type PlainMotionSetting, type PrimaryEventClass } from '../timeline/events';
import { classCodeToPrimary, primaryClassLabel, primaryEventClass } from '../timeline/track-events';
import { MIN_US } from '../timeline/units';
import { MAX_ARRIVALS, type Arrivals } from './arrivals';
import {
  ALL_EVENT_KINDS,
  classParents,
  incidentDay,
  isLeftObjectKind,
  matchesFilter,
  newestFirst,
  normalizeFilter,
  OBJECT_AND_LEFT_KINDS,
  topClass,
  type ClassParents,
  type IncidentFilter,
} from './filter';
import { groupIncidents, groupSnapshot, leadMember } from './groups';
import { daysEndingWith, type IncidentHistory } from './history';
import type { LiveChange, LiveIncidents } from './live';
import { capital } from '../words';

/** Initial local days loaded by the camera's events list. */
export const INITIAL_LIST_DAYS = 2;
/** Additional local days loaded each time the list nears its end. */
export const PAGE_MORE_DAYS = 3;
/** Maximum local days paged by the camera's events list. */
export const MAX_LIST_DAYS = 30;
/** Duration of the new-event orange wash (`--sw-t-new-wash` in tokens.css). */
export const NEW_EVENT_WASH_MS = 2_400;

/** Empty state when a camera has no events at all after all 30 days are loaded. */
export const NO_EVENTS_MESSAGE =
  'No events yet. Events appear when a camera sees a person, a vehicle or an animal. Recording runs either way.';
/** The same while plain motion is listed, when movement with nothing recognised in it is an event too. */
export const NO_EVENTS_MESSAGE_WITH_MOTION =
  'No events yet. Events appear when a camera sees a person, a vehicle, an animal or other movement. Recording runs either way.';

/** "No events yet" in words that hold for the plain motion setting: motion is an event only while it is listed. */
export function noEventsMessage(plainMotion: PlainMotionSetting = 'faint'): string {
  return plainMotion === 'listed' ? NO_EVENTS_MESSAGE_WITH_MOTION : NO_EVENTS_MESSAGE;
}

/** Error state when incident history is stopped, unavailable or refused by the server. */
export const EVENTS_LOAD_ERROR_MESSAGE = 'Events could not be loaded.';

/** What the chips over a camera's own events choose: a class, or what the camera reported itself. */
export type ListClass = PrimaryEventClass | 'camera';

type ClassChipDef = {
  readonly cls: ListClass;
  /** None for the camera's own events, which have no class. */
  readonly code: number | null;
  readonly label: string;
  readonly plural: string;
};

/** The chips over a camera's own events, any of them together, as in the apps. */
export const CLASS_CHIPS: readonly ClassChipDef[] = [
  { cls: 'person', code: 1, label: 'People', plural: 'people' },
  { cls: 'vehicle', code: 2, label: 'Vehicles', plural: 'vehicles' },
  { cls: 'animal', code: 3, label: 'Animals', plural: 'animals' },
  { cls: 'camera', code: null, label: 'Camera', plural: 'camera events' },
];

const CHIP_BY_CLASS: Readonly<Record<ListClass, ClassChipDef>> = {
  person: CLASS_CHIPS[0],
  vehicle: CLASS_CHIPS[1],
  animal: CLASS_CHIPS[2],
  camera: CLASS_CHIPS[3],
};

const DEFAULT_CLASS_LABEL: Readonly<Record<EventClass, string>> = {
  person: 'Person',
  vehicle: 'Vehicle',
  animal: 'Animal',
  camera: 'Camera event',
  left_object: 'Left object',
  unknown: 'Unknown',
  motion: 'Motion',
};

export type EventTag = {
  readonly cls: EventClass;
  readonly label: string;
};

/**
 * One row of a list: a group of one camera's incidents less than a minute apart (`groups.ts`), most often one incident alone.
 */
export type EventRow = {
  /** The first member's ID: the incident the row opens at. */
  readonly id: string;
  /** The first member: the incident the row opens at. */
  readonly item: IncidentItem;
  /** Every incident in the row, oldest first. */
  readonly members: readonly IncidentItem[];
  /** How many incidents the row holds ("3 clips" when more than one). */
  readonly clipCount: number;
  /** The thumbnail: the snapshot of the best ranked member that has one (`groupSnapshot`). */
  readonly snapshot: SnapshotRef | null;
  readonly cameraId: string;
  /** The first member's start. */
  readonly startUs: number;
  /** The last end among the members, or `null` while one of them is active. */
  readonly endUs: number | null;
  readonly active: boolean;
  /** The lead member's class (`leadMember`): the symbol drawn until the thumbnail is. */
  readonly primaryClass: EventClass;
  /** Every member's classes, in the usual order; "Motion" only when every member is plain motion. */
  readonly tags: readonly EventTag[];
  /** The lead member's headline. */
  readonly headline: string;
  /** Formatted start time in the server's time zone; includes seconds only when two rows on the list share a minute. */
  readonly timeText: string;
  /** Length in microseconds for an ended event, or `null` while active (computed live per second from `nowUs`). */
  readonly durationUs: number | null;
  /** Formatted length for an ended event, or `''` while active (use `rowDurationText(row, nowUs)`). */
  readonly durationText: string;
  /** Local day key (`YYYY-MM-DD`) in the server's time zone where `start_us` falls. */
  readonly dayKey: LocalDayKey;
  /** True for an event that arrived live at the top (or was just revealed by the new-events pill), for the orange wash: any member's. */
  readonly fresh: boolean;
};

/**
 * The clip a row opens in the camera view: the one `linkedId` names when the row holds it (the address's incident, as a
 * notification for a later clip leaves it), else the row's first clip.
 */
export function rowOpenTarget(row: Pick<EventRow, 'members' | 'item'>, linkedId: string | null): IncidentItem {
  return (linkedId !== null && row.members.find((member) => member.id === linkedId)) || row.item;
}

/** Whether the row holds the incident `id`. */
export function rowHas(row: Pick<EventRow, 'members'>, id: string | null): boolean {
  if (id === null) return false;
  const members = row.members;
  for (let i = 0; i < members.length; i++) if (members[i].id === id) return true;
  return false;
}

/** The index of the row that holds the incident `id`, or -1. */
export function rowIndexOf(rows: readonly EventRow[], id: string | null): number {
  if (id === null) return -1;
  for (let i = 0; i < rows.length; i++) if (rowHas(rows[i], id)) return i;
  return -1;
}

export type EventSection = {
  /** The local day (`YYYY-MM-DD`); in the browser's one-day list, the day and the part of day (`YYYY-MM-DD|morning`). */
  readonly key: string;
  readonly label: string;
  /** The incidents in the section's rows (a grouped row counts its clips), as the day strip and the server's counts do. */
  readonly count: number;
  readonly countText: string;
  readonly rows: readonly EventRow[];
};

export type EventListEmptyState =
  | { readonly kind: 'none' }
  | { readonly kind: 'no-events'; readonly message: string }
  | { readonly kind: 'no-matches'; readonly message: string }
  | { readonly kind: 'error'; readonly message: string };

export type StepSelectionAnchor = {
  readonly id: string;
  readonly startUs: number;
};

export type StepSelectionResult =
  | { readonly kind: 'pick'; readonly row: EventRow }
  | { readonly kind: 'load-more' }
  | { readonly kind: 'none' };

type BuildRowsOptions = {
  readonly timeZone: string;
  readonly classes?: readonly TrackClass[];
  readonly parents?: ClassParents;
  readonly zones?: ReadonlyMap<string, Pick<Zone, 'name'>>;
  readonly freshIds?: ReadonlySet<string>;
};

/** A built row kept with the formatting it was built with, so a rebuild reuses it (`buildRowsCached`), keyed by its first member. */
export type CachedRow = {
  readonly row: EventRow;
  readonly includeSeconds: boolean;
  readonly format: TimeFormat;
};

/**
 * The pill's count once the exact number of rows is not known: past MAX_ARRIVALS held arrivals the oldest are let go
 * and only counted, so how many rows they make can no longer be told. Both lists then show the same capped words.
 */
const NEW_EVENTS_CAPPED = MAX_ARRIVALS;

/** The rows the pill counts, or NEW_EVENTS_CAPPED once `arrivals` has let go some on the list's own `days`. */
export function newEventCountOf(heldRows: number, arrivals: Pick<Arrivals, 'overflowOn'>, days: Iterable<string>): number {
  return arrivals.overflowOn(days) > 0 ? NEW_EVENTS_CAPPED : heldRows;
}

/** The "N new events ↑" pill's words for a count of rows (null for none); "999+ new events ↑" at NEW_EVENTS_CAPPED. */
export function newEventsText(count: number): string | null {
  if (count <= 0) return null;
  if (count >= NEW_EVENTS_CAPPED) return `${NEW_EVENTS_CAPPED - 1}+ new events ↑`;
  return `${count} new ${count === 1 ? 'event' : 'events'} ↑`;
}

/** Incidents grouped for the rows: the groups shown, and how many groups were held back whole (`groupForRows`). */
type RowGroups = {
  readonly groups: readonly (readonly IncidentItem[])[];
  readonly held: number;
};

const EMPTY_ROWS: readonly EventRow[] = [];
const EMPTY_SECTIONS: readonly EventSection[] = [];
const EMPTY_CLASSES: readonly ListClass[] = [];


export function classNamesMap(classes: readonly TrackClass[] | undefined): ReadonlyMap<number, string> {
  const map = new Map<number, string>();
  for (const entry of classes ?? []) map.set(entry.code, entry.name);
  return map;
}

/** Primary display class for an incident (for thumbnail icon and colour). */
export function eventPrimaryClass(
  item: { readonly kind: string; readonly classes: readonly number[] },
  parents: ClassParents,
  classNames?: ReadonlyMap<number, string>,
): EventClass {
  return primaryEventClass(item, parents, classNames);
}

/**
 * Headline for an incident: its top class name (or species name from `/info.classes` for an animal, e.g. "Deer",
 * never "Animal"), followed by " · <first zone name>" when the client knows the name of `zone_ids[0]`, else the
 * class name alone.
 */
export function eventHeadline(
  item: {
    readonly kind: string;
    readonly classes: readonly number[];
    readonly zone_ids: readonly string[];
    readonly with_person?: boolean | null;
    readonly camera_kind?: string | null;
  },
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
  zones?: ReadonlyMap<string, Pick<Zone, 'name'>>,
): string {
  const classLabel = primaryClassLabel(item, parents, classNames);
  const firstZone = item.zone_ids[0];
  const zoneName = firstZone ? zones?.get(firstZone)?.name.trim() : undefined;
  if (isLeftObjectKind(item.kind)) {
    return [classLabel, item.with_person ? 'with a person' : null, zoneName].filter(Boolean).join(' · ');
  }
  return zoneName ? `${classLabel} · ${zoneName}` : classLabel;
}

/** Class tags for a row in design priority order (`person`, `vehicle`, `animal`, `unknown`; `left_object` for left/removed objects; `motion` for plain motion). */
export function eventTags(
  item: { readonly kind: string; readonly classes: readonly number[]; readonly camera_kind?: string | null },
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
): EventTag[] {
  if (item.kind === 'motion') return [{ cls: 'motion', label: DEFAULT_CLASS_LABEL.motion }];
  if (item.kind === 'camera') return [{ cls: 'camera', label: primaryClassLabel(item, parents, classNames) }];
  if (item.kind === 'left_object') return [{ cls: 'left_object', label: DEFAULT_CLASS_LABEL.left_object }];
  if (item.kind === 'object_removed') return [{ cls: 'left_object', label: 'Object removed' }];
  const speciesByClass = new Map<MarkEventClass, string[]>();
  const directByClass = new Map<MarkEventClass, string>();
  const present = new Set<MarkEventClass>();

  for (const code of item.classes) {
    const cls: MarkEventClass = classCodeToPrimary(code, parents, classNames) ?? 'unknown';
    present.add(cls);
    const top = topClass(code, parents);
    const raw = classNames.get(code)?.trim();
    if (top !== code && raw) {
      const label = capital(raw);
      let list = speciesByClass.get(cls);
      if (!list) speciesByClass.set(cls, (list = []));
      if (!list.includes(label)) list.push(label);
    } else if (raw && !directByClass.has(cls)) {
      directByClass.set(cls, capital(raw));
    }
  }

  const tags: EventTag[] = [];
  for (const cls of MARK_CLASS_ORDER) {
    if (!present.has(cls)) continue;
    const species = speciesByClass.get(cls);
    if (species && species.length > 0) {
      // A plain person beside a cyclist is somebody else: both are named.
      const person = cls === 'person' ? directByClass.get(cls) : undefined;
      if (person) tags.push({ cls, label: person });
      for (const label of species) tags.push({ cls, label });
    } else {
      tags.push({ cls, label: directByClass.get(cls) ?? DEFAULT_CLASS_LABEL[cls] });
    }
  }
  return tags.length > 0 ? tags : [{ cls: 'unknown', label: DEFAULT_CLASS_LABEL.unknown }];
}

/** Live duration text for an active event at `nowUs` (called once a second without rebuilding the list). */
export function activeDurationText(startUs: number, nowUs: number): string {
  return formatDuration(Math.max(0, nowUs - startUs));
}

/** Duration text for any row: fixed for ended events, counting up with `nowUs` for active events. */
export function rowDurationText(row: Pick<EventRow, 'active' | 'startUs' | 'durationText'>, nowUs: number): string {
  return row.active ? activeDurationText(row.startUs, nowUs) : row.durationText;
}

/** "3 clips" for a grouped row, '' for one incident alone. */
export function clipsText(row: Pick<EventRow, 'clipCount'>): string {
  return row.clipCount > 1 ? `${row.clipCount} clips` : '';
}

/**
 * Accessible button name for a row: headline, start time and length for ended events, and a stable name without a
 * ticking duration while active (`"<headline>, started <time>, now"`) so focused active rows are not re-announced
 * every second.
 */
export function rowAccessibleName(row: Pick<EventRow, 'headline' | 'timeText' | 'active' | 'durationText' | 'clipCount'>): string {
  const clips = row.clipCount > 1 ? `, ${row.clipCount} clips` : '';
  return row.active
    ? `${row.headline}, started ${row.timeText}, now${clips}`
    : `${row.headline}, ${row.timeText}, ${row.durationText}${clips}`;
}

/** The events browser's name for a row: the camera's name first when the list shows it, and "camera disabled" last for a Disabled camera's row. */
export function browserRowName(
  row: Pick<EventRow, 'headline' | 'timeText' | 'active' | 'durationText' | 'clipCount'>,
  cameraName: string | null,
  cameraDisabled: boolean,
): string {
  const name = cameraName ? `${cameraName}, ${rowAccessibleName(row)}` : rowAccessibleName(row);
  return cameraDisabled ? `${name}, camera disabled` : name;
}

/**
 * Groups newest-first incidents for the rows (`groupIncidents`). A group whose members are all in `held` (arrivals held back while the list is scrolled down) is left out and counted: the "N new events ↑" pill counts rows. A group with one held member and others shown is shown with all of them, so an arrival that joins a row already on screen updates it in place.
 */
export function groupForRows(items: readonly IncidentItem[], timeZone: string, held?: ReadonlySet<string> | null): RowGroups {
  if (items.length === 0) return { groups: [], held: 0 };
  const all = groupIncidents(items, timeZone);
  if (!held || held.size === 0) return { groups: all, held: 0 };
  const groups = all.filter((members) => !members.every((member) => held.has(member.id)));
  return { groups, held: all.length - groups.length };
}

/**
 * Rows for newest-first incidents, grouped (`groupForRows`), reusing the rows of `prevCache` (keyed by the first member) where nothing they show changed and filling `nextCache` for the next call. Shared by the camera's list and the events browser.
 */
export function buildRowsCached(
  items: readonly IncidentItem[],
  timeZone: string,
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
  zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined,
  freshIds: ReadonlySet<string> | undefined,
  prevCache: ReadonlyMap<IncidentItem, CachedRow> | null,
  nextCache: Map<IncidentItem, CachedRow> | null,
): readonly EventRow[] {
  if (items.length === 0) return EMPTY_ROWS;
  return buildGroupRowsCached(groupForRows(items, timeZone).groups, timeZone, classNames, parents, zones, freshIds, prevCache, nextCache);
}

/** Rows for groups as `groupForRows` makes them, with the cache as `buildRowsCached` keeps it. */
export function buildGroupRowsCached(
  groups: readonly (readonly IncidentItem[])[],
  timeZone: string,
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
  zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined,
  freshIds: ReadonlySet<string> | undefined,
  prevCache: ReadonlyMap<IncidentItem, CachedRow> | null,
  nextCache: Map<IncidentItem, CachedRow> | null,
): readonly EventRow[] {
  if (groups.length === 0) return EMPTY_ROWS;
  const minuteCounts = new Map<number, number>();
  for (let i = 0; i < groups.length; i++) {
    const minute = Math.floor(groups[i][0].start_us / MIN_US);
    minuteCounts.set(minute, (minuteCounts.get(minute) ?? 0) + 1);
  }
  const classOf = (item: IncidentItem) => eventPrimaryClass(item, parents, classNames);
  const format = untrackedTimeFormat();
  const rows = new Array<EventRow>(groups.length);
  for (let i = 0; i < groups.length; i++) {
    const members = groups[i];
    const item = members[0];
    const minute = Math.floor(item.start_us / MIN_US);
    const includeSeconds = (minuteCounts.get(minute) ?? 0) > 1;
    let fresh = false;
    if (freshIds?.size) for (const member of members) if (freshIds.has(member.id)) { fresh = true; break; }
    const cached = prevCache?.get(item);
    let row: EventRow;
    if (cached && sameRefs(cached.row.members, members)) {
      const sameTime = cached.includeSeconds === includeSeconds && cached.format === format;
      if (sameTime && cached.row.fresh === fresh) {
        row = cached.row;
      } else {
        const timeText = sameTime ? cached.row.timeText : formatTime(item.start_us, timeZone, includeSeconds, format);
        row = { ...cached.row, timeText, fresh };
      }
    } else {
      row = groupRow(members, timeZone, classNames, parents, zones, includeSeconds, format, fresh, classOf);
    }
    rows[i] = row;
    nextCache?.set(item, { row, includeSeconds, format });
  }
  return rows;
}

function groupRow(
  members: readonly IncidentItem[],
  timeZone: string,
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
  zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined,
  includeSeconds: boolean,
  format: TimeFormat,
  fresh: boolean,
  classOf: (item: IncidentItem) => EventClass,
): EventRow {
  const item = members[0];
  let active = false;
  let endUs = item.start_us;
  for (const member of members) {
    if (member.end_us == null) active = true;
    else endUs = Math.max(endUs, member.end_us);
  }
  const durationUs = active ? null : Math.max(0, endUs - item.start_us);
  const lead = members.length === 1 ? item : leadMember(members, classOf);
  return {
    id: item.id,
    item,
    members,
    clipCount: members.length,
    snapshot: members.length === 1 ? item.snapshot ?? null : groupSnapshot(members, classOf),
    cameraId: item.camera_id,
    startUs: item.start_us,
    endUs: active ? null : endUs,
    active,
    primaryClass: classOf(lead),
    tags: members.length === 1 ? eventTags(item, classNames, parents) : groupTags(members, classNames, parents),
    headline: eventHeadline(lead, classNames, parents, zones),
    timeText: formatTime(item.start_us, timeZone, includeSeconds, format),
    durationUs,
    durationText: durationUs === null ? '' : formatDuration(durationUs),
    dayKey: incidentDay(item, timeZone),
    fresh,
  };
}

/** The union of the members' classes as tags in the usual order; plain motion adds "Motion" only when every member is plain motion (the objects already say what happened). */
function groupTags(
  members: readonly IncidentItem[],
  classNames: ReadonlyMap<number, string>,
  parents: ClassParents,
): EventTag[] {
  const classes: number[] = [];
  const cameraTags: EventTag[] = [];
  for (const member of members) {
    if (member.kind === 'motion') continue;
    if (member.kind === 'camera') {
      for (const tag of eventTags(member, classNames, parents)) {
        if (!cameraTags.some((each) => each.cls === tag.cls && each.label === tag.label)) cameraTags.push(tag);
      }
      continue;
    }
    for (const code of member.classes) if (!classes.includes(code)) classes.push(code);
  }
  if (members.every((member) => member.kind === 'motion')) return eventTags(members[0], classNames, parents);
  if (members.every((member) => member.kind === 'camera')) return cameraTags;
  const tags = classes.length > 0 ? eventTags({ kind: 'object', classes }, classNames, parents) : [];
  if (cameraTags.length > 0) tags.push(...cameraTags);
  return tags.length > 0 ? tags : eventTags({ kind: 'object', classes }, classNames, parents);
}

/**
 * Turns newest-first incidents into display rows. Adds seconds to `timeText` only when two or more rows on the list
 * share the same minute. The events browser uses it too.
 */
export function buildEventRows(items: readonly IncidentItem[], options: BuildRowsOptions): readonly EventRow[] {
  if (items.length === 0) return EMPTY_ROWS;
  const classNames = classNamesMap(options.classes);
  const parents = options.parents ?? classParents(options.classes);
  return buildRowsCached(items, options.timeZone, classNames, parents, options.zones, options.freshIds, null, null);
}

/**
 * Groups newest-first rows into sections: a new section wherever `keyFor` changes (the row's local day by default; the browser's single-day list keys by part of day), labelled by `labelFor` on its first row, reusing an equal section of `prevSections`.
 */
export function groupRowsWithLabels(
  rows: readonly EventRow[],
  labelFor: (row: EventRow) => string,
  prevSections?: readonly EventSection[],
  keyFor: (row: EventRow) => string = (row) => row.dayKey,
): readonly EventSection[] {
  if (rows.length === 0) return EMPTY_SECTIONS;
  const prevByKey = prevSections && prevSections.length > 0
    ? new Map(prevSections.map((s) => [s.key, s]))
    : null;
  const sections: EventSection[] = [];
  let currentKey: string | null = null;
  let bucket: EventRow[] = [];

  const flush = () => {
    if (bucket.length === 0 || currentKey === null) return;
    let count = 0;
    for (const row of bucket) count += row.clipCount;
    const label = labelFor(bucket[0]);
    const prev = prevByKey?.get(currentKey);
    if (prev && prev.label === label && prev.count === count && sameRowRefs(prev.rows, bucket)) {
      sections.push(prev);
    } else {
      sections.push({
        key: currentKey,
        label,
        count,
        countText: count === 1 ? '1 event' : `${count} events`,
        rows: bucket,
      });
    }
    bucket = [];
  };

  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    const key = keyFor(row);
    if (key !== currentKey) {
      flush();
      currentKey = key;
    }
    bucket.push(row);
  }
  flush();
  return sections;
}

/**
 * Groups newest-first rows into local-day sections with counts ("Today" / "9 events", "Yesterday" / "1 event", then
 * the date as the timeline writes dates). Days with no rows get no section. The multi-day list uses it too.
 */
export function groupRowsByDay(rows: readonly EventRow[], nowUs: number, timeZone: string): readonly EventSection[] {
  return groupRowsWithLabels(rows, (first) => formatDayLabel(first.startUs, nowUs, timeZone));
}

/** Plain-language empty message when class chips match nothing on this camera. */
export function emptyFilterMessage(
  cameraName: string,
  selectedClasses: readonly ListClass[],
  loadedDays: number,
): string {
  const words = selectedClasses.map((cls) => CHIP_BY_CLASS[cls].plural);
  let subject: string;
  if (words.length === 1) subject = words[0];
  else if (words.length === 2) subject = `${words[0]} or ${words[1]}`;
  else subject = `${words.slice(0, -1).join(', ')} or ${words[words.length - 1]}`;
  const where = cameraName.trim() ? ` on ${cameraName.trim()}` : '';
  const span = loadedDays === 1 ? 'today' : `in the last ${loadedDays} days`;
  return `No ${subject}${where} ${span}.`;
}

/** Builds the `IncidentFilter` for one camera, chosen class chips, plain-motion setting, and camera-events support. */
export function listFilterFor(
  cameraId: string,
  selectedClasses: readonly ListClass[],
  plainMotion: PlainMotionSetting = 'faint',
  includeCamera = false,
): IncidentFilter {
  const codes = selectedClasses.flatMap((cls) => CHIP_BY_CLASS[cls].code ?? []);
  const classes = codes.length > 0 ? codes : undefined;
  if (selectedClasses.includes('camera')) {
    return { cameras: [cameraId], ...(classes ? { classes, cameraToo: true } : {}), kinds: classes ? ['camera', 'object'] : ['camera'] };
  }
  // Class chips narrow to object incidents only; otherwise include left and removed objects, plain motion when listed,
  // and camera events when the server supports them (the server excludes `camera` when `kinds` is absent).
  const kinds = classes
    ? (['object'] as const)
    : plainMotion === 'listed'
      ? (includeCamera ? ['camera', ...ALL_EVENT_KINDS] : ALL_EVENT_KINDS)
      : (includeCamera ? ['camera', ...OBJECT_AND_LEFT_KINDS] : OBJECT_AND_LEFT_KINDS);
  return {
    cameras: [cameraId],
    ...(classes ? { classes } : {}),
    kinds,
  };
}

/**
 * The same for a search of an area. A camera's own events are nowhere in the picture, so beside another chip they are left
 * out and the classes go to the server: it alone knows whether it was the person or a car that reached the area.
 */
export function areaFilterFor(cameraId: string, selectedClasses: readonly ListClass[], area: string, plainMotion: PlainMotionSetting, includeCamera = false): IncidentFilter {
  const seen = selectedClasses.filter((cls) => cls !== 'camera');
  return { ...listFilterFor(cameraId, seen.length ? seen : selectedClasses, plainMotion, includeCamera), area };
}

type CameraEventsListOptions = {
  readonly cameraId: string;
  readonly cameraName: string;
  readonly live: LiveIncidents;
  readonly history: IncidentHistory;
  readonly arrivals: Arrivals;
  readonly classes?: readonly TrackClass[];
  readonly zones?: ReadonlyMap<string, Pick<Zone, 'name'>>;
  /** Plain motion setting: defaults to `'faint'` (object incidents only in the list). */
  readonly plainMotion?: PlainMotionSetting;
  /** Whether the server advertises `incidents.camera_events`: asks for `camera` in `kinds`. */
  readonly includeCamera?: boolean;
  /** Returns the current server time in microseconds (e.g. `session.serverNowUs`). */
  readonly nowUs: () => number;
  /** Optional clock used to schedule local-midnight rollover and new-event wash timers (cleared on `dispose()`). */
  readonly clock?: Clock;
  /** True under `prefers-reduced-motion: reduce`: new rows clear `fresh` immediately with no wash timer. */
  readonly reducedMotion?: boolean;
};

/** An area search over a camera's own events: the outline (`areaQuery`) and the day the playhead is in. */
export type ListArea = { readonly query: string; readonly day: LocalDayKey };

/**
 * The days in the list of a search: those with events, and always the one the playhead is in (`playhead`), at its place
 * among them.
 */
export function withPlayheadDay(sections: readonly EventSection[], playhead: LocalDayKey, label: string): readonly EventSection[] {
  if (sections.some((section) => section.key === playhead)) return sections;
  const after = sections.findIndex((section) => section.key < playhead), at = after < 0 ? sections.length : after;
  return [...sections.slice(0, at), { key: playhead, label, count: 0, countText: 'No events', rows: EMPTY_ROWS }, ...sections.slice(at)];
}

/**
 * Stateful list model for one camera's events panel.
 * Owns paging (2 days, then +3 up to 30), class chip filters, plain-motion input, scrolled-down arrival freezing via
 * `Arrivals`, orange-wash `fresh` tracking, and keyboard stepping across sections. Does NOT own or dispose `live`;
 * disposes its own subscriptions on `dispose()`.
 */
export class CameraEventsList {
  private readonly cameraId: string;
  private readonly live: LiveIncidents;
  private history: IncidentHistory;
  private unsubHistory: () => void;
  private readonly arrivals: Arrivals;
  private readonly nowUsFn: () => number;
  private readonly clock: Clock | undefined;
  private readonly listeners = new Set<() => void>();
  private readonly unsubs: Array<() => void>;
  private visibleValue = true;
  private cancelMidnight: (() => void) | null = null;
  private midnightZone = '';
  private pendingStep: {
    readonly anchorId: string | null;
    readonly anchorStartUs: number | null;
    readonly onPick?: (row: EventRow) => void;
  } | null = null;
  private steppingNow = false;
  private syncPickedRow: EventRow | null = null;

  private cameraNameValue: string;
  private classesRef: readonly TrackClass[] | undefined;
  private zonesRef: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined;
  private plainMotionValue: PlainMotionSetting;
  private includeCameraValue: boolean;
  private area: ListArea | null = null;
  private selectedClassesSet = new Set<ListClass>();
  private selectedClassesValue: readonly ListClass[] = EMPTY_CLASSES;
  private loadedDaysValue = INITIAL_LIST_DAYS;
  /** `loadedDays` from before an area search, whose list may go further. */
  private loadedBefore: number | null = null;
  private todayKey: LocalDayKey;
  private queryDays: LocalDayKey[];
  private scrolledDownValue = false;
  private readonly knownOpenIds = new Set<string>();
  private readonly heldBackIds = new Set<string>();
  private readonly freshIds = new Set<string>();
  private readonly freshTimers = new Map<string, () => void>();
  private reducedMotionValue = false;

  // Row and section-label caches keyed by IncidentItem identity and current formatting context so rebuild()
  // reuses unchanged EventRow and EventSection objects without re-formatting thousands of rows.
  private rowCache = new Map<IncidentItem, CachedRow>();
  private cacheZone = '';
  private cacheClasses: readonly TrackClass[] | undefined;
  private cacheZones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined;
  private cacheLiveParents: ClassParents | null = null;
  private cachedClassNames: ReadonlyMap<number, string> = new Map();
  private cachedParents: ClassParents = new Map();
  private dayLabelTodayKey: LocalDayKey | '' = '';
  private dayLabelZone = '';
  private dayLabelCache = new Map<LocalDayKey, string>();

  private rowsValue: readonly EventRow[] = EMPTY_ROWS;
  private sectionsValue: readonly EventSection[] = EMPTY_SECTIONS;
  private hasActiveValue = false;
  private loadingValue = false;
  private loadingMoreValue = false;
  private canLoadMoreValue = false;
  private reachedEndValue = false;
  private loadErrorValue: string | null = null;
  private newEventCountValue = 0;
  private emptyStateValue: EventListEmptyState = { kind: 'none' };
  private disposed = false;

  constructor(options: CameraEventsListOptions) {
    this.cameraId = options.cameraId;
    this.cameraNameValue = options.cameraName;
    this.live = options.live;
    this.history = options.history;
    this.arrivals = options.arrivals;
    this.classesRef = options.classes;
    this.zonesRef = options.zones;
    this.plainMotionValue = options.plainMotion ?? 'faint';
    this.includeCameraValue = options.includeCamera ?? false;
    this.nowUsFn = options.nowUs;
    this.clock = options.clock;
    this.reducedMotionValue = options.reducedMotion ?? false;

    this.todayKey = localDayKeyOf(this.nowUsFn(), this.live.timeZone);
    this.queryDays = daysEndingWith(this.todayKey, MAX_LIST_DAYS);
    for (const id of this.live.open.keys()) this.knownOpenIds.add(id);

    this.unsubHistory = this.history.subscribe(() => this.rebuild());
    this.unsubs = [
      this.live.watch((change) => this.onLiveChange(change)),
      this.arrivals.subscribe(() => this.rebuild()),
      onTimeFormat(() => this.rebuild()),
    ];

    this.syncQueries();
    this.rebuild();
    this.scheduleMidnight();
  }

  get rows(): readonly EventRow[] { return this.rowsValue; }
  get sections(): readonly EventSection[] { return this.sectionsValue; }
  get hasActive(): boolean { return this.hasActiveValue; }
  get selectedClasses(): readonly ListClass[] { return this.selectedClassesValue; }
  get plainMotion(): PlainMotionSetting { return this.plainMotionValue; }
  get loadedDays(): number { return this.loadedDaysValue; }
  get loading(): boolean { return this.loadingValue; }
  get loadingMore(): boolean { return this.loadingMoreValue; }
  get canLoadMore(): boolean { return this.canLoadMoreValue; }
  /** True only when all 30 days are actually loaded without errors or stops. */
  get reachedEnd(): boolean { return this.reachedEndValue; }
  /** Non-null when history is stopped, unavailable or refused; shown with a "Try again" control. */
  get loadError(): string | null { return this.loadErrorValue; }
  get scrolledDown(): boolean { return this.scrolledDownValue; }
  get newEventCount(): number { return this.newEventCountValue; }
  get emptyState(): EventListEmptyState { return this.emptyStateValue; }
  get cameraName(): string { return this.cameraNameValue; }

  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  setCameraName(name: string): void {
    if (this.disposed || name === this.cameraNameValue) return;
    this.cameraNameValue = name;
    this.rebuild();
  }

  setClasses(classes: readonly TrackClass[] | undefined): void {
    if (this.disposed || classes === this.classesRef) return;
    this.classesRef = classes;
    this.rebuild();
  }

  setZones(zones: ReadonlyMap<string, Pick<Zone, 'name'>> | undefined): void {
    if (this.disposed || zones === this.zonesRef) return;
    this.zonesRef = zones;
    this.rebuild();
  }

  setPlainMotion(setting: PlainMotionSetting): void {
    if (this.disposed || setting === this.plainMotionValue) return;
    this.plainMotionValue = setting;
    this.pendingStep = null;
    this.clearAllFreshTimers();
    this.freshIds.clear();
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.syncQueries();
    this.rebuild();
  }

  setIncludeCamera(include: boolean): void {
    if (this.disposed || include === this.includeCameraValue) return;
    this.includeCameraValue = include;
    this.pendingStep = null;
    this.clearAllFreshTimers();
    this.freshIds.clear();
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.syncQueries();
    this.rebuild();
  }

  /**
   * Keeps the list to what reached an area, on the usual days, or gives it back as it was: the days loaded before stay
   * counted. The playhead in another day changes only which day always stands in it.
   */
  setArea(area: ListArea | null): void {
    if (this.disposed || (area?.query === this.area?.query && area?.day === this.area?.day)) return;
    const same = area?.query === this.area?.query;
    if (area) this.loadedBefore ??= this.loadedDaysValue;
    else {
      this.loadedDaysValue = this.loadedBefore ?? this.loadedDaysValue;
      this.loadedBefore = null;
    }
    this.area = area;
    this.syncDays();
    if (same) {
      this.syncQueries();
      this.rebuild();
      return;
    }
    this.pendingStep = null;
    this.clearAllFreshTimers();
    this.freshIds.clear();
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.syncQueries();
    this.rebuild();
  }

  /** The last 30 days. A search has the playhead's too when it is from before them, and goes at least that far. */
  private syncDays(): void {
    this.queryDays = daysEndingWith(this.todayKey, MAX_LIST_DAYS);
    if (!this.area) return;
    if (this.area.day < this.queryDays[this.queryDays.length - 1]) this.queryDays.push(this.area.day);
    this.loadedDaysValue = Math.max(Math.min(this.loadedDaysValue, this.queryDays.length), this.queryDays.indexOf(this.area.day) + 1);
  }

  toggleClass(cls: ListClass): void {
    if (this.disposed) return;
    if (this.selectedClassesSet.has(cls)) this.selectedClassesSet.delete(cls);
    else this.selectedClassesSet.add(cls);
    this.selectedClassesValue = CLASS_CHIPS.map((c) => c.cls).filter((c) => this.selectedClassesSet.has(c));
    this.pendingStep = null;
    this.clearAllFreshTimers();
    this.freshIds.clear();
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.syncQueries();
    this.rebuild();
  }

  clearClasses(): void {
    if (this.disposed || this.selectedClassesSet.size === 0) return;
    this.selectedClassesSet.clear();
    this.selectedClassesValue = EMPTY_CLASSES;
    this.pendingStep = null;
    this.clearAllFreshTimers();
    this.freshIds.clear();
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.syncQueries();
    this.rebuild();
  }

  /** Replaces only the list's IncidentHistory (for "Try again"), preserving loaded days, filters and scrolled state. */
  replaceHistory(next: IncidentHistory): void {
    if (this.disposed || next === this.history) return;
    this.unsubHistory();
    this.history = next;
    this.unsubHistory = this.history.subscribe(() => this.rebuild());
    this.syncQueries();
    this.rebuild();
  }

  /** Pages 3 more days up to 30 when not already loading the current window. Returns true when more days were asked for. */
  loadMore(): boolean {
    if (this.disposed || !this.canLoadMoreValue) return false;
    this.loadedDaysValue = Math.min(this.queryDays.length, this.loadedDaysValue + PAGE_MORE_DAYS);
    this.syncQueries();
    this.rebuild();
    return true;
  }

  /** Expands `loadedDays` to include the local day of `startUs` (within the 30-day window) when a track mark is picked. */
  ensureDayLoaded(startUs: number): void {
    if (this.disposed) return;
    const day = localDayKeyOf(startUs, this.live.timeZone);
    const idx = this.queryDays.indexOf(day);
    if (idx >= 0 && idx + 1 > this.loadedDaysValue) {
      this.loadedDaysValue = idx + 1;
      this.syncQueries();
      this.rebuild();
    }
  }

  /** Updates whether the scroll container is away from the top; freezes top arrivals while scrolled down. */
  setScrolledDown(scrolled: boolean): void {
    if (this.disposed || scrolled === this.scrolledDownValue) return;
    this.scrolledDownValue = scrolled;
    if (scrolled) {
      this.heldBackIds.clear();
      this.arrivals.mark();
      this.rebuild();
    } else {
      this.revealNewEvents();
    }
  }

  /** Reveals any arrivals held back while scrolled down (marking them fresh for the orange wash) and clears the pill. */
  revealNewEvents(): void {
    if (this.disposed) return;
    for (const item of this.arrivals.items) this.markFresh(item.id);
    for (const id of this.heldBackIds) this.markFresh(id);
    this.heldBackIds.clear();
    this.scrolledDownValue = false;
    this.arrivals.clear();
    this.rebuild();
  }

  /** Updates reduced-motion preference: under reduced motion, clears any pending wash timers and `fresh` flags at once. */
  setReducedMotion(reduced: boolean): void {
    if (this.disposed || reduced === this.reducedMotionValue) return;
    this.reducedMotionValue = reduced;
    if (reduced && (this.freshIds.size > 0 || this.freshTimers.size > 0)) {
      this.clearAllFreshTimers();
      this.freshIds.clear();
      this.rebuild();
    }
  }

  /** Clears the fresh orange-wash marker on one row or all rows, cancelling any pending wash timer(s). */
  clearFresh(id?: string): void {
    if (this.disposed) return;
    if (id !== undefined) {
      const cancel = this.freshTimers.get(id);
      if (cancel) {
        this.freshTimers.delete(id);
        cancel();
      }
      if (!this.freshIds.delete(id)) return;
    } else if (this.freshIds.size > 0 || this.freshTimers.size > 0) {
      this.clearAllFreshTimers();
      this.freshIds.clear();
    } else {
      return;
    }
    this.rebuild();
  }

  /** Checks whether the server's local day rolled over midnight and updates day sections/query if so. */
  syncDay(): void {
    if (this.disposed) return;
    const nextToday = localDayKeyOf(this.nowUsFn(), this.live.timeZone);
    if (nextToday === this.todayKey) return;
    this.todayKey = nextToday;
    this.syncDays();
    this.syncQueries();
    this.rebuild();
    this.scheduleMidnight();
  }

  /** Pauses the midnight rollover timer while the tab is hidden; checks the day immediately on returning to visible. */
  setVisible(visible: boolean): void {
    if (this.disposed || visible === this.visibleValue) return;
    this.visibleValue = visible;
    if (visible) {
      this.syncDay();
      this.scheduleMidnight();
    } else {
      this.cancelMidnight?.();
      this.cancelMidnight = null;
      if (this.freshIds.size > 0 || this.freshTimers.size > 0) {
        this.clearAllFreshTimers();
        this.freshIds.clear();
        this.rebuild();
      }
    }
  }

  /** Cancels any pending ↓ load-more step (e.g. when the owner picks another event or goes live). */
  cancelPendingStep(): void {
    this.pendingStep = null;
  }

  /**
   * Computes what ↑ (`'newer'`) or ↓ (`'older'`) selects next on the newest-first list:
   * - Nothing selected: ↓ picks the newest row (index 0); ↑ does nothing.
   * - Selected row in the list: ↓ picks `index + 1` (crossing day sections, or loading older days until a row is
   *   found or 30 days are reached); ↑ picks `index - 1`.
   * - Selected event not in the list (e.g. faint motion mark picked on the track, or a row hidden by a chip): steps
   *   from its `startUs` to the next newer (`↑`) or older (`↓`) listed row by start time.
   *
   * When loading more is needed, the model owns the pending step (set before `loadMore()` so synchronous cache hits
   * resolve cleanly without leaving a dangling pending step) and calls `onPick` once an older row arrives.
   */
  stepSelection(
    direction: 'older' | 'newer',
    selected: string | StepSelectionAnchor | null,
    onPick?: (row: EventRow) => void,
  ): StepSelectionResult {
    if (this.disposed) return { kind: 'none' };
    this.pendingStep = null;
    const rows = this.rowsValue;
    if (selected === null) {
      if (direction === 'newer') return { kind: 'none' };
      if (rows.length > 0) return { kind: 'pick', row: rows[0] };
      return this.beginLoadMoreStep(null, null, onPick);
    }

    const anchorId = typeof selected === 'string' ? selected : selected.id;
    const anchorStartUs = typeof selected === 'string' ? null : selected.startUs;
    const index = rowIndexOf(rows, anchorId);

    if (index >= 0) {
      if (direction === 'newer') {
        return index > 0 ? { kind: 'pick', row: rows[index - 1] } : { kind: 'none' };
      }
      if (index + 1 < rows.length) {
        return { kind: 'pick', row: rows[index + 1] };
      }
      return this.beginLoadMoreStep(anchorId, rows[index].startUs, onPick);
    }

    // Selection is not currently listed: step by start time when known.
    if (anchorStartUs !== null) {
      if (direction === 'newer') {
        let newer: EventRow | null = null;
        for (let i = 0; i < rows.length; i++) {
          if (rows[i].startUs > anchorStartUs) newer = rows[i];
          else break;
        }
        return newer ? { kind: 'pick', row: newer } : { kind: 'none' };
      }
      const older = rows.find((row) => row.startUs < anchorStartUs);
      if (older) return { kind: 'pick', row: older };
      return this.beginLoadMoreStep(anchorId, anchorStartUs, onPick);
    }

    if (direction === 'older' && rows.length > 0) return { kind: 'pick', row: rows[0] };
    return { kind: 'none' };
  }

  private beginLoadMoreStep(
    anchorId: string | null,
    anchorStartUs: number | null,
    onPick?: (row: EventRow) => void,
  ): StepSelectionResult {
    if (!this.canLoadMoreValue) return { kind: 'none' };
    this.pendingStep = { anchorId, anchorStartUs, onPick };
    this.steppingNow = true;
    this.syncPickedRow = null;
    try {
      while (this.pendingStep && this.canLoadMoreValue) {
        if (!this.loadMore()) break;
      }
    } finally {
      this.steppingNow = false;
    }
    if (this.syncPickedRow) {
      const row = this.syncPickedRow;
      this.syncPickedRow = null;
      return { kind: 'pick', row };
    }
    return this.pendingStep ? { kind: 'load-more' } : { kind: 'none' };
  }

  private resolvePendingStep(rows: readonly EventRow[], wantedPending: boolean, canLoadMore: boolean): EventRow | null {
    const pending = this.pendingStep;
    if (!pending || wantedPending) return null;
    let found: EventRow | null = null;
    if (pending.anchorId !== null) {
      const idx = rowIndexOf(rows, pending.anchorId);
      if (idx >= 0 && idx + 1 < rows.length) found = rows[idx + 1];
    }
    if (!found && pending.anchorStartUs !== null) {
      found = rows.find((row) => row.startUs < pending.anchorStartUs!) ?? null;
    } else if (!found && pending.anchorId === null && rows.length > 0) {
      found = rows[0];
    }
    if (found) {
      this.pendingStep = null;
      return found;
    }
    if (!canLoadMore) {
      this.pendingStep = null;
    }
    return null;
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.pendingStep = null;
    this.syncPickedRow = null;
    this.cancelMidnight?.();
    this.cancelMidnight = null;
    this.clearAllFreshTimers();
    this.unsubHistory();
    this.unsubHistory = () => {};
    for (const unsub of this.unsubs) unsub();
    this.unsubs.length = 0;
    this.listeners.clear();
    this.knownOpenIds.clear();
    this.heldBackIds.clear();
    this.freshIds.clear();
    this.rowCache.clear();
    this.dayLabelCache.clear();
  }

  private scheduleMidnight(): void {
    this.cancelMidnight?.();
    this.cancelMidnight = null;
    if (this.disposed || !this.clock || !this.visibleValue) return;
    const nowUs = this.nowUsFn();
    const zone = this.live.timeZone;
    this.midnightZone = zone;
    const nextMidnightUs = localDaySpan(this.todayKey, zone).endUs;
    const rawMs = Math.ceil((nextMidnightUs - nowUs) / 1_000) + 50;
    const delayMs = Math.max(50, Math.min(rawMs, 24 * 3_600_000));
    this.cancelMidnight = this.clock.after(delayMs, () => {
      this.cancelMidnight = null;
      if (this.disposed || !this.visibleValue) return;
      this.syncDay();
      this.scheduleMidnight();
    });
  }

  private currentFilter(): IncidentFilter {
    return this.area ? areaFilterFor(this.cameraId, this.selectedClassesValue, this.area.query, this.plainMotionValue, this.includeCameraValue)
      : listFilterFor(this.cameraId, this.selectedClassesValue, this.plainMotionValue, this.includeCameraValue);
  }

  private syncQueries(): void {
    const filter = this.currentFilter();
    this.arrivals.setFilter(filter);
    this.history.setQuery({
      filter,
      days: this.queryDays,
      want: { days: this.loadedDaysValue },
    });
  }

  private onLiveChange(_change: LiveChange): void {
    if (this.disposed) return;
    const nextToday = localDayKeyOf(this.nowUsFn(), this.live.timeZone);
    if (nextToday !== this.todayKey) {
      this.todayKey = nextToday;
      this.syncDays();
      this.syncQueries();
      this.scheduleMidnight();
    } else if (this.live.timeZone !== this.midnightZone) {
      this.scheduleMidnight();
    }
    this.syncOpenArrivals(normalizeFilter(this.currentFilter()), this.effectiveParents());
    if (!this.classesRef && this.live.parents !== this.cacheLiveParents) this.rebuild();
  }

  private markFresh(id: string): void {
    if (this.disposed || this.reducedMotionValue || !this.visibleValue) return;
    this.freshIds.add(id);
    if (!this.clock) return;
    this.freshTimers.get(id)?.();
    const cancel = this.clock.after(NEW_EVENT_WASH_MS, () => {
      this.freshTimers.delete(id);
      this.clearFresh(id);
    });
    this.freshTimers.set(id, cancel);
  }

  private clearAllFreshTimers(): void {
    for (const cancel of this.freshTimers.values()) cancel();
    this.freshTimers.clear();
  }

  /** Records any newly opened mirror incidents and prunes closed IDs so `knownOpenIds` never grows unbounded. */
  private syncOpenArrivals(filter: ReturnType<typeof normalizeFilter>, parents: ClassParents): void {
    if (!this.live.isAvailable) {
      this.knownOpenIds.clear();
      return;
    }
    const open = this.live.open;
    for (const id of this.knownOpenIds) {
      if (!open.has(id)) this.knownOpenIds.delete(id);
    }
    for (const item of open.values()) {
      if (this.knownOpenIds.has(item.id)) continue;
      this.knownOpenIds.add(item.id);
      if (!matchesFilter(item, filter, parents)) continue;
      if (this.scrolledDownValue) this.heldBackIds.add(item.id);
      else this.markFresh(item.id);
    }
  }

  private effectiveParents(): ClassParents {
    return this.classesRef ? classParents(this.classesRef) : this.live.parents;
  }

  private rebuild(): void {
    if (this.disposed) return;
    const zone = this.live.timeZone;
    const nowUs = this.nowUsFn();
    const liveParents = this.classesRef ? null : this.live.parents;
    if (
      zone !== this.cacheZone ||
      this.classesRef !== this.cacheClasses ||
      this.zonesRef !== this.cacheZones ||
      liveParents !== this.cacheLiveParents
    ) {
      this.rowCache.clear();
      this.cacheZone = zone;
      this.cacheClasses = this.classesRef;
      this.cacheZones = this.zonesRef;
      this.cacheLiveParents = liveParents;
      this.cachedClassNames = classNamesMap(this.classesRef);
      this.cachedParents = this.effectiveParents();
    }
    const parents = this.cachedParents;
    const filter = normalizeFilter(this.currentFilter());
    this.syncOpenArrivals(filter, parents);
    const historyDays = this.history.days;
    const wantedCount = Math.min(this.loadedDaysValue, historyDays.length);
    const allWanted = this.loadedDaysValue >= this.queryDays.length;

    let heldIds: Set<string> | null = null;
    if (this.scrolledDownValue && (this.arrivals.items.length > 0 || this.heldBackIds.size > 0)) {
      heldIds = new Set<string>(this.heldBackIds);
      for (const item of this.arrivals.items) heldIds.add(item.id);
    }

    // Held arrivals stay in the items so they can join a row already shown (updated in place); a row of held arrivals
    // alone is left out and counted for the pill (`groupForRows`).
    const byId = new Map<string, IncidentItem>();
    const completeDayKeys = new Set<LocalDayKey>();
    const shownDayKeys = new Set<LocalDayKey>();
    let wantedPending = false;
    let firstDayLoading = false;
    let wantedRefused = 0;
    const stoppedOrUnavailable = this.history.status.kind === 'stopped' || this.history.status.kind === 'unavailable';

    for (let i = 0; i < wantedCount; i++) {
      const day = historyDays[i];
      if (day.state === 'complete') completeDayKeys.add(day.key);
      if (day.state === 'refused') wantedRefused++;
      if (day.state !== 'complete' && day.state !== 'refused') {
        if (!stoppedOrUnavailable) wantedPending = true;
        if (i === 0 && !stoppedOrUnavailable) firstDayLoading = true;
      }
      if (day.state === 'refused') continue;
      // Avoid showing partial mirror-only rows for day 0 while day 0's first page is still loading.
      if (i === 0 && day.state === 'loading') continue;
      shownDayKeys.add(day.key);
      for (const item of day.items) byId.set(item.id, item);
    }

    // Overlay open incidents on already-complete days in case an incident was already open before history subscribed.
    if (!firstDayLoading && this.live.isAvailable) {
      for (const item of this.live.openFor(this.cameraId)) {
        if (!matchesFilter(item, filter, parents)) continue;
        const dayKey = incidentDay(item, zone);
        if (!completeDayKeys.has(dayKey)) continue;
        const existing = byId.get(item.id);
        if (existing && existing.end_us != null) continue;
        byId.set(item.id, item);
      }
    }
    if (heldIds) {
      for (const item of this.arrivals.items) {
        if (!byId.has(item.id) && shownDayKeys.has(incidentDay(item, zone))) byId.set(item.id, item);
      }
    }

    let items: IncidentItem[];
    if (byId.size === 0) {
      items = [];
    } else {
      items = [...byId.values()];
      if (!isNewestFirst(items)) items.sort(newestFirst);
    }
    const grouped = groupForRows(items, zone, heldIds);
    const nextRowCache = new Map<IncidentItem, CachedRow>();
    const nextRows = buildGroupRowsCached(
      grouped.groups,
      zone,
      this.cachedClassNames,
      parents,
      this.zonesRef,
      this.freshIds,
      this.rowCache,
      nextRowCache,
    );
    this.rowCache = nextRowCache;

    const nowDayKey = localDayKeyOf(nowUs, zone);
    if (nowDayKey !== this.dayLabelTodayKey || zone !== this.dayLabelZone) {
      this.dayLabelCache.clear();
      this.dayLabelTodayKey = nowDayKey;
      this.dayLabelZone = zone;
    }
    let nextSections = groupRowsWithLabels(
      nextRows,
      (first) => {
        let label = this.dayLabelCache.get(first.dayKey);
        if (label === undefined) {
          label = formatDayLabel(first.startUs, nowUs, zone);
          this.dayLabelCache.set(first.dayKey, label);
        }
        return label;
      },
      this.sectionsValue,
    );
    // Not before the server has said that it has no events.
    if (this.area && completeDayKeys.has(this.area.day)) {
      nextSections = withPlayheadDay(nextSections, this.area.day, formatDayLabel(localDaySpan(this.area.day, zone).startUs, nowUs, zone));
    }
    const hasError = stoppedOrUnavailable || wantedRefused > 0;
    const nextHasActive = nextRows.some((row) => row.active);
    const nextCanLoadMore = !allWanted && !wantedPending && !stoppedOrUnavailable;
    const nextReachedEnd = allWanted && !wantedPending && !hasError;
    const nextLoadError = hasError && !wantedPending ? EVENTS_LOAD_ERROR_MESSAGE : null;
    // Keep skeletons showing while fewer than 30 days are loaded and empty (automatic paging keeps loading to 30).
    const emptyStillSearching = nextRows.length === 0 && !hasError && !allWanted;
    const nextLoading = nextRows.length === 0 && (wantedPending || emptyStillSearching);
    const nextLoadingMore = nextRows.length > 0 && wantedPending;
    // Rows, not incidents: the rows of held arrivals alone, capped once some were let go past MAX_ARRIVALS.
    const nextNewCount = this.scrolledDownValue ? newEventCountOf(grouped.held, this.arrivals, shownDayKeys) : 0;

    let nextEmpty: EventListEmptyState;
    if (nextRows.length > 0 || nextLoading) {
      nextEmpty = { kind: 'none' };
    } else if (nextLoadError !== null) {
      nextEmpty = { kind: 'error', message: nextLoadError };
    } else if (this.area) {
      const words = this.selectedClassesValue.map((cls) => CHIP_BY_CLASS[cls].plural);
      nextEmpty = { kind: words.length ? 'no-matches' : 'no-events', message: areaEmptyMessage(words) };
    } else if (this.selectedClassesValue.length > 0) {
      nextEmpty = {
        kind: 'no-matches',
        message: emptyFilterMessage(this.cameraNameValue, this.selectedClassesValue, this.loadedDaysValue),
      };
    } else {
      nextEmpty = { kind: 'no-events', message: noEventsMessage(this.plainMotionValue) };
    }

    const rowsChanged = !sameRows(this.rowsValue, nextRows);
    const sectionsChanged = rowsChanged || !sameSections(this.sectionsValue, nextSections);
    const metaChanged =
      nextHasActive !== this.hasActiveValue ||
      nextLoading !== this.loadingValue ||
      nextLoadingMore !== this.loadingMoreValue ||
      nextCanLoadMore !== this.canLoadMoreValue ||
      nextReachedEnd !== this.reachedEndValue ||
      nextLoadError !== this.loadErrorValue ||
      nextNewCount !== this.newEventCountValue ||
      nextEmpty.kind !== this.emptyStateValue.kind ||
      (nextEmpty.kind !== 'none' && this.emptyStateValue.kind !== 'none' && nextEmpty.message !== this.emptyStateValue.message);

    if (rowsChanged || sectionsChanged || metaChanged) {
      if (rowsChanged) this.rowsValue = nextRows;
      if (sectionsChanged) this.sectionsValue = nextSections;
      this.hasActiveValue = nextHasActive;
      this.loadingValue = nextLoading;
      this.loadingMoreValue = nextLoadingMore;
      this.canLoadMoreValue = nextCanLoadMore;
      this.reachedEndValue = nextReachedEnd;
      this.loadErrorValue = nextLoadError;
      this.newEventCountValue = nextNewCount;
      this.emptyStateValue = nextEmpty;

      for (const listener of [...this.listeners]) {
        if (this.disposed) return;
        if (this.listeners.has(listener)) listener();
      }
    }

    if (this.pendingStep && !wantedPending) {
      const onPick = this.pendingStep.onPick;
      const found = this.resolvePendingStep(this.rowsValue, wantedPending, this.canLoadMoreValue);
      if (found) {
        if (this.steppingNow) this.syncPickedRow = found;
        else onPick?.(found);
      } else if (this.pendingStep && this.canLoadMoreValue && !this.steppingNow) {
        // The loaded batch of days had no older row yet: keep loading until one is found or 30 days are reached.
        this.loadMore();
      }
    }
  }
}

export function isNewestFirst(items: readonly IncidentItem[]): boolean {
  for (let i = 1; i < items.length; i++) {
    if (newestFirst(items[i - 1], items[i]) > 0) return false;
  }
  return true;
}

function sameRowRefs(a: readonly EventRow[], b: readonly EventRow[]): boolean {
  return sameRefs(a, b);
}

function sameRefs<T>(a: readonly T[], b: readonly T[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function sameTags(a: readonly EventTag[], b: readonly EventTag[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].cls !== b[i].cls || a[i].label !== b[i].label) return false;
  }
  return true;
}

export function sameRows(a: readonly EventRow[], b: readonly EventRow[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (x === y) continue;
    if (
      x.id !== y.id ||
      x.item !== y.item ||
      !sameRefs(x.members, y.members) ||
      x.active !== y.active ||
      x.primaryClass !== y.primaryClass ||
      x.headline !== y.headline ||
      x.timeText !== y.timeText ||
      x.durationText !== y.durationText ||
      x.dayKey !== y.dayKey ||
      x.fresh !== y.fresh ||
      !sameTags(x.tags, y.tags)
    ) {
      return false;
    }
  }
  return true;
}

export function sameSections(a: readonly EventSection[], b: readonly EventSection[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].key !== b[i].key || a[i].label !== b[i].label || a[i].count !== b[i].count) return false;
  }
  return true;
}
