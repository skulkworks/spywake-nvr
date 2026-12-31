/**
 * Adapts the incident data (`LiveIncidents` and `IncidentHistory`) into the timeline track's `TimelineEvent`
 * array for one camera and a visible time range. Plain TypeScript with no Svelte or DOM.
 *
 * - Reads real incidents from `IncidentHistory` at every zoom span (5 min to 24 h) for every local day overlapping
 *   the view plus the calendar day before the first day in view (an incident belongs to the local day it starts on,
 *   so one starting at 23:30 and running past midnight lives only in the earlier day), overlaid with open and closing
 *   incidents from `LiveIncidents`. Clusters at zoomed-out spans are built by `buildTrackItems` over these real
 *   incidents.
 * - Drawn ranges are `start_us` to `end_us` (server pre-roll and post-roll included; the client never pads).
 *   For open or closing incidents where `end_us` is null, `activity_end_us` provides the floor for `endUs`, and open
 *   events grow with `nowUs` through `effectiveEventEndUs`.
 */
import type { IncidentItem, TrackClass } from '../../lib/sw/api';
import { itemOpensUs } from '../area-search';
import { ALL_EVENT_KINDS, classParents, countsAsVehicle, isLeftObjectKind, OBJECT_AND_LEFT_KINDS, topClass, type ClassParents } from '../events/filter';
import type { HistoryDay, IncidentHistory } from '../events/history';
import type { LiveIncidents } from '../events/live';
import { daysInInterval } from './days';
import {
  MARK_CLASS_ORDER,
  type EventClass,
  type MarkEventClass,
  type PlainMotionSetting,
  type PrimaryEventClass,
  type TimelineEvent,
} from './events';
import { addCalendarDays, localDateKey, type LocalDayKey } from './timezone';

export interface TrackEventsRange {
  readonly cameraId: string;
  readonly startUs: number;
  readonly endUs: number;
  /** Plain motion setting: `'faint'` (default) and `'listed'` draw motion ticks; `'hidden'` omits them. */
  readonly plainMotion?: PlainMotionSetting;
  /** Whether the server advertises `incidents.camera_events`: asks for `camera` in `kinds`. */
  readonly includeCamera?: boolean;
  /** The server's time in µs: how far an open event is drawn, and where one that has just closed stays. */
  readonly nowUs?: number;
  /** An area search: only what reached the outline (`areaQuery`). */
  readonly area?: string;
}

export interface TrackEventsOptions {
  readonly live: LiveIncidents;
  readonly history: IncidentHistory;
  /** Optional `/info.classes` for species names in headlines and top-level class names. */
  readonly classes?: readonly TrackClass[];
}

const EMPTY_EVENTS: readonly TimelineEvent[] = [];
const EMPTY_INCIDENTS: readonly IncidentItem[] = [];
const EMPTY_DAYS: readonly LocalDayKey[] = [];

const TOP_CODE_TO_CLASS: Readonly<Record<number, PrimaryEventClass>> = {
  1: 'person',
  2: 'vehicle',
  3: 'animal',
};

const TOP_NAME_TO_CLASS: Readonly<Record<string, PrimaryEventClass>> = {
  person: 'person',
  vehicle: 'vehicle',
  animal: 'animal',
};

/** Builds a code-to-name lookup map from `/info.classes`. */
function classNamesOf(classes: readonly TrackClass[] | undefined): ReadonlyMap<number, string> {
  const out = new Map<number, string>();
  for (const entry of classes ?? []) out.set(entry.code, entry.name);
  return out;
}

/** Resolves a server class code (or species code) to a track primary class via `topClass` and `/info.classes`. */
export function classCodeToPrimary(
  code: number,
  parents: ClassParents,
  classNames?: ReadonlyMap<number, string>,
): PrimaryEventClass | null {
  const top = topClass(code, parents);
  const name = classNames?.get(top)?.toLowerCase();
  if (name && name in TOP_NAME_TO_CLASS) return TOP_NAME_TO_CLASS[name];
  return TOP_CODE_TO_CLASS[top] ?? null;
}

const DEFAULT_CLASS_LABEL: Readonly<Record<EventClass, string>> = {
  person: 'Person',
  vehicle: 'Vehicle',
  animal: 'Animal',
  camera: 'Camera event',
  left_object: 'Left object',
  unknown: 'Unknown',
  motion: 'Motion',
};

