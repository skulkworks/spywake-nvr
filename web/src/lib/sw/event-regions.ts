import type { IncidentItem, Region } from './api';
import type { DrawnBox } from './overlays';

/** A `left_object` or `object_removed` incident's region box drawn over video pictures. */
export type EventRegion = {
  /** Incident ID. */
  readonly id: string;
  readonly kind: 'left_object' | 'object_removed';
  readonly region: Region;
  readonly startUs: number;
  /** Inclusive end time, or null while open. */
  readonly endUs: number | null;
  /** Activity start (appearance or removal start), used for the focused hover label's seen-for duration. */
  readonly activityStartUs: number;
  /** True when the user opened this event, so its covering first frame just before `startUs` keeps the box. */
  readonly selected?: boolean;
};

/** How far before `startUs` a selected event's covering first frame may sit (1 s covers 1 fps streams). */
export const COVERING_FRAME_SLACK_US = 1_000_000;

export const EVENT_REGION_PREFIX = 'region:';

export function eventRegionIdentity(id: string): string {
  return `${EVENT_REGION_PREFIX}${id}`;
}

export function regionEventId(identity: string): string | null {
  return identity.startsWith(EVENT_REGION_PREFIX) ? identity.slice(EVENT_REGION_PREFIX.length) : null;
}

function isRegionItem(item: IncidentItem | null | undefined): item is IncidentItem & { kind: 'left_object' | 'object_removed'; region: Region } {
  return !!item && (item.kind === 'left_object' || item.kind === 'object_removed') && item.region != null;
}

/** Whether `entry` applies to the picture at `ptsUs`. */
export function eventRegionActiveAt(entry: EventRegion, ptsUs: number): boolean {
  const from = entry.selected ? entry.startUs - COVERING_FRAME_SLACK_US : entry.startUs;
  if (ptsUs < from) return false;
  return entry.endUs === null || ptsUs <= entry.endUs;
}

/** The active region boxes at `ptsUs`, shaped as `DrawnBox` values for `BoxPainter`. */
export function regionBoxesAt(regions: readonly EventRegion[], ptsUs: number): DrawnBox[] {
  if (!regions.length) return [];
  const counts = new Map<EventRegion['kind'], number>();
  const out: DrawnBox[] = [];
  for (const entry of regions) {
    if (!eventRegionActiveAt(entry, ptsUs)) continue;
    const { x, y, width, height } = entry.region;
    if (!(width > 0 && height > 0) || !Number.isFinite(x) || !Number.isFinite(y) || !Number.isFinite(width) || !Number.isFinite(height)) continue;
    const number = (counts.get(entry.kind) ?? 0) + 1;
    counts.set(entry.kind, number);
    const id = eventRegionIdentity(entry.id);
    out.push({
      identity: id,
      trackId: id,
      x,
      y,
      width,
      height,
      classCode: entry.kind === 'left_object' ? -1 : -2,
      parent: 0,
      className: entry.kind,
      confidence: 1,
      status: 'measured',
      dashed: entry.kind === 'object_removed',
      still: false,
      opacity: 1,
      number,
      firstUs: entry.activityStartUs,
      measuredUs: ptsUs,
      eventRegion: entry.kind,
    });
  }
  return out;
}

/** Adds active region boxes to `trackBoxes` when `boxesOn` is true; hides them all when false. */
export function mergeRegionBoxes(
  trackBoxes: readonly DrawnBox[],
  regions: readonly EventRegion[],
  ptsUs: number,
  boxesOn: boolean,
): readonly DrawnBox[] {
  if (!boxesOn || !regions.length) return trackBoxes;
  const extra = regionBoxesAt(regions, ptsUs);
  return extra.length ? [...trackBoxes, ...extra] : trackBoxes;
}

export function sameEventRegions(a: readonly EventRegion[], b: readonly EventRegion[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.kind !== y.kind ||
      x.startUs !== y.startUs ||
      x.endUs !== y.endUs ||
      x.activityStartUs !== y.activityStartUs ||
      Boolean(x.selected) !== Boolean(y.selected) ||
      x.region.x !== y.region.x ||
      x.region.y !== y.region.y ||
      x.region.width !== y.region.width ||
      x.region.height !== y.region.height
    ) return false;
  }
  return true;
}

/** Collects, deduplicates and sorts `left_object`/`object_removed` regions across the camera screen's sources. */
export function collectEventRegions(sources: {
  readonly track: readonly IncidentItem[];
  readonly rows: readonly { readonly members: readonly IncidentItem[] }[];
  readonly embed?: IncidentItem | null;
  readonly linked?: IncidentItem | null;
  readonly selectedId: string | null;
}): EventRegion[] {
  const byId = new Map<string, EventRegion>();
  const add = (item: IncidentItem | null | undefined) => {
    if (!isRegionItem(item)) return;
    byId.set(item.id, {
      id: item.id,
      kind: item.kind,
      region: item.region,
      startUs: item.start_us,
      endUs: item.end_us ?? null,
      activityStartUs: item.activity_start_us,
      selected: item.id === sources.selectedId,
    });
  };
  for (const item of sources.track) add(item);
  for (const row of sources.rows) for (const member of row.members) add(member);
  add(sources.embed);
  if (sources.linked && sources.linked.id === sources.selectedId) add(sources.linked);
  const out = [...byId.values()];
  out.sort((a, b) => a.startUs - b.startUs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  return out;
}
