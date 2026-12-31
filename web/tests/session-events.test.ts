import { afterEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import type { Entry, IncidentItem, Info, Zone } from '../src/lib/sw/api';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { SessionStore, type SessionEvents, type SessionMirror } from '../src/ui/session';
import { FakeClock, INFO, INFO_WITHOUT_ANALYSIS, CAM1, incident, nextId } from './events-fakes';

const origin = 'https://127.0.0.1:8443';
const session = { kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'viewer', grants: [] };
const EMPTY: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' };

const BASE_INFO: Info = {
  id: 'installation',
  versions: ['v0'],
  capabilities: [...INFO.capabilities],
  timezone: INFO.timezone,
  now_us: 1_800_000_000_000_000,
  build: 'test',
  classes: [...INFO.classes],
  limits: {
    export_max_duration_us: 3_600_000_000,
    export_max_bytes: 4_294_967_296,
    playback_credit_max: 64,
    playback_max_duration_us: 604_800_000_000,
    media_instances_per_credential: 4,
    coverage_max_cameras: 16,
    coverage_max_buckets: 2048,
    export_max_gaps: 128,
  },
};

const PHASE1_INFO: Info = { ...BASE_INFO, capabilities: [...INFO_WITHOUT_ANALYSIS.capabilities] };

type Handler = (url: URL, init: RequestInit | undefined) => Response | Promise<Response>;
const ok = (body: unknown): Handler => () => Response.json(body);

function standIn() {
  const state = writable<MirrorState>(EMPTY);
  const mirror = { signedOut: (): void => undefined };
  const make = (_client: unknown, signedOut: () => void): SessionMirror => {
    mirror.signedOut = signedOut;
    return {
      start() {},
      stop() { state.set({ ...EMPTY, phase: 'signed-out' }); },
      state,
    };
  };
  return { mirror, make, state };
}

function storeFor(routes: Record<string, Handler>) {
  const calls: { path: string; signal?: AbortSignal | null }[] = [];
  const send = vi.fn<typeof fetch>(async (input, init) => {
    const url = new URL(String(input));
    const path = url.pathname.replace(/^\/v0/, '');
    calls.push({ path, signal: init?.signal });
    const handler = routes[path];
    return handler ? handler(url, init) : Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
  });
  const clock = new FakeClock();
  const { mirror, make, state } = standIn();
  const store = new SessionStore({
    origin,
    send,
    clock,
    deviceName: () => 'Safari on Mac',
    mirror: make,
    media: new EventTarget(),
    visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
  });
  return { store, clock, mirror, mirrorState: state, routes, calls };
}

function published(entries: readonly Entry[], generation = 'g', resets = 0): MirrorState {
  const data = new MirrorData();
  data.replace({ generation, after: 1 }, entries);
  return { ...data.state, phase: 'connected', resets };
}

function incidentEntry(item: IncidentItem, version = 1): Entry {
  const { id, ...data } = item;
  return { id, version, resource: { kind: 'incident', data } } as unknown as Entry;
}

function zoneEntry(id: string, data: Zone, version = 1): Entry {
  return { id, version, resource: { kind: 'zone', data } } as unknown as Entry;
}

afterEach(() => { vi.restoreAllMocks(); });

describe('session events per sign-in', () => {
  it('makes nothing when /info does not advertise analysis.v1', async () => {
    const { store, mirrorState, calls } = storeFor({ '/session': ok(session), '/info': ok(PHASE1_INFO) });
    await store.start();
    expect(get(store.events)).toBeNull();

    const open = incident({ end_us: null });
    mirrorState.set(published([incidentEntry(open)]));
    // Leaving the mirror without analysis.v1 starts no incident fetch.
    mirrorState.set(published([], 'g', 0));
    expect(get(store.events)).toBeNull();
    expect(calls.filter((c) => c.path.startsWith('/incidents'))).toEqual([]);
    store.dispose();
  });

  it('makes one LiveIncidents per sign-in with analysis.v1, feeds mirror updates, and disposes it and its loaders on sign-out', async () => {
    let holdHistory!: (r: Response) => void;
    const { store, clock, mirrorState, calls } = storeFor({
      '/session': ok(session),
      '/info': ok(BASE_INFO),
      '/logout': () => new Response(null, { status: 204 }),
      '/incidents': () => new Promise<Response>((resolve) => { holdHistory = resolve; }),
    });
    await store.start();

    const events = get(store.events);
    expect(events).not.toBeNull();
    expect(events!.live.isAvailable).toBe(true);

    // Mirror updates reach LiveIncidents.
    const open = incident({ id: nextId(), end_us: null });
    mirrorState.set(published([incidentEntry(open)]));
    expect(events!.live.open.get(open.id)).toEqual(open);

    // Child loaders created from SessionEvents work on this sign-in's LiveIncidents.
    const history = events!.history();
    const arrivals = events!.arrivals({ cameras: [CAM1] });
    arrivals.mark();
    const second = incident({ id: nextId(), end_us: null });
    mirrorState.set(published([incidentEntry(open), incidentEntry(second)]));
    expect(arrivals.count).toBe(1);

    history.setQuery({ filter: { cameras: [CAM1] }, days: ['2026-12-15'], want: { days: 1 } });
    const historyCall = calls.find((c) => c.path === '/incidents')!;
    expect(historyCall).toBeDefined();
    expect(historyCall.signal?.aborted).toBe(false);

    // Signing out disposes LiveIncidents and every loader made from it (aborts in-flight requests, stops timers).
    expect(await store.signOut()).toBe(true);
    expect(get(store.events)).toBeNull();
    expect(historyCall.signal?.aborted).toBe(true);
    expect(clock.pending).toBe(0);

    // The disposed loaders ignore later mutations or mirror events.
    const seen = vi.fn();
    arrivals.subscribe(seen);
    history.setQuery({ filter: { cameras: [CAM1] }, days: ['2026-12-14'], want: { days: 1 } });
    expect(calls.filter((c) => c.path === '/incidents')).toHaveLength(1);
    holdHistory(Response.json({ items: [], next_cursor: null }));
    expect(seen).not.toHaveBeenCalled();

    store.dispose();
  });

  it('disposes old sign-in events on session end and creates a fresh LiveIncidents on a new sign-in', async () => {
    const { store, mirror, mirrorState, routes, calls } = storeFor({
      '/session': ok(session),
      '/info': ok(BASE_INFO),
      '/pairings/redeem': ok({}),
      '/incidents': ok({ items: [], next_cursor: null }),
    });
    await store.start();
    const first = get(store.events)!;
    const oldHistory = first.history();
    const oldArrivals = first.arrivals({ cameras: [CAM1] });
    oldArrivals.mark();

    // Session ends (signed-out sheet): events and every loader on it are disposed.
    mirror.signedOut();
    expect(store.current.phase).toBe('ended');
    expect(get(store.events)).toBeNull();

    // Signing in again makes a brand new SessionEvents and LiveIncidents.
    routes['/session'] = ok(session);
    expect(await store.signIn('fresh-code')).toEqual({ ok: true });
    const second = get(store.events)!;
    expect(second).not.toBeNull();
    expect(second).not.toBe(first);
    expect(second.live).not.toBe(first.live);

    // Old sign-in's loaders do not survive into the new sign-in.
    const arrived = incident({ end_us: null });
    mirrorState.set(published([incidentEntry(arrived)], 'g2'));
    expect(second.live.open.get(arrived.id)).toEqual(arrived);
    expect(oldArrivals.count).toBe(0);

    const before = calls.filter((c) => c.path === '/incidents').length;
    oldHistory.setQuery({ filter: { cameras: [CAM1] }, days: ['2026-12-15'], want: { days: 1 } });
    expect(calls.filter((c) => c.path === '/incidents').length).toBe(before);

    // A loader asked from an already-disposed SessionEvents starts disposed.
    const stale = first.history();
    stale.setQuery({ filter: { cameras: [CAM1] }, days: ['2026-12-15'], want: { days: 1 } });
    expect(calls.filter((c) => c.path === '/incidents').length).toBe(before);

    store.dispose();
  });

  it('drops events when analysis.v1 disappears on /info refresh, and brings them back if it returns', async () => {
    const { store, mirrorState, routes } = storeFor({
      '/session': ok(session),
      '/info': ok(BASE_INFO),
    });
    const seen: (SessionEvents | null)[] = [];
    const unsub = store.events.subscribe((e) => seen.push(e));
    await store.start();
    const first = get(store.events)!;
    const open = incident({ end_us: null });
    mirrorState.set(published([incidentEntry(open)]));
    expect(first.live.open.size).toBe(1);

    // Refresh where only now_us changed keeps the exact same SessionEvents and info object.
    const infoBefore = store.current.phase === 'signed-in' ? store.current.info : null;
    routes['/info'] = ok({ ...BASE_INFO, now_us: BASE_INFO.now_us + 5_000_000 });
    await store.refresh();
    expect(get(store.events)).toBe(first);
    expect(store.current.phase === 'signed-in' ? store.current.info : null).toBe(infoBefore);

    // Refresh changing classes keeps the same LiveIncidents and updates its parents.
    routes['/info'] = ok({
      ...BASE_INFO,
      classes: [...BASE_INFO.classes, { code: 306, name: 'mountain lion', parent: 3 }],
    });
    await store.refresh();
    expect(get(store.events)).toBe(first);
    expect(first.live.parents.get(306)).toBe(3);

    // Refresh removing analysis.v1 disposes LiveIncidents and emits null.
    const child = first.arrivals();
    child.mark();
    routes['/info'] = ok(PHASE1_INFO);
    await store.refresh();
    expect(get(store.events)).toBeNull();
    expect(first.live.isAvailable).toBe(false);

    // Refresh bringing analysis.v1 back makes a fresh SessionEvents seeded from the current mirror.
    routes['/info'] = ok(BASE_INFO);
    await store.refresh();
    const restored = get(store.events)!;
    expect(restored).not.toBeNull();
    expect(restored).not.toBe(first);
    expect(restored.live.open.get(open.id)).toEqual(open);
    expect(seen.map((e) => (e ? 'on' : 'off'))).toEqual(['off', 'on', 'off', 'on']);

    unsub();
    store.dispose();
  });
});

describe('zones from the session mirror', () => {
  const porchZone: Zone = {
    camera_id: CAM1,
    name: 'Porch steps',
    polygon: [{ x: 0, y: 0 }, { x: 1, y: 0 }, { x: 1, y: 1 }],
  };

  it('publishes zone entries by ID, ignores unrelated kinds, and clears on sign-out', async () => {
    const { store, mirrorState } = storeFor({
      '/session': ok(session),
      '/info': ok(BASE_INFO),
      '/logout': () => new Response(null, { status: 204 }),
    });
    await store.start();
    let count = 0;
    const unsub = store.zones.subscribe(() => { count++; });
    expect(get(store.zones).size).toBe(0);
    count = 0;

    const first = published([zoneEntry('z1', porchZone)]);
    mirrorState.set(first);
    expect(count).toBe(1);
    expect(get(store.zones).get('z1')?.name).toBe('Porch steps');

    // A change to another kind (incident) does not republish zones.
    const kinds = new Map(first.kinds);
    const inc = incident({ end_us: null });
    kinds.set('incident', new Map([[inc.id, incidentEntry(inc)]]));
    mirrorState.set({ ...first, kinds, cursor: { generation: 'g', after: 2 } });
    expect(count).toBe(1);

    await store.signOut();
    expect(get(store.zones).size).toBe(0);
    unsub();
    store.dispose();
  });
});