const CAMERA_KIND_LABEL: Readonly<Record<string, string>> = {
  person: 'Person (camera)',
  vehicle: 'Vehicle (camera)',
  motion: 'Motion (camera)',
  line_crossing: 'Line crossing (camera)',
  intrusion: 'Intrusion (camera)',
};

function capitalize(text: string): string {
  return text.length > 0 ? text[0].toUpperCase() + text.slice(1) : text;
}

/** Display title for a camera-reported incident (`kind === 'camera'`), from its `camera_kind`. */
export function cameraEventLabel(cameraKind?: string | null): string {
  const key = cameraKind?.trim().toLowerCase();
  if (!key) return DEFAULT_CLASS_LABEL.camera;
  const known = CAMERA_KIND_LABEL[key];
  if (known) return known;
  return `${capitalize(key.replace(/[_-]+/g, ' '))} (camera)`;
}

/** Primary display class for an incident (for mark priority, thumbnail icon and colour). */
export function primaryEventClass(
  item: { readonly kind: string; readonly classes: readonly number[] },
  parents: ClassParents,
  classNames?: ReadonlyMap<number, string>,
): EventClass {
  if (item.kind === 'motion') return 'motion';
  if (item.kind === 'camera') return 'camera';
  if (isLeftObjectKind(item.kind)) return 'left_object';
  const present = new Set<MarkEventClass>();
  for (const code of item.classes) {
    present.add(classCodeToPrimary(code, parents, classNames) ?? 'unknown');
  }
  for (const cls of MARK_CLASS_ORDER) {
    if (present.has(cls)) return cls;
  }
  return 'unknown';
}

/**
 * Class label for an incident's headline: the primary class's species when named in `/info.classes`, else the
 * primary class's own name, else the default display word. Shared by timeline marks and the events list.
 */
export function primaryClassLabel(
  item: { readonly kind: string; readonly classes: readonly number[]; readonly camera_kind?: string | null },
  parents: ClassParents,
  classNames?: ReadonlyMap<number, string>,
  primaryOverride?: EventClass,
): string {
  if (item.kind === 'motion') return DEFAULT_CLASS_LABEL.motion;
  if (item.kind === 'camera') return cameraEventLabel(item.camera_kind);
  if (item.kind === 'left_object') return DEFAULT_CLASS_LABEL.left_object;
  if (item.kind === 'object_removed') return 'Object removed';
  const primary = (primaryOverride && primaryOverride !== 'motion'
    ? primaryOverride
    : primaryEventClass(item, parents, classNames)) as MarkEventClass;
  let speciesName: string | undefined;
  let directName: string | undefined;
  for (const code of item.classes) {
    const mapped = classCodeToPrimary(code, parents, classNames) ?? 'unknown';
    if (mapped !== primary) continue;
    const top = topClass(code, parents);
    const name = classNames?.get(code)?.trim();
    if (top !== code && name) {
      speciesName ??= name;
    } else if (name) {
      directName ??= name;
    }
  }
  // A plain person beside a cyclist is somebody else, so says more than the kind; a plain animal is the same one, less well known.
  const chosen = primary === 'person' ? directName ?? speciesName : speciesName ?? directName;
  return chosen ? capitalize(chosen) : DEFAULT_CLASS_LABEL[primary];
}

/**
 * Converts one server `IncidentItem` into a `TimelineEvent`.
 * Uses `start_us..end_us` (no client padding) and falls back to `activity_end_us` when `end_us` is null.
 */
export function incidentToTimelineEvent(
  item: IncidentItem,
  parents: ClassParents,
  options?: { readonly active?: boolean; readonly classNames?: ReadonlyMap<number, string>; readonly endUs?: number },
): TimelineEvent {
  const event = plainEvent(item, parents, options);
  const opensUs = itemOpensUs(item);
  return opensUs === undefined ? event : { ...event, opensUs };
}

