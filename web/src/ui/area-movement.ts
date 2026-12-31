// Other movement (docs/api.md, GET /movement): what moved in an area on a day and is in none of the events the list has.
// Where plain motion events aren't rows of the list, they are in it too. A day is asked for only while its row is open.
// Plain TypeScript.
import type { IncidentItem, IncidentPage, IncidentsQuery, MovementPage, MovementQuery, MovementStretch } from '../lib/sw/api';
import type { Result } from '../lib/sw/control';
import { localDaySpan } from './timeline/days';
import type { LocalDayKey } from './timeline/timezone';
import { SEC_US } from './timeline/units';

/** `motion`: plain motion is no row of the list, so it is part of Other movement. */
export type MovementSearch = { readonly camera: string; readonly area: string; readonly timeZone: string; readonly motion: boolean };

export type MovementEntry = { readonly startUs: number; readonly endUs: number };

/** `closed`: not asked for. The count is known once it is `listed`. */
export type MovementState =
  | { readonly kind: 'closed' | 'loading' | 'failed' }
  | { readonly kind: 'listed'; readonly entries: readonly MovementEntry[]; readonly recordedFromUs: number | null };

const PAGE = 500;
export const MOVEMENT_CLOSED: MovementState = { kind: 'closed' };

/** The days whose row is open. */
export type OpenDays = ReadonlyMap<LocalDayKey, MovementState>;
export const NO_MOVEMENT: OpenDays = new Map();

/** The longest pause inside one entry: the server's inside a stretch (`JOIN_US`). */
const JOIN_US = 30 * SEC_US;

/**
 * What Other movement lists, newest first: the stretches that are in no event, and the plain motion events (`motion`), each
 * for as long as the record says that the area itself moved, or as the event did where there is no record. The server cuts a
 * stretch where an event begins or ends, so a movement partly in a plain motion event is put together again.
 */
export function movementEntries(stretches: readonly MovementStretch[], motion: readonly IncidentItem[]): MovementEntry[] {
  const inEvents = stretches.filter((each) => each.in_event);
  const all = stretches.filter((each) => !each.in_event).map((each) => ({ startUs: each.start_us, endUs: each.end_us, motion: false }));
  for (const event of motion) {
    const until = event.end_us ?? Infinity;
    const parts = inEvents.filter((each) => each.end_us > event.start_us && each.start_us < until);
    const startUs = parts.length ? Math.max(event.start_us, Math.min(...parts.map((each) => each.start_us)))
      : Math.max(event.activity_start_us, event.area_us ?? event.activity_start_us);
    const endUs = parts.length ? Math.min(until, Math.max(...parts.map((each) => each.end_us))) : Math.max(startUs + SEC_US, event.activity_end_us);
    all.push({ startUs, endUs, motion: true });
  }
  all.sort((a, b) => a.startUs - b.startUs);
  const joined: typeof all = [];
  for (const next of all) {
    const last = joined[joined.length - 1];
    // Not over the movement of another event, which is a row of the list.
    const one = last && (last.motion || next.motion) && next.startUs - last.endUs <= JOIN_US
      && (next.startUs <= last.endUs || !inEvents.some((each) => each.end_us > last.endUs && each.start_us < next.startUs));
    if (one) joined[joined.length - 1] = { startUs: last.startUs, endUs: Math.max(last.endUs, next.endUs), motion: true };
    else joined.push(next);
  }
  return joined.reverse().map(({ startUs, endUs }) => ({ startUs, endUs }));
}

type Ask<Q, R> = (query: Q, signal: AbortSignal) => Promise<Result<R>>;

export class AreaMovement {
  private search: MovementSearch | null = null;
  private days = NO_MOVEMENT;
  private readonly out = new Map<LocalDayKey, AbortController>();

  constructor(
    private readonly fetch: {
      readonly movement: Ask<MovementQuery, MovementPage>;
      readonly incidents: Ask<IncidentsQuery, IncidentPage>;
    },
    private readonly changed: (days: OpenDays) => void,
  ) {}

  /** What is searched for. Days that are open stay open for another outline, and are asked for again; null closes them all. */
  of(search: MovementSearch | null): void {
    const before = this.search;
    if (search?.camera === before?.camera && search?.area === before?.area && search?.timeZone === before?.timeZone && search?.motion === before?.motion) return;
    const open = [...this.days.keys()], same = search !== null && before?.camera === search.camera;
    this.dispose();
    this.search = search;
    this.days = NO_MOVEMENT;
    this.changed(this.days);
    if (same) for (const day of open) this.read(day);
  }

  toggle(day: LocalDayKey): void {
    if (!this.days.has(day)) return this.read(day);
    this.out.get(day)?.abort();
    this.out.delete(day);
    this.show(day, null);
  }

  retry(day: LocalDayKey): void {
    if (this.days.has(day)) this.read(day);
  }

  private show(day: LocalDayKey, state: MovementState | null): void {
    const days = new Map(this.days);
    if (state) days.set(day, state);
    else days.delete(day);
    this.days = days;
    this.changed(days);
  }

  private read(day: LocalDayKey): void {
    const search = this.search;
    if (!search) return;
    this.out.get(day)?.abort();
    const out = new AbortController();
    this.out.set(day, out);
    this.show(day, { kind: 'loading' });
    void this.pages(search, day, out.signal).catch(() => null).then((state) => {
      if (this.out.get(day) !== out) return;
      this.out.delete(day);
      this.show(day, state ?? { kind: 'failed' });
    });
  }

  private async pages({ camera, area, timeZone, motion }: MovementSearch, day: LocalDayKey, signal: AbortSignal): Promise<MovementState | null> {
    const { startUs, endUs } = localDaySpan(day, timeZone), range = { area, start_us: startUs, end_us: endUs, limit: PAGE };
    const [movement, events] = await Promise.all([
      allPages((page) => this.fetch.movement({ camera, ...range, ...page }, signal), signal),
      motion ? allPages((page) => this.fetch.incidents({ cameras: camera, kinds: 'motion', ...range, ...page }, signal), signal) : [],
    ]);
    if (!movement || !events) return null;
    // An event from the day before that goes on into this one is in that day's.
    const own = events.flatMap((page) => page.items).filter((item) => item.start_us >= startUs);
    return { kind: 'listed', entries: movementEntries(movement.flatMap((page) => page.items), own), recordedFromUs: movement[0].recorded_from_us ?? null };
  }

  dispose(): void {
    for (const out of this.out.values()) out.abort();
    this.out.clear();
  }
}

/** A day has a few pages at most: a stretch and the pause after it take half a minute. */
async function allPages<P extends { next_cursor?: string | null }>(ask: (page: { cursor?: string }) => Promise<Result<P>>, signal: AbortSignal): Promise<P[] | null> {
  const pages: P[] = [];
  let cursor: string | null | undefined;
  do {
    const reply = await ask(cursor ? { cursor } : {});
    if (!reply.ok || signal.aborted) return null;
    pages.push(reply.value);
    cursor = reply.value.next_cursor;
  } while (cursor);
  return pages;
}
