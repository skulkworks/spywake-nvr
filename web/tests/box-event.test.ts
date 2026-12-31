import { describe, expect, it } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery, TrackDetail } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { eventForTrack, findBoxEvent, hasTrack, incidentsAt, PARKED_PAGES } from '../src/ui/box-event';

const incident = (id: string, start: number, end: number | null, tracks: string[], camera = 'cam'): IncidentItem =>
  ({ id, camera_id: camera, start_us: start, end_us: end, track_ids: tracks } as unknown as IncidentItem);
const page = (items: IncidentItem[]): Result<IncidentPage> => ({ ok: true, value: { items, next_cursor: null } as unknown as IncidentPage, headers: new Headers(), status: 200 });

describe('the event a box opens', () => {
  it('matches the track by the ID it has at the picture or its first one', () => {
    expect(hasTrack({ track_ids: ['b'] }, { identity: 'a', trackId: 'b' })).toBe(true);
    expect(hasTrack({ track_ids: ['a'] }, { identity: 'a', trackId: 'b' })).toBe(true);
    expect(hasTrack({ track_ids: ['c'] }, { identity: 'a', trackId: 'b' })).toBe(false);
  });

  it('takes the event that covers the picture, else the latest before it, never one after it, on this camera only', () => {
    const items = [incident('early', 0, 100, ['t']), incident('late', 200, null, ['t']), incident('other', 0, 1000, ['t'], 'cam2'), incident('none', 0, 1000, ['x'])];
    const hit = { identity: 't', trackId: 't' };
    expect(eventForTrack(items, hit, 'cam', 50)?.id).toBe('early');
    expect(eventForTrack(items, hit, 'cam', 250)?.id).toBe('late');
    expect(eventForTrack(items, hit, 'cam', 150)?.id).toBe('early');
    expect(eventForTrack(items, hit, 'cam', -5)).toBeNull();
    expect(eventForTrack(items, { identity: 'y', trackId: 'y' }, 'cam', 50)).toBeNull();
    expect(eventForTrack(items, hit, 'cam3', 50)).toBeNull();
  });

  it('uses what the page holds, and asks the server for the picture’s moment only when it holds none', async () => {
    const asked: IncidentsQuery[] = [];
    const sources = (known: IncidentItem[], reply: Result<IncidentPage>) => ({
      known: () => known,
      fetch: async (query: IncidentsQuery) => { asked.push(query); return reply; },
      track: async (): Promise<Result<TrackDetail>> => ({ ok: false, kind: 'network', message: 'not asked here' }),
    });
    const held = incident('held', 0, null, ['t']);
    expect((await findBoxEvent({ identity: 't', trackId: 't', ptsUs: 500 }, 'cam', null, sources([held], page([]))))?.id).toBe('held');
    expect(asked).toEqual([]);
    const fetched = incident('fetched', 400, 900, ['t2']);
    expect((await findBoxEvent({ identity: 't2', trackId: 't2', ptsUs: 500 }, 'cam', 1, sources([held], page([held, fetched]))))?.id).toBe('fetched');
    expect(asked).toEqual([incidentsAt('cam', 500)]);
    expect(incidentsAt('cam', 500)).toEqual({ cameras: 'cam', start_us: 500, end_us: 501, limit: 500 });
    // The picture's time from the screen when the view gave none; nothing when neither is known or the server fails.
    asked.length = 0;
    await findBoxEvent({ identity: 'z', trackId: 'z' }, 'cam', 42, sources([], page([])));
    expect(asked).toEqual([incidentsAt('cam', 42)]);
    expect(await findBoxEvent({ identity: 'z', trackId: 'z' }, 'cam', null, sources([], page([fetched])))).toBeNull();
    expect(await findBoxEvent({ identity: 't2', trackId: 't2', ptsUs: 500 }, 'cam', null, sources([], { ok: false, kind: 'network', message: 'down' }))).toBeNull();
  });

  it('asks the server when the held incident with the track does not cover the picture: a track split across two incidents', async () => {
    // The track's first incident ended at 1 000 and the page holds only it; the picture at 1 500 is in the second.
    const asked: IncidentsQuery[] = [];
    const first = incident('first', 0, 1_000, ['t']);
    const second = incident('second', 1_200, null, ['t']);
    const sources = {
      known: () => [first],
      fetch: async (query: IncidentsQuery) => { asked.push(query); return page([second]); },
      track: async (): Promise<Result<TrackDetail>> => ({ ok: false, kind: 'network', message: 'not asked here' }),
    };
    expect((await findBoxEvent({ identity: 't', trackId: 't', ptsUs: 1_500 }, 'cam', null, sources))?.id).toBe('second');
    expect(asked).toEqual([incidentsAt('cam', 1_500)]);
    // The server cut off: the held incident that started before the picture keeps the press working.
    const down = { ...sources, fetch: async (): Promise<Result<IncidentPage>> => ({ ok: false, kind: 'network', message: 'down' }) };
    expect((await findBoxEvent({ identity: 't', trackId: 't', ptsUs: 1_500 }, 'cam', null, down))?.id).toBe('first');
  });

  it('never opens an incident that starts after the picture', async () => {
    const future = incident('future', 2_000, null, ['t']);
    const sources = {
      known: () => [future],
      fetch: async (): Promise<Result<IncidentPage>> => page([future]),
      track: async (id: string): Promise<Result<TrackDetail>> =>
        ({ ok: true, value: { id, camera_id: 'cam', start_us: 900, last_us: 9_900, class: 1, max_confidence: 0.9 } as TrackDetail, headers: new Headers(), status: 200 }),
    };
    expect(await findBoxEvent({ identity: 't', trackId: 't', ptsUs: 1_500 }, 'cam', null, sources)).toBeNull();
    const down = { ...sources, fetch: async (): Promise<Result<IncidentPage>> => ({ ok: false, kind: 'network', message: 'down' }) };
    expect(await findBoxEvent({ identity: 't', trackId: 't', ptsUs: 1_500 }, 'cam', null, down)).toBeNull();
  });

  it('follows the server’s pages for a parked track, at most four, and asks nothing once the press has ended', async () => {
    const asked: IncidentsQuery[] = [];
    const parkedEvent = incident('parked', 1_000, 5_000, ['car']);
    const pages: Record<string, IncidentItem[]> = { '': [incident('n1', 8_000, 8_500, ['w'])], c1: [parkedEvent] };
    const sources = {
      known: () => [],
      fetch: async (query: IncidentsQuery): Promise<Result<IncidentPage>> => {
        asked.push(query);
        if (query.start_us !== 900) return page([]);
        const key = query.cursor ?? '';
        return { ok: true, value: { items: pages[key] ?? [], next_cursor: key === '' ? 'c1' : key === 'c1' ? 'c2' : 'c' + (Number(key.slice(1)) + 1) } as unknown as IncidentPage, headers: new Headers(), status: 200 };
      },
      track: async (id: string): Promise<Result<TrackDetail>> =>
        ({ ok: true, value: { id, camera_id: 'cam', start_us: 900, last_us: 9_900, class: 2, max_confidence: 0.9 } as TrackDetail, headers: new Headers(), status: 200 }),
    };
    expect((await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, sources))?.id).toBe('parked');
    // The moment's query, then the track's pages up to the one with its event: older rows cannot change the choice.
    expect(asked.map((query) => query.cursor ?? null)).toEqual([null, null, 'c1']);
    // A track in no event: four pages at most, though the server always has another.
    asked.length = 0;
    expect(await findBoxEvent({ identity: 'gone', trackId: 'gone', ptsUs: 10_000 }, 'cam', null, sources)).toBeNull();
    expect(asked.map((query) => query.cursor ?? null)).toEqual([null, null, 'c1', 'c2', 'c3']);
    expect(PARKED_PAGES).toBe(4);

    // An ended press: its signal stops the lookup after the step under way, with no further request.
    asked.length = 0;
    const controller = new AbortController();
    const stopping = { ...sources, fetch: async (query: IncidentsQuery, signal?: AbortSignal) => {
      const reply = await sources.fetch(query);
      controller.abort();
      expect(signal).toBe(controller.signal);
      return reply;
    } };
    expect(await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, stopping, controller.signal)).toBeNull();
    expect(asked).toHaveLength(1);
  });

  it('finds a parked car’s event that ended while it stayed: from the track’s start to the picture', async () => {
    const asked: IncidentsQuery[] = [];
    const parkedEvent = incident('parked', 1_000, 5_000, ['car']);
    const sources = {
      known: () => [],
      fetch: async (query: IncidentsQuery): Promise<Result<IncidentPage>> => {
        asked.push(query);
        return page(query.start_us === 900 ? [parkedEvent] : [incident('walker', 9_000, null, ['walker'])]);
      },
      track: async (id: string): Promise<Result<TrackDetail>> =>
        ({ ok: true, value: { id, camera_id: 'cam', start_us: 900, last_us: 9_900, class: 2, max_confidence: 0.9 } as TrackDetail, headers: new Headers(), status: 200 }),
    };
    expect((await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, sources))?.id).toBe('parked');
    expect(asked).toEqual([incidentsAt('cam', 10_000), { cameras: 'cam', start_us: 900, end_us: 10_001, limit: 500, order: 'desc' }]);
    // A track of another camera, or one that started after the picture: nothing.
    const elsewhere = { ...sources, track: async (id: string): Promise<Result<TrackDetail>> =>
      ({ ok: true, value: { id, camera_id: 'cam2', start_us: 900, last_us: 9_900, class: 2, max_confidence: 0.9 } as TrackDetail, headers: new Headers(), status: 200 }) };
    expect(await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, elsewhere)).toBeNull();
  });

  it('keeps a good match from the pages read when a later page fails or stalls', async () => {
    const parkedEvent = incident('parked', 1_000, 5_000, ['car']);
    const track = async (id: string): Promise<Result<TrackDetail>> =>
      ({ ok: true, value: { id, camera_id: 'cam', start_us: 900, last_us: 9_900, class: 2, max_confidence: 0.9 } as TrackDetail, headers: new Headers(), status: 200 });
    const first: Result<IncidentPage> = { ok: true, value: { items: [incident('n1', 8_000, 8_500, ['w']), parkedEvent], next_cursor: 'c1' } as unknown as IncidentPage, headers: new Headers(), status: 200 };

    // The moment's query came back with more than one page: a covering incident could still be older, so page two is
    // read; it fails, and the parked incident page one found still opens.
    const asked: (string | null)[] = [];
    const failing = {
      known: () => [],
      fetch: async (query: IncidentsQuery): Promise<Result<IncidentPage>> => {
        if (query.start_us !== 900) return { ok: true, value: { items: [], next_cursor: 'more' } as unknown as IncidentPage, headers: new Headers(), status: 200 };
        asked.push(query.cursor ?? null);
        return query.cursor ? { ok: false, kind: 'network', message: 'down' } : first;
      },
      track,
    };
    expect((await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, failing))?.id).toBe('parked');
    expect(asked).toEqual([null, 'c1']);

    // A page two that would stall past the press's budget is never waited for once page one answered.
    let stalled = false;
    const stalling = {
      known: () => [],
      fetch: async (query: IncidentsQuery): Promise<Result<IncidentPage>> => {
        if (query.start_us !== 900) return page([]);
        if (query.cursor) { stalled = true; return new Promise<Result<IncidentPage>>(() => {}); }
        return first;
      },
      track,
    };
    expect((await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, stalling, new AbortController().signal))?.id).toBe('parked');
    expect(stalled).toBe(false);

    // Nothing found before the failure: the server could not answer, and the held incident before the picture is used.
    const held = incident('held', 500, 800, ['car']);
    const nothing = { ...failing, known: () => [held], fetch: async (query: IncidentsQuery): Promise<Result<IncidentPage>> =>
      (query.start_us === 900 && !query.cursor ? { ok: true, value: { items: [], next_cursor: 'c1' } as unknown as IncidentPage, headers: new Headers(), status: 200 }
        : query.start_us === 900 ? { ok: false, kind: 'network', message: 'down' } : page([])) };
    expect((await findBoxEvent({ identity: 'car', trackId: 'car', ptsUs: 10_000 }, 'cam', null, nothing))?.id).toBe('held');
  });

  it('resolves a left or removed object region box from known incidents without requesting /incidents or /tracks', async () => {
    const asked: string[] = [];
    const left = incident('left-1', 100, 500, []);
    const other = incident('left-2', 100, 500, [], 'cam2');
    const sources = {
      known: () => [left, other],
      fetch: async (query: IncidentsQuery) => { asked.push(`fetch:${JSON.stringify(query)}`); return page([]); },
      track: async (id: string): Promise<Result<TrackDetail>> => { asked.push(`track:${id}`); return { ok: false, kind: 'network', message: 'unexpected' }; },
    };
    expect((await findBoxEvent({ identity: 'region:left-1', trackId: 'region:left-1', ptsUs: 200 }, 'cam', null, sources))?.id).toBe('left-1');
    expect(await findBoxEvent({ identity: 'region:left-2', trackId: 'region:left-2', ptsUs: 200 }, 'cam', null, sources)).toBeNull();
    expect(await findBoxEvent({ identity: 'region:missing', trackId: 'region:missing', ptsUs: 200 }, 'cam', null, sources)).toBeNull();
    expect(asked).toEqual([]);
  });
});