function plainEvent(
  item: IncidentItem,
  parents: ClassParents,
  options?: { readonly active?: boolean; readonly classNames?: ReadonlyMap<number, string>; readonly endUs?: number },
): TimelineEvent {
  const active = options?.active ?? item.end_us == null;
  const classNames = options?.classNames;
  const endUs = options?.endUs ?? item.end_us ?? Math.max(item.start_us, item.activity_end_us);

  if (item.kind === 'motion') {
    return {
      id: item.id,
      startUs: item.start_us,
      endUs: Math.max(item.start_us, endUs),
      classes: ['motion'],
      ...(active ? { active: true } : {}),
    };
  }

  if (item.kind === 'camera') {
    return {
      id: item.id,
      startUs: item.start_us,
      endUs: Math.max(item.start_us, endUs),
      classes: ['camera'],
      ...(active ? { active: true } : {}),
      headline: cameraEventLabel(item.camera_kind),
    };
  }

  if (isLeftObjectKind(item.kind)) {
    const baseLabel = primaryClassLabel(item, parents, classNames);
    const headline = item.with_person ? `${baseLabel} · with a person` : baseLabel;
    return {
      id: item.id,
      startUs: item.start_us,
      endUs: Math.max(item.start_us, endUs),
      classes: ['left_object'],
      ...(active ? { active: true } : {}),
      headline,
    };
  }

  const present = new Set<MarkEventClass>();
  for (const code of item.classes) {
    present.add(classCodeToPrimary(code, parents, classNames) ?? 'unknown');
  }

  // An object incident is always a mark, never plain motion: unknown or future server classes draw in --sw-unknown.
  const ordered: MarkEventClass[] = MARK_CLASS_ORDER.filter((cls) => present.has(cls));
  const classes: readonly MarkEventClass[] = ordered.length > 0 ? ordered : ['unknown'];
  const headline = primaryClassLabel(item, parents, classNames, classes[0]);
  const rider = !present.has('vehicle') && item.classes.some((code) => countsAsVehicle(code, parents));

  return {
    id: item.id,
    startUs: item.start_us,
    endUs: Math.max(item.start_us, endUs),
    classes,
    ...(rider ? { rider: true } : {}),
    ...(active ? { active: true } : {}),
    headline,
  };
}

/** The mirror's row of an event, with when it reached the area as the server's list has it. */
const withArea = (item: IncidentItem, listed: IncidentItem | undefined): IncidentItem =>
  (listed?.area_us == null ? item : { ...item, area_us: listed.area_us });

