// Which event a press on a box opens. A box is a track; an event (an incident)
// lists the tracks in it (`track_ids`). In order:
// 1. an incident the page holds (the sign-in's live incidents, the screen's loaded ones) that has the track and covers
//    the picture's time;
// 2. else the server's incidents at that time, one that covers it;
// 3. else, for a parked car whose event ended while it stayed, the incidents from the track's own start
//    (`GET /tracks/{id}`) to the picture, newest first, following the server's pages for at most `PARKED_PAGES`. The
//    choice is made after each page: once older rows cannot change it, no more pages are read, and a later page that
//    fails or is stopped keeps what the pages read already found;
// 4. an incident that starts after the picture is never chosen;
// 5. a held incident that started before the picture is used only when the server cannot answer, so a cut-off
//    connection still opens something sensible.
// Every server step takes the press's signal, and a press that has ended asks nothing more. Plain TypeScript.
import type { IncidentItem, IncidentPage, IncidentsQuery, TrackDetail } from '../lib/sw/api';
import type { BoxHit } from '../lib/sw/box-paint';
import { regionEventId } from '../lib/sw/event-regions';
import type { Result } from '../lib/sw/control';

type Incident = Pick<IncidentItem, 'id' | 'camera_id' | 'start_us' | 'end_us' | 'track_ids'>;

/** How many pages of incidents the parked-track step reads at most (500 incidents a page). */
export const PARKED_PAGES = 4;

/** Whether the incident has the box's track: by the ID it has at the picture, or its first one (before a handover). */
export function hasTrack(item: Pick<IncidentItem, 'track_ids'>, hit: Pick<BoxHit, 'identity' | 'trackId'>): boolean {
  return item.track_ids.includes(hit.trackId) || item.track_ids.includes(hit.identity);
}

const withTrack = <T extends Incident>(items: Iterable<T>, hit: Pick<BoxHit, 'identity' | 'trackId'>, cameraId: string) =>
  [...items].filter((item) => item.camera_id === cameraId && hasTrack(item, hit));
const latest = <T extends Incident>(items: T[]) => items.length ? items.reduce((a, b) => (b.start_us > a.start_us ? b : a)) : null;

/**
 * The incident with the box's track on `cameraId` whose time covers `atUs` (the latest started, if an incident split
 * after ten minutes holds the track twice), or null.
 */
function coveringEvent<T extends Incident>(items: Iterable<T>, hit: Pick<BoxHit, 'identity' | 'trackId'>, cameraId: string, atUs: number): T | null {
  return latest(withTrack(items, hit, cameraId).filter((item) => item.start_us <= atUs && (item.end_us == null || atUs <= item.end_us)));
}

/**
 * The incident with the box's track on `cameraId` for the picture at `atUs`: the one covering it, else the latest that
 * started before it; never one that starts after it. Null when none.
 */
export function eventForTrack<T extends Incident>(items: Iterable<T>, hit: Pick<BoxHit, 'identity' | 'trackId'>, cameraId: string, atUs: number): T | null {
  const found = withTrack(items, hit, cameraId);
  return coveringEvent(found, hit, cameraId, atUs) ?? latest(found.filter((item) => item.start_us <= atUs));
}

/** The query for the camera's incidents that overlap the moment `atUs`. */
export function incidentsAt(cameraId: string, atUs: number): IncidentsQuery {
  return { cameras: cameraId, start_us: atUs, end_us: atUs + 1, limit: 500 };
}

type BoxEventSources = {
  /** The incidents the page holds now (the sign-in's open and recently ended ones, the screen's loaded ones). */
  known(): Iterable<IncidentItem>;
  /** `GET /incidents`. */
  fetch(query: IncidentsQuery, signal?: AbortSignal): Promise<Result<IncidentPage>>;
  /** `GET /tracks/{id}`. */
  track(id: string, signal?: AbortSignal): Promise<Result<TrackDetail>>;
};

/** What the server said: the incident, none (it answered and none fits), or that it could not answer. */
type Answer = { readonly item: IncidentItem | null } | 'unanswered';

/**
 * The event a press on `hit` opens, in the order above, at the picture's time (the hit's, else `fallbackUs`). Null
 * when no event has the track (one not in any event yet), when no time is known, or when `signal` ends the press.
 */
export async function findBoxEvent(hit: BoxHit, cameraId: string, fallbackUs: number | null, sources: BoxEventSources, signal?: AbortSignal): Promise<IncidentItem | null> {
  const regionId = regionEventId(hit.identity);
  if (regionId !== null) {
    for (const item of sources.known()) {
      if (item.id === regionId && item.camera_id === cameraId) return item;
    }
    return null;
  }
  const atUs = hit.ptsUs ?? fallbackUs;
  if (atUs === null || signal?.aborted) return null;
  const held = [...sources.known()];
  const covering = coveringEvent(held, hit, cameraId, atUs);
  if (covering) return covering;
  const answer = await askServer(hit, cameraId, atUs, sources, signal);
  if (signal?.aborted) return null;
  if (answer !== 'unanswered') return answer.item;
  return latest(withTrack(held, hit, cameraId).filter((item) => item.start_us <= atUs));
}

async function askServer(hit: BoxHit, cameraId: string, atUs: number, sources: BoxEventSources, signal?: AbortSignal): Promise<Answer> {
  const now = await sources.fetch(incidentsAt(cameraId, atUs), signal);
  if (signal?.aborted || !now.ok) return 'unanswered';
  const atPicture = coveringEvent(now.value.items, hit, cameraId, atUs);
  if (atPicture) return { item: atPicture };
  // The server gave every incident at the picture's moment, and none with the track covers it: none older does either.
  const noneCovers = !now.value.next_cursor;
  const track = await sources.track(hit.trackId, signal);
  if (signal?.aborted || !track.ok) return 'unanswered';
  if (track.value.camera_id !== cameraId || !(track.value.start_us < atUs)) return { item: null };
  const query: IncidentsQuery = { cameras: cameraId, start_us: track.value.start_us, end_us: atUs + 1, limit: 500, order: 'desc' };
  const found: IncidentItem[] = [];
  let best: IncidentItem | null = null;
  let cursor: string | null = null;
  for (let read = 0; read < PARKED_PAGES; read++) {
    const page = await sources.fetch(cursor ? { ...query, cursor } : query, signal);
    // A page that fails or is stopped: what the pages before it found, if anything.
    if (signal?.aborted || !page.ok) return best ? { item: best } : 'unanswered';
    found.push(...page.value.items);
    // Newest first: the first covering incident is the latest started that covers; with none covering, the first
    // incident with the track is the latest that started before the picture. Older rows change neither.
    const covering = coveringEvent(found, hit, cameraId, atUs);
    if (covering) return { item: covering };
    best = eventForTrack(found, hit, cameraId, atUs);
    if (best && noneCovers) return { item: best };
    cursor = page.value.next_cursor ?? null;
    if (!cursor) break;
  }
  return { item: best };
}