function sameStrings(a: readonly string[], b: readonly string[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function sameIncidents(a: readonly IncidentItem[], b: readonly IncidentItem[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function sameClosingFor(
  map: ReadonlyMap<string, IncidentItem>,
  cameraId: string,
  prev: readonly IncidentItem[],
): boolean {
  let count = 0;
  for (const item of map.values()) {
    if (item.camera_id !== cameraId) continue;
    if (count >= prev.length || prev[count] !== item) return false;
    count++;
  }
  return count === prev.length;
}

function collectClosingFor(map: ReadonlyMap<string, IncidentItem>, cameraId: string): readonly IncidentItem[] {
  let out: IncidentItem[] | null = null;
  for (const item of map.values()) {
    if (item.camera_id !== cameraId) continue;
    (out ??= []).push(item);
  }
  return out ?? EMPTY_INCIDENTS;
}

function sameEvents(a: readonly TimelineEvent[], b: readonly TimelineEvent[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.startUs !== y.startUs ||
      x.endUs !== y.endUs ||
      x.opensUs !== y.opensUs ||
      Boolean(x.active) !== Boolean(y.active) ||
      Boolean(x.rider) !== Boolean(y.rider) ||
      x.headline !== y.headline ||
      !sameStrings(x.classes, y.classes)
    ) {
      return false;
    }
  }
  return true;
}

function sameLeftObjects(a: readonly IncidentItem[], b: readonly IncidentItem[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.kind !== y.kind ||
      x.start_us !== y.start_us ||
      x.end_us !== y.end_us ||
      x.activity_start_us !== y.activity_start_us ||
      x.region?.x !== y.region?.x ||
      x.region?.y !== y.region?.y ||
      x.region?.width !== y.region?.width ||
      x.region?.height !== y.region?.height
    ) return false;
  }
  return true;
}

/**
 * Feeds one camera's timeline track from `LiveIncidents` and `IncidentHistory` at every zoom span.
 * Subscribes once to each loader, unsubscribes on `dispose()`, and returns the exact same `events` array with no
 * notification or allocation whenever nothing affecting the current camera and view changed.
 */
export class TrackEvents {
  private readonly live: LiveIncidents;
  private readonly history: IncidentHistory;
  private readonly listeners = new Set<() => void>();
  private readonly unsubs: Array<() => void>;

  private classNames: ReadonlyMap<number, string>;
  private extraParents: ClassParents | null;
  private classesRef: readonly TrackClass[] | undefined;

  private range: TrackEventsRange | null = null;
  private eventsValue: readonly TimelineEvent[] = EMPTY_EVENTS;
  private leftObjectsValue: readonly IncidentItem[] = EMPTY_INCIDENTS;

  // Snapshot of the inputs `eventsValue` was built from, so unchanged pans or unrelated camera changes allocate nothing.
  private snapAvailable: boolean;
  private snapTimeZone: string;
  private snapParents: ClassParents;
  private snapCameraId: string | null = null;
  private snapPlainMotion: PlainMotionSetting = 'faint';
  private snapIncludeCamera = false;
  private snapArea: string | undefined;
  private snapQueryDays: readonly LocalDayKey[] = EMPTY_DAYS;
  // Exact [start, end) bounds of the first and last overlapping local days in `snapQueryDays`, so `setRange`
  // inside the same days finishes in four numeric checks with zero allocations or timezone lookups.
  private snapHasDayBounds = false;
  private snapFirstDayStartUs = 0;
  private snapFirstDayEndUs = 0;
  private snapLastDayStartUs = 0;
  private snapLastDayEndUs = 0;
  private snapHistoryDays: readonly HistoryDay[] | null = null;
  private snapOpen: readonly IncidentItem[] = EMPTY_INCIDENTS;
  private snapClosing: readonly IncidentItem[] = EMPTY_INCIDENTS;
  /** Highest drawn end per currently open incident, so closing freezes there until the final row lands. */
  private readonly openDrawnEndUs = new Map<string, number>();
  /** Frozen end per currently closing incident (while its final row with `end_us` is fetched). */
  private readonly closingEndUs = new Map<string, number>();

  private batchDepth = 0;
  private dirty = false;
  private disposed = false;

  constructor(options: TrackEventsOptions) {
    this.live = options.live;
    this.history = options.history;
    this.classesRef = options.classes;
    this.classNames = classNamesOf(options.classes);
    this.extraParents = options.classes ? classParents(options.classes) : null;
    this.snapAvailable = this.live.isAvailable;
    this.snapTimeZone = this.live.timeZone;
    this.snapParents = this.effectiveParents();

    this.unsubs = [
      this.live.subscribe(() => this.onSourceChange()),
      this.history.subscribe(() => this.onSourceChange()),
    ];
  }

  /** The track's current events; identical reference until something changes. */
  get events(): readonly TimelineEvent[] {
    return this.eventsValue;
  }

  /** `left_object` and `object_removed` incidents with a region in the current range; identical reference until changed. */
  get leftObjects(): readonly IncidentItem[] {
    return this.leftObjectsValue;
  }

  /** Whether the server advertises `analysis.v1`. */
  get isAvailable(): boolean {
    return this.live.isAvailable;
  }

  /** Updates `/info.classes` when `/info` is read again. */
  setClasses(classes: readonly TrackClass[]): void {
    if (this.disposed || classes === this.classesRef) return;
    this.classesRef = classes;
    this.classNames = classNamesOf(classes);
    this.extraParents = classParents(classes);
    this.batch(() => this.rebuild(true));
  }

  /** Sets the camera, visible time interval and plain-motion setting for the track. */
  setRange(range: TrackEventsRange): void {
    if (this.disposed) return;
    const plainMotion: PlainMotionSetting = range.plainMotion ?? 'faint';
    const includeCamera = range.includeCamera ?? false;
    const zone = this.live.timeZone;

    if (
      this.snapCameraId === range.cameraId &&
      this.snapPlainMotion === plainMotion &&
      this.snapIncludeCamera === includeCamera &&
      this.snapArea === range.area &&
      this.snapTimeZone === zone &&
      this.snapAvailable === this.live.isAvailable &&
      this.sameRangeDays(range.startUs, range.endUs)
    ) {
      this.range = range;
      if (this.snapOpen.length > 0) this.recordOpenEnds(this.snapOpen);
      return;
    }

    this.range = range;
    this.batch(() => {
      this.snapCameraId = range.cameraId;
      this.snapPlainMotion = plainMotion;
      this.snapIncludeCamera = includeCamera;
      this.snapArea = range.area;
      this.syncQuery(range, plainMotion, includeCamera);
      this.rebuild(true);
    });
  }

  /** Calls `listener` once after every change to `events` or `leftObjects`. Returns unsubscribe. */
  subscribe(listener: () => void): () => void {
    if (this.disposed) return () => {};
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Unsubscribes from every loader and drops all listeners; later calls do nothing. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const unsub of this.unsubs) unsub();
    this.unsubs.length = 0;
    this.listeners.clear();
    this.openDrawnEndUs.clear();
    this.closingEndUs.clear();
  }

  private effectiveParents(): ClassParents {
    return this.extraParents ?? this.live.parents;
  }

  private batch(run: () => void): void {
    this.batchDepth++;
    try {
      run();
    } finally {
      this.batchDepth--;
    }
    if (this.batchDepth === 0 && this.dirty) {
      this.dirty = false;
      for (const listener of [...this.listeners]) {
        if (this.disposed) return;
        if (this.listeners.has(listener)) listener();
      }
    }
  }

  private sameRangeDays(startUs: number, endUs: number): boolean {
    if (endUs <= startUs) return !this.snapHasDayBounds && this.snapQueryDays.length === 0;
    if (!this.snapHasDayBounds) return false;
    return (
      startUs >= this.snapFirstDayStartUs &&
      startUs < this.snapFirstDayEndUs &&
      endUs > this.snapLastDayStartUs &&
      endUs <= this.snapLastDayEndUs
    );
  }

  private syncQuery(range: TrackEventsRange, plainMotion: PlainMotionSetting, includeCamera: boolean): void {
    const zone = this.live.timeZone;
    const baseKinds = plainMotion === 'hidden' ? OBJECT_AND_LEFT_KINDS : ALL_EVENT_KINDS;
    const kinds = includeCamera ? ['camera', ...baseKinds] : baseKinds;
    const spans = daysInInterval(range.startUs, range.endUs, zone);
    let days: LocalDayKey[];
    if (spans.length === 0) {
      this.snapHasDayBounds = false;
      days = [];
    } else {
      const first = spans[0];
      const last = spans[spans.length - 1];
      this.snapHasDayBounds = true;
      this.snapFirstDayStartUs = first.startUs;
      this.snapFirstDayEndUs = first.endUs;
      this.snapLastDayStartUs = last.startUs;
      this.snapLastDayEndUs = last.endUs;
      const before = localDateKey(addCalendarDays(first.date, -1));
      days = new Array(spans.length + 1);
      for (let i = 0; i < spans.length; i++) {
        days[i] = spans[spans.length - 1 - i].key;
      }
      days[spans.length] = before;
    }
    this.snapQueryDays = days;
    this.history.setQuery({
      filter: { cameras: [range.cameraId], kinds, ...(range.area ? { area: range.area } : {}) },
      days,
      want: { days: days.length },
    });
  }

  private onSourceChange(): void {
    if (this.disposed || !this.range) return;
    this.batch(() => {
      if (this.live.timeZone !== this.snapTimeZone && this.range) {
        this.syncQuery(this.range, this.snapPlainMotion, this.snapIncludeCamera);
      }
      this.rebuild(false);
    });
  }

  /** Before a range names the time, an open event ends where its activity does. */
  private get nowUs(): number { return this.range?.nowUs ?? -Infinity; }

  private recordOpenEnds(openForCam: readonly IncidentItem[]): void {
    for (const item of openForCam) {
      const prev = this.openDrawnEndUs.get(item.id) ?? -Infinity;
      const next = Math.max(prev, item.start_us, item.activity_end_us, this.nowUs);
      this.openDrawnEndUs.set(item.id, next);
    }
  }

  private rebuild(force: boolean): void {
    const range = this.range;
    if (!range) return;

    const available = this.live.isAvailable;
    const zone = this.live.timeZone;
    const parents = this.effectiveParents();
    const cameraId = range.cameraId;
    const plainMotion = this.snapPlainMotion;

    if (!available) {
      this.snapAvailable = false;
      this.snapTimeZone = zone;
      this.snapParents = parents;
      this.snapOpen = EMPTY_INCIDENTS;
      this.snapClosing = EMPTY_INCIDENTS;
      this.snapHistoryDays = null;
      this.openDrawnEndUs.clear();
      this.closingEndUs.clear();
      if (this.eventsValue !== EMPTY_EVENTS) {
        this.eventsValue = EMPTY_EVENTS;
        this.dirty = true;
      }
      if (this.leftObjectsValue !== EMPTY_INCIDENTS) {
        this.leftObjectsValue = EMPTY_INCIDENTS;
        this.dirty = true;
      }
      return;
    }

    const openForCam = this.live.openFor(cameraId);
    const closingUnchanged = sameClosingFor(this.live.closing, cameraId, this.snapClosing);
    const historyDays = this.history.days;

    if (
      !force &&
      available === this.snapAvailable &&
      zone === this.snapTimeZone &&
      parents === this.snapParents &&
      sameIncidents(openForCam, this.snapOpen) &&
      closingUnchanged &&
      historyDays === this.snapHistoryDays
    ) {
      return;
    }

    this.snapAvailable = available;
    this.snapTimeZone = zone;
    this.snapParents = parents;
    this.snapOpen = openForCam;
    if (!closingUnchanged) this.snapClosing = collectClosingFor(this.live.closing, cameraId);
    this.snapHistoryDays = historyDays;

    const { events: next, leftObjects: nextLeft } = this.buildIncidentEvents(parents, plainMotion, historyDays, openForCam, this.snapClosing);
    const published = next.length === 0 ? EMPTY_EVENTS : next;
    const publishedLeft = nextLeft.length === 0 ? EMPTY_INCIDENTS : nextLeft;
    if (!sameEvents(this.eventsValue, published)) {
      this.eventsValue = published;
      this.dirty = true;
    }
    if (!sameLeftObjects(this.leftObjectsValue, publishedLeft)) {
      this.leftObjectsValue = publishedLeft;
      this.dirty = true;
    }
  }

  private buildIncidentEvents(
    parents: ClassParents,
    plainMotion: PlainMotionSetting,
    historyDays: readonly HistoryDay[],
    openForCam: readonly IncidentItem[],
    closingForCam: readonly IncidentItem[],
  ): { events: TimelineEvent[]; leftObjects: IncidentItem[] } {
    const byId = new Map<string, { item: IncidentItem; active: boolean; endUs?: number }>();

    for (const day of historyDays) {
      for (const item of day.items) {
        if (plainMotion === 'hidden' && item.kind === 'motion') continue;
        byId.set(item.id, { item, active: false });
      }
    }

    const closingIds = new Set<string>();
    for (const item of closingForCam) {
      closingIds.add(item.id);
      if (plainMotion === 'hidden' && item.kind === 'motion') continue;
      const existing = byId.get(item.id);
      if (existing && existing.item.end_us != null) continue;
      // Only the server says what reached an area, and then the event is among its days.
      if (this.snapArea && !existing) continue;
      let frozen = this.closingEndUs.get(item.id);
      if (frozen === undefined) {
        frozen = Math.max(
          item.start_us,
          item.activity_end_us,
          this.openDrawnEndUs.get(item.id) ?? -Infinity,
          this.nowUs,
        );
        this.closingEndUs.set(item.id, frozen);
      }
      byId.set(item.id, { item: withArea(item, existing?.item), active: false, endUs: frozen });
    }
    for (const id of this.closingEndUs.keys()) {
      if (!closingIds.has(id)) this.closingEndUs.delete(id);
    }

    const openIds = new Set<string>();
    for (const item of openForCam) {
      openIds.add(item.id);
      const prev = this.openDrawnEndUs.get(item.id) ?? -Infinity;
      this.openDrawnEndUs.set(item.id, Math.max(prev, item.start_us, item.activity_end_us, this.nowUs));
      if (plainMotion === 'hidden' && item.kind === 'motion') continue;
      const existing = byId.get(item.id);
      if (existing && existing.item.end_us != null) continue;
      if (this.snapArea && !existing) continue;
      byId.set(item.id, { item: withArea(item, existing?.item), active: true });
    }
    for (const id of this.openDrawnEndUs.keys()) {
      if (!openIds.has(id)) this.openDrawnEndUs.delete(id);
    }

    if (byId.size === 0) return { events: [], leftObjects: [] };
    const out: TimelineEvent[] = [];
    const leftObjects: IncidentItem[] = [];
    for (const { item, active, endUs } of byId.values()) {
      out.push(incidentToTimelineEvent(item, parents, { active, classNames: this.classNames, endUs }));
      if (isLeftObjectKind(item.kind) && item.region != null) leftObjects.push(item);
    }
    out.sort((a, b) => a.startUs - b.startUs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
    leftObjects.sort((a, b) => a.start_us - b.start_us || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
    return { events: out, leftObjects };
  }
}
