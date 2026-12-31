import { afterEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import snapshot from '../../crates/sw-api/fixtures/snapshot.json';
import type { Entry, TextOverlay } from '../src/lib/sw/api';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { catalogFrom, catalogOrder, type CatalogCamera } from '../src/ui/cameras';
import { healthArrived, SessionStore, type SessionMirror, type SessionOptions } from '../src/ui/session';
import { linkStatus } from '../src/ui/link-status';
import { mirrorStores } from '../src/lib/sw/stores';
import type { Clock } from '../src/ui/grid-pictures';

const origin = 'https://127.0.0.1:8443';
const info = { id: 'installation', versions: ['v0'], capabilities: [], timezone: 'Etc/UTC', now_us: 1, build: 'test', classes: [] };
const session = { kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'viewer', grants: [] };
/** The same person as an admin: the only one whose catalog is kept behind the signed-out sheet. */
const admin = { ...session, role: 'admin' };
const EMPTY: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' };

type Reply = Response | 'network';
const ok = (body: unknown) => (): Reply => Response.json(body);
const unauthenticated = (): Reply => Response.json({ code: 'unauthenticated', message: 'No session' }, { status: 401 });

/** A stand-in for the mirror: counts starts and stops, keeps the session's signed-out callback, publishes on demand. */
function standIn() {
  const state = writable<MirrorState>(EMPTY);
  const mirror = { starts: 0, stops: 0, running: false, signedOut: (): void => undefined, client: undefined as unknown };
  const make = (client: unknown, signedOut: () => void): SessionMirror => {
    mirror.client = client;
    mirror.signedOut = signedOut;
    return {
      start() { mirror.starts++; mirror.running = true; },
      // Like the real mirror, stopping publishes its emptied state.
      stop() { mirror.stops++; mirror.running = false; state.set({ ...EMPTY, phase: 'signed-out' }); },
      state,
    };
  };
  return { mirror, make, state };
}

function storeFor(routes: Record<string, () => Reply>, extra: Partial<SessionOptions> = {}) {
  const send = vi.fn<typeof fetch>(async (input) => {
    const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
    const reply = routes[path]?.() ?? Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
    if (reply === 'network') throw new TypeError('Failed to fetch');
    return reply;
  });
  const { mirror, make, state } = standIn();
  const network = new EventTarget();
  let clock = 1_000;
  const store = new SessionStore({
    origin, send, deviceName: () => 'Safari on Mac', mirror: make, now: () => clock,
    media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }), network,
    ...extra,
  });
  return { store, mirror, mirrorState: state, routes, network, setClock: (ms: number) => { clock = ms; } };
}

/** A consistent mirror state holding these entries, as after a complete snapshot. */
function published(entries: readonly Entry[], generation = 'g'): MirrorState {
  const data = new MirrorData();
  data.replace({ generation, after: 1 }, entries);
  return { ...data.state, phase: 'connected' };
}

function catalogEntry(id: string, name: string, extra: { enabled?: boolean; state?: string } = {}): Entry {
  return { id, version: 1, resource: { kind: 'catalog', data: { name, enabled: extra.enabled ?? true, retired: false, ...(extra.state ? { state: extra.state } : {}) } } } as Entry;
}

function removalEntry(id: string, name: string): Entry {
  const removal = { name, started_us: 1, footage: { segments_left: 3, bytes_left: 300, at_least: false, quarantined: 0, locations: [] }, pictures: 'deleting' };
  return { id, version: 1, resource: { kind: 'removal', data: removal } } as unknown as Entry;
}

function cameraEntry(id: string, version: number): Entry {
  return { id, version, resource: { kind: 'camera', data: { name: id } } } as unknown as Entry;
}

function healthEntry(id: string, state: string, since_us = 1, version = 1): Entry {
  const stream = { state, since_us, reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' } };
  return { id, version, resource: { kind: 'health', data: { capabilities: [], streams: { main: stream, sub: stream } } } } as unknown as Entry;
}

afterEach(() => { vi.restoreAllMocks(); });

describe('the session owns the mirror', () => {
  it('makes the mirror over its own control client, so a 401 from the mirror ends the session like any other', () => {
    const { store, mirror } = storeFor({});
    expect(mirror.client).toBe(store.client);
    store.dispose();
  });

  it('starts the mirror once when signed in, not again when the session is read again', async () => {
    const { store, mirror } = storeFor({ '/session': ok(session), '/info': ok(info) });
    expect(mirror.starts).toBe(0);
    await store.start();
    expect(store.current.phase).toBe('signed-in');
    expect(mirror.starts).toBe(1);
    await store.refresh();
    await store.refresh();
    expect(mirror.starts).toBe(1);
    expect(mirror.stops).toBe(0);
    store.dispose();
  });

  it.each([
    ['loading', {}],
    ['signed-out', { '/session': unauthenticated }],
    ['unreachable', { '/session': (): Reply => 'network' }],
  ] as const)('never runs the mirror while %s', async (phase, routes) => {
    const { store, mirror } = storeFor(routes);
    if (phase !== 'loading') await store.start();
    expect(store.current.phase).toBe(phase);
    expect(mirror).toMatchObject({ starts: 0, stops: 0, running: false });
    expect(get(store.catalog)).toBeNull();
    store.dispose();
  });

  it('starts the mirror when a retry after the recorder was unreachable signs in', async () => {
    const { store, mirror, routes } = storeFor({ '/session': () => 'network', '/info': ok(info) });
    await store.start();
    expect(mirror.starts).toBe(0);
    routes['/session'] = ok(session);
    await store.retry();
    expect(store.current.phase).toBe('signed-in');
    expect(mirror.starts).toBe(1);
    store.dispose();
  });

  it('stops the mirror once when the session ends, and starts it again when someone signs in from the sheet', async () => {
    const { store, mirror, routes } = storeFor({ '/session': ok(session), '/info': ok(info), '/pairings/redeem': ok({}) });
    await store.start();
    routes['/session'] = unauthenticated;
    await store.refresh();
    expect(store.current.phase).toBe('ended');
    expect(mirror).toMatchObject({ starts: 1, stops: 1, running: false });
    // A second report while ended changes nothing.
    store.reportSignedOut();
    expect(mirror.stops).toBe(1);

    routes['/session'] = ok(session);
    expect(await store.signIn('a-new-code')).toEqual({ ok: true });
    expect(store.current.phase).toBe('signed-in');
    expect(mirror).toMatchObject({ starts: 2, stops: 1, running: true });
    store.dispose();
  });

  it('stops the mirror once when someone signs out', async () => {
    const { store, mirror } = storeFor({ '/session': ok(session), '/info': ok(info), '/logout': () => new Response(null, { status: 204 }) });
    await store.start();
    expect(await store.signOut()).toBe(true);
    expect(store.current.phase).toBe('signed-out');
    expect(mirror).toMatchObject({ starts: 1, stops: 1, running: false });
    store.dispose();
    expect(mirror.stops).toBe(1);
  });

  it('stops the mirror once on dispose, and a late signed-out report from it then does nothing', async () => {
    const { store, mirror } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    store.dispose();
    expect(mirror).toMatchObject({ starts: 1, stops: 1, running: false });
    mirror.signedOut();
    expect(store.current.phase).toBe('signed-in');
    store.dispose();
    expect(mirror.stops).toBe(1);
  });

  it('dispose drops the store’s own subscription to the mirror', async () => {
    const inner = writable<MirrorState>(EMPTY);
    let subscribers = 0;
    const counted = {
      subscribe(run: (value: MirrorState) => void) {
        subscribers++;
        const stop = inner.subscribe(run);
        return () => { subscribers--; stop(); };
      },
    };
    const store = new SessionStore({
      origin, deviceName: () => 'Safari on Mac', send: async () => Response.json({}, { status: 404 }),
      mirror: () => ({ start() {}, stop() {}, state: counted }),
      media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
    });
    expect(subscribers).toBe(1);
    store.dispose();
    expect(subscribers).toBe(0);
    store.dispose();
    expect(subscribers).toBe(0);
  });

  it('a signed-out report from the mirror ends the session with the sheet', async () => {
    const { store, mirror } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirror.signedOut();
    expect(store.current).toEqual({ phase: 'ended', info, session });
    expect(mirror).toMatchObject({ starts: 1, stops: 1, running: false });
    store.dispose();
  });

  it('a signed-out report from the mirror does nothing unless signed in', async () => {
    const { store, mirror } = storeFor({ '/session': unauthenticated });
    await store.start();
    mirror.signedOut();
    expect(store.current.phase).toBe('signed-out');
    store.dispose();
  });
});

describe('what a screen reads about the cameras', () => {
  const a = catalogEntry('a1', 'Camera 10');
  const b = catalogEntry('b2', 'Camera 2');
  const c = catalogEntry('c3', 'Back yard');

  it('has no catalog until the first complete snapshot, then the catalog in its order with health by ID', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    expect(get(store.catalog)).toBeNull();
    // A state without a cursor is not complete.
    mirrorState.set({ ...published([a]), cursor: null });
    expect(get(store.catalog)).toBeNull();

    mirrorState.set(published([a, b, c, healthEntry('a1', 'live')]));
    expect(get(store.catalog)?.map((camera) => camera.name)).toEqual(['Back yard', 'Camera 2', 'Camera 10']);
    expect([...get(store.health).keys()]).toEqual(['a1']);
    expect(get(store.health).get('a1')?.streams.main.state).toBe('live');
    store.dispose();
  });

  it('follows the server’s camera order (camera.order), and a new order alone publishes the catalog again', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const order = (ids: string[], version: number) => ({ id: 'inst', version, resource: { kind: 'camera_order', data: { camera_ids: ids } } }) as Entry;
    const first = published([a, b, c, order(['a1', 'c3', 'b2'], 11)]);
    mirrorState.set(first);
    expect(get(store.catalog)?.map((camera) => camera.id)).toEqual(['a1', 'c3', 'b2']);
    expect(get(store.entries)?.kinds.get('camera_order')?.get('inst')?.version).toBe(11);
    // Only the order's entry changes, as an event moving it alone would leave the catalog's map as it was.
    const kinds = new Map(first.kinds);
    kinds.set('camera_order', new Map([['inst', order(['b2', 'a1', 'c3'], 12)]]));
    mirrorState.set({ ...first, kinds });
    expect(get(store.catalog)?.map((camera) => camera.id)).toEqual(['b2', 'a1', 'c3']);
    store.dispose();
  });

  it('publishes the entries for the pages when an item changes, not for health, footage, tracks or events alone', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const first = published([a, cameraEntry('a1', 1), healthEntry('a1', 'live')]);
    mirrorState.set(first);
    const seen = vi.fn();
    store.entries.subscribe(seen);
    const changed = (kind: string, entry: Entry): MirrorState => ({ ...first, kinds: new Map([...first.kinds, [kind, new Map([[entry.id, entry]])]]) });
    mirrorState.set(changed('health', healthEntry('a1', 'stalled', 2, 2)));
    for (const kind of ['footage', 'track', 'incident']) mirrorState.set(changed(kind, { id: 'x', version: 1, resource: { kind, data: {} } } as unknown as Entry));
    expect(seen).toHaveBeenCalledTimes(1);
    mirrorState.set(changed('camera', cameraEntry('a1', 2)));
    expect(seen).toHaveBeenCalledTimes(2);
    expect(get(store.entries)?.kinds.get('camera')?.get('a1')?.version).toBe(2);
    // The last item of a kind going leaves no map behind: that is a change too.
    mirrorState.set({ ...first, kinds: new Map([...first.kinds].filter(([kind]) => kind !== 'camera')) });
    expect(seen).toHaveBeenCalledTimes(3);
    store.dispose();
  });

  it('an empty snapshot is an empty catalog, not a missing one', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set(published([]));
    expect(get(store.catalog)).toEqual([]);
    store.dispose();
  });

  it('reads each camera’s state, falling back to enabled for a server that sends none', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set(published([
      catalogEntry('h', 'Hidden one', { state: 'hidden' }), catalogEntry('d', 'Disabled one', { enabled: false, state: 'disabled' }),
      catalogEntry('x', 'Old server off', { enabled: false }), catalogEntry('y', 'Old server on'),
    ]));
    expect(get(store.catalog)?.map((camera) => [camera.id, camera.state])).toEqual([['d', 'disabled'], ['h', 'hidden'], ['x', 'disabled'], ['y', 'active']]);
    // A change of state alone is a new catalog.
    const before = get(store.catalog);
    mirrorState.set(published([
      catalogEntry('h', 'Hidden one'), catalogEntry('d', 'Disabled one', { enabled: false, state: 'disabled' }),
      catalogEntry('x', 'Old server off', { enabled: false }), catalogEntry('y', 'Old server on'),
    ]));
    expect(get(store.catalog)).not.toBe(before);
    expect(get(store.catalog)?.find((camera) => camera.id === 'h')?.state).toBe('active');
    store.dispose();
  });

  it('publishes the removals under way and each camera’s version, and nothing of them once signed out', async () => {
    const { store, mirror, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    expect(get(store.removals).size).toBe(0);
    mirrorState.set(published([a, b, cameraEntry('a1', 4), cameraEntry('b2', 7), removalEntry('gone', 'Old shed')]));
    expect([...get(store.cameraVersions)]).toEqual([['a1', 4], ['b2', 7]]);
    expect(get(store.removals).get('gone')?.name).toBe('Old shed');
    mirrorState.set(published([a, b, cameraEntry('a1', 5), cameraEntry('b2', 7)]));
    expect(get(store.cameraVersions).get('a1')).toBe(5);
    expect(get(store.removals).size).toBe(0);
    mirrorState.set(published([a, b, cameraEntry('a1', 5), removalEntry('gone', 'Old shed')]));
    mirror.signedOut();
    expect(get(store.removals).size).toBe(0);
    expect(get(store.cameraVersions).size).toBe(0);
    store.dispose();
  });

  it('keeps the cameras that left the catalog during the sign-in, until they are back', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set(published([a, b, c]));
    expect(get(store.goneCameras).size).toBe(0);
    mirrorState.set(published([a, c]));
    expect([...get(store.goneCameras)]).toEqual(['b2']);
    // A camera only changing state has not gone.
    mirrorState.set(published([catalogEntry('a1', 'Camera 10', { state: 'hidden' }), c]));
    expect([...get(store.goneCameras)]).toEqual(['b2']);
    mirrorState.set(published([a]));
    expect([...get(store.goneCameras)].sort()).toEqual(['b2', 'c3']);
    // Shared again (a grant given back): no longer gone.
    mirrorState.set(published([a, b]));
    expect([...get(store.goneCameras)]).toEqual(['c3']);
    store.dispose();
  });

  it('keeps the last consistent catalog and health through a mirror reset', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set(published([a, healthEntry('a1', 'offline')]));
    const catalog = get(store.catalog);
    mirrorState.set({ ...EMPTY, resets: 1, detail: 'generation_changed' });
    expect(get(store.catalog)).toBe(catalog);
    expect(get(store.health).get('a1')?.streams.main.state).toBe('offline');
    store.dispose();
  });

  it('behind the sheet keeps the catalog without health; signing in again keeps it until the new snapshot', async () => {
    const { store, mirror, mirrorState, routes } = storeFor({ '/session': ok(admin), '/info': ok(info), '/pairings/redeem': ok({}) });
    await store.start();
    mirrorState.set(published([a, b, healthEntry('a1', 'live')]));
    const catalog = get(store.catalog);
    mirror.signedOut();
    expect(store.current.phase).toBe('ended');
    expect(get(store.catalog)).toBe(catalog);
    expect(get(store.health).size).toBe(0);
    // Whatever the stopped mirror publishes while ended never reaches a screen.
    mirrorState.set(published([c, healthEntry('c3', 'live')]));
    expect(get(store.catalog)).toBe(catalog);
    expect(get(store.health).size).toBe(0);

    routes['/session'] = ok(admin);
    await store.signIn('a-new-code');
    expect(store.current.phase).toBe('signed-in');
    expect(get(store.catalog)).toBe(catalog);
    mirrorState.set(published([a, b, healthEntry('b2', 'connecting')]));
    expect(get(store.catalog)?.map((camera) => camera.id)).toEqual(['b2', 'a1']);
    expect([...get(store.health).keys()]).toEqual(['b2']);
    store.dispose();
  });

  it('says when health for the present sign-in has arrived: not before its snapshot, behind the sheet, or after signing in again until the new one', async () => {
    const { store, mirror, mirrorState, routes } = storeFor({ '/session': ok(session), '/info': ok(info), '/pairings/redeem': ok({}) });
    await store.start();
    expect(healthArrived(get(store.health))).toBe(false);
    // A snapshot with cameras but no health at all: health has arrived, and says nothing of any camera.
    mirrorState.set(published([a, b]));
    expect(healthArrived(get(store.health))).toBe(true);
    expect(get(store.health).size).toBe(0);
    mirrorState.set(published([a, b, healthEntry('a1', 'live')], 'g2'));
    expect(healthArrived(get(store.health))).toBe(true);
    mirror.signedOut();
    expect(healthArrived(get(store.health))).toBe(false);
    routes['/session'] = ok(session);
    await store.signIn('a-new-code');
    expect(store.current.phase).toBe('signed-in');
    // A viewer's catalog isn't kept: their grants may have narrowed.
    expect(get(store.catalog)).toBeNull();
    expect(healthArrived(get(store.health))).toBe(false);
    mirrorState.set(published([a, b, healthEntry('a1', 'live')], 'g3'));
    expect(healthArrived(get(store.health))).toBe(true);
    store.dispose();
  });

  it.each([
    ['another user', admin, { '/session': ok({ ...admin, user_id: 'user-2' }), '/info': ok(info) }],
    ['another installation', admin, { '/session': ok(admin), '/info': ok({ ...info, id: 'other-installation' }) }],
    // The same admin, demoted to a viewer with fewer cameras, sees none of the old catalog.
    ['the same person, demoted to a viewer', admin, { '/session': ok(session), '/info': ok(info) }],
    ['the same viewer, whose grants may have narrowed', session, { '/session': ok(session), '/info': ok(info) }],
  ] as const)('signing in from the sheet as %s starts with no catalog until their own snapshot', async (_, first, next) => {
    const { store, mirror, mirrorState, routes } = storeFor({ '/session': ok(first), '/info': ok(info), '/pairings/redeem': ok({}) });
    await store.start();
    mirrorState.set(published([a, b, healthEntry('a1', 'live')]));
    mirror.signedOut();
    expect(get(store.catalog)).toHaveLength(2);

    const seen: (readonly CatalogCamera[] | null)[] = [];
    const stop = store.catalog.subscribe((value) => seen.push(value));
    let catalogWhenPublished: unknown = 'not yet';
    const unsubscribe = store.subscribe((state) => {
      if (state.phase === 'signed-in') catalogWhenPublished = get(store.catalog);
    });
    Object.assign(routes, next);
    expect(await store.signIn('a-new-code')).toEqual({ ok: true });
    expect(store.current.phase).toBe('signed-in');
    // Null from the moment the new session is published, not just once signIn has returned.
    expect(catalogWhenPublished).toBeNull();
    expect(get(store.catalog)).toBeNull();
    expect(get(store.health).size).toBe(0);

    mirrorState.set(published([c]));
    expect(get(store.catalog)?.map((camera) => camera.name)).toEqual(['Back yard']);
    // A's cameras never reached a subscriber after the first value it was given.
    expect(seen.slice(1).flatMap((value) => value ?? []).map((camera) => camera.id)).toEqual(['c3']);
    stop();
    unsubscribe();
    store.dispose();
  });

  it('keeps the catalog behind the sheet only for the same admin on the same installation', async () => {
    const { store, mirror, mirrorState, routes } = storeFor({ '/session': ok(admin), '/info': ok(info), '/pairings/redeem': ok({}) });
    await store.start();
    mirrorState.set(published([a, b]));
    mirror.signedOut();
    routes['/session'] = ok(admin);
    expect(await store.signIn('a-new-code')).toEqual({ ok: true });
    expect(get(store.catalog)?.map((camera) => camera.id)).toEqual(['b2', 'a1']);
    store.dispose();
  });

  it('forgets the catalog when someone signs out', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info), '/logout': () => new Response(null, { status: 204 }) });
    await store.start();
    mirrorState.set(published([a]));
    await store.signOut();
    expect(get(store.catalog)).toBeNull();
    expect(get(store.health).size).toBe(0);
    store.dispose();
  });

  it('publishes nothing after dispose', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    store.dispose();
    mirrorState.set(published([a]));
    expect(get(store.catalog)).toBeNull();
  });
});

describe('what a mirror event costs', () => {
  const a = catalogEntry('a1', 'Camera 1');
  const b = catalogEntry('b2', 'Camera 2');
  const footage = { id: 'a1', version: 1, resource: { kind: 'footage', data: { ranges: [] } } } as unknown as Entry;

  /** The mirror's next state after an event that touched only `kind`: as MirrorData does it, every other kind's map kept. */
  function touch(state: MirrorState, kind: string, entries: readonly Entry[], after = (state.cursor?.after ?? 0) + 1): MirrorState {
    const kinds = new Map(state.kinds);
    kinds.set(kind, new Map(entries.map((entry) => [entry.id, entry])));
    return { ...state, kinds, cursor: { generation: state.cursor!.generation, after } };
  }

  async function signedIn() {
    const parts = storeFor({ '/session': ok(session), '/info': ok(info), '/pairings/redeem': ok({}) });
    await parts.store.start();
    const counts = { catalog: 0, health: 0 };
    const stops = [
      parts.store.catalog.subscribe(() => { counts.catalog++; }),
      parts.store.health.subscribe(() => { counts.health++; }),
    ];
    const reset = () => { counts.catalog = 0; counts.health = 0; };
    reset();
    return { ...parts, counts, reset, done: () => { stops.forEach((stop) => stop()); parts.store.dispose(); } };
  }

  it('the first complete snapshot publishes both; then a footage event, a duplicate or a reconnect publishes neither', async () => {
    const { store, mirrorState, counts, done } = await signedIn();
    let state = published([a, b, healthEntry('a1', 'live'), footage]);
    mirrorState.set(state);
    expect(counts).toEqual({ catalog: 1, health: 1 });
    const catalog = get(store.catalog);
    const health = get(store.health);

    state = touch(state, 'footage', [{ ...footage, version: 2 }]);
    mirrorState.set(state);
    // A duplicate event: the mirror publishes the state it already had.
    mirrorState.set({ ...state });
    // A reconnect: the phase moves, the entries do not.
    mirrorState.set({ ...state, phase: 'retrying', detail: 'The event socket disconnected.' });
    mirrorState.set({ ...state, phase: 'connecting' });
    mirrorState.set({ ...state, phase: 'connected' });
    expect(counts).toEqual({ catalog: 1, health: 1 });
    expect(get(store.catalog)).toBe(catalog);
    expect(get(store.health)).toBe(health);
    done();
  });

  it('a health event publishes health only, and a catalog event the catalog only', async () => {
    const { store, mirrorState, counts, reset, done } = await signedIn();
    let state = published([a, b, healthEntry('a1', 'live')]);
    mirrorState.set(state);
    reset();
    const catalog = get(store.catalog);

    state = touch(state, 'health', [healthEntry('a1', 'stalled'), healthEntry('b2', 'live')]);
    mirrorState.set(state);
    expect(counts).toEqual({ catalog: 0, health: 1 });
    expect(get(store.catalog)).toBe(catalog);
    expect(get(store.health).get('a1')?.streams.main.state).toBe('stalled');
    const health = get(store.health);

    state = touch(state, 'catalog', [a, catalogEntry('b2', 'Camera 2', { enabled: false })]);
    mirrorState.set(state);
    expect(counts).toEqual({ catalog: 1, health: 1 });
    expect(get(store.health)).toBe(health);
    expect(get(store.catalog)?.find((camera) => camera.id === 'b2')?.enabled).toBe(false);
    done();
  });

  it('publishes a catalog change that only moves or clears camera text', async () => {
    const { store, mirrorState, counts, reset, done } = await signedIn();
    const withRows = (text_overlays: TextOverlay[]): Entry => ({
      ...a, resource: { kind: 'catalog', data: { name: 'Camera 1', enabled: true, text_overlays } },
    });
    const row: TextOverlay = { enabled: true, template: '{name}', anchor: 'top_left', margin_pct: 2 };
    let state = published([withRows([row])]);
    mirrorState.set(state);
    reset();

    const moved = { ...row, anchor: 'middle_right' } as const;
    state = touch(state, 'catalog', [withRows([moved])]);
    mirrorState.set(state);
    expect(get(store.catalog)?.[0].textOverlays).toEqual([moved]);
    expect(counts.catalog).toBe(1);
    state = touch(state, 'catalog', [withRows([{ ...moved }])]);
    mirrorState.set(state);
    expect(counts.catalog).toBe(1);
    mirrorState.set(touch(state, 'catalog', [withRows([])]));
    expect(get(store.catalog)?.[0].textOverlays).toEqual([]);
    expect(counts.catalog).toBe(2);
    done();
  });

  it('a resnapshot with the same cameras and the same health publishes neither', async () => {
    const { store, mirrorState, counts, reset, done } = await signedIn();
    mirrorState.set(published([a, b, healthEntry('a1', 'live')]));
    reset();
    const catalog = get(store.catalog);
    mirrorState.set({ ...EMPTY, resets: 1, detail: 'generation_changed' });
    // New maps and new entry objects, the same data.
    mirrorState.set(published([catalogEntry('b2', 'Camera 2'), catalogEntry('a1', 'Camera 1'), healthEntry('a1', 'live')], 'g2'));
    expect(counts).toEqual({ catalog: 0, health: 0 });
    expect(get(store.catalog)).toBe(catalog);
    done();
  });

  it('a new session publishes both on its first snapshot, also after someone else signing in emptied the catalog', async () => {
    const { store, mirror, mirrorState, routes, counts, reset, done } = await signedIn();
    const state = published([a, b, healthEntry('a1', 'live')]);
    mirrorState.set(state);
    mirror.signedOut();
    routes['/session'] = ok({ ...admin, user_id: 'user-2' });
    await store.signIn('a-new-code');
    expect(get(store.catalog)).toBeNull();
    reset();
    // The same entries the stopped mirror last had: still published, because this session has published nothing.
    mirrorState.set(state);
    expect(counts).toEqual({ catalog: 1, health: 1 });
    expect(get(store.catalog)).toHaveLength(2);
    expect(get(store.health).get('a1')?.streams.main.state).toBe('live');

    // The same admin signing in again from the sheet gets health back on the first snapshot; the kept catalog stays.
    const catalog = get(store.catalog);
    mirror.signedOut();
    await store.signIn('another-code');
    reset();
    mirrorState.set(published([a, b, healthEntry('a1', 'live')], 'g3'));
    expect(counts).toEqual({ catalog: 0, health: 1 });
    expect(get(store.catalog)).toBe(catalog);
    done();
  });
});

describe('footage entries and new snapshots', () => {
  const a = catalogEntry('a1', 'Camera 1');
  const stream = (earliest: number, since: number | null) => ({ earliest_us: earliest, last_end_us: null, recording_since_us: since, rewrites: 0 });
  const footageEntry = (id: string, since: number | null, version = 1): Entry =>
    ({ id, version, resource: { kind: 'footage', data: { main: stream(100, since), sub: null } } }) as unknown as Entry;

  async function signedIn() {
    const parts = storeFor({ '/session': ok(session), '/info': ok(info), '/pairings/redeem': ok({}) });
    await parts.store.start();
    const seen = { footage: 0, resnapshots: [] as number[] };
    const stops = [
      parts.store.footage.subscribe(() => { seen.footage++; }),
      parts.store.resnapshots.subscribe((count) => { seen.resnapshots.push(count); }),
    ];
    return { ...parts, seen, done: () => { stops.forEach((stop) => stop()); parts.store.dispose(); } };
  }

  it('has no footage until the first complete snapshot, then each entry by camera ID; a camera without one is absent', async () => {
    const { store, mirrorState, done } = await signedIn();
    expect(get(store.footage)).toBeNull();
    mirrorState.set({ ...published([a, footageEntry('a1', 200)]), cursor: null });
    expect(get(store.footage)).toBeNull();
    mirrorState.set(published([a, catalogEntry('b2', 'Camera 2'), footageEntry('a1', 200)]));
    expect([...get(store.footage)!.keys()]).toEqual(['a1']);
    expect(get(store.footage)!.get('a1')?.main?.recording_since_us).toBe(200);
    expect(get(store.footage)!.has('b2')).toBe(false);
    done();
  });

  it('an empty snapshot is footage known to be empty, not missing', async () => {
    const { store, mirrorState, done } = await signedIn();
    mirrorState.set(published([a]));
    expect(get(store.footage)).toEqual(new Map());
    done();
  });

  it('publishes footage only when an entry changed: not for a health event, a duplicate, or a resnapshot with the same data', async () => {
    const { store, mirrorState, seen, done } = await signedIn();
    let state = published([a, healthEntry('a1', 'live'), footageEntry('a1', 200)]);
    mirrorState.set(state);
    const first = get(store.footage);
    seen.footage = 0;
    const kinds = new Map(state.kinds);
    kinds.set('health', new Map([['a1', healthEntry('a1', 'stalled')]]));
    state = { ...state, kinds, cursor: { generation: 'g', after: 2 } };
    mirrorState.set(state);
    mirrorState.set({ ...state });
    mirrorState.set({ ...EMPTY, resets: 1, detail: 'generation_changed' });
    mirrorState.set({ ...published([a, healthEntry('a1', 'stalled'), footageEntry('a1', 200, 2)], 'g2'), resets: 1 });
    expect(seen.footage).toBe(0);
    expect(get(store.footage)).toBe(first);

    // A stop: the entry's data changed.
    mirrorState.set({ ...published([a, footageEntry('a1', null, 3)], 'g2'), resets: 1 });
    expect(seen.footage).toBe(1);
    expect(get(store.footage)!.get('a1')?.main?.recording_since_us).toBeNull();
    done();
  });

  it('counts each complete snapshot after the first: a reset and a new snapshot, never a reconnect or an event', async () => {
    const { store, mirrorState, seen, done } = await signedIn();
    const state = published([a, footageEntry('a1', 200)]);
    mirrorState.set(state);
    expect(get(store.resnapshots)).toBe(0);
    // A reconnect that resumes from the cursor, and an event: no new snapshot.
    mirrorState.set({ ...state, phase: 'retrying' });
    mirrorState.set({ ...state, phase: 'connected', cursor: { generation: 'g', after: 2 } });
    expect(get(store.resnapshots)).toBe(0);
    // A reset: nothing is published until the new snapshot is complete, which is counted once.
    mirrorState.set({ ...EMPTY, resets: 1, detail: 'cursor_expired' });
    expect(get(store.resnapshots)).toBe(0);
    mirrorState.set({ ...published([a, footageEntry('a1', 200)], 'g2'), resets: 1 });
    mirrorState.set({ ...published([a, footageEntry('a1', 200)], 'g2'), resets: 1, cursor: { generation: 'g2', after: 2 } });
    expect(get(store.resnapshots)).toBe(1);
    mirrorState.set({ ...published([a], 'g3'), resets: 2 });
    expect(seen.resnapshots).toEqual([0, 1, 2]);
    expect(get(store.footage)).toEqual(new Map());
    done();
  });

  it('behind the sheet there is no footage and the count is 0; signing in again starts from the new snapshot', async () => {
    const { store, mirror, mirrorState, done } = await signedIn();
    mirrorState.set({ ...published([a, footageEntry('a1', 200)]), resets: 3 });
    mirrorState.set({ ...published([a, footageEntry('a1', 200)], 'g2'), resets: 4 });
    expect(get(store.resnapshots)).toBe(1);
    mirror.signedOut();
    expect(store.current.phase).toBe('ended');
    expect(get(store.footage)).toBeNull();
    expect(get(store.resnapshots)).toBe(0);
    // Whatever the stopped mirror publishes while ended never reaches a screen.
    mirrorState.set({ ...published([a, footageEntry('a1', 300)], 'g3'), resets: 5 });
    expect(get(store.footage)).toBeNull();

    await store.signIn('a-new-code');
    expect(get(store.footage)).toBeNull();
    // The new sign-in's first snapshot is not counted as a new one, whatever the mirror's own count says.
    mirrorState.set({ ...published([a, footageEntry('a1', 300)], 'g4'), resets: 6 });
    expect(get(store.resnapshots)).toBe(0);
    expect(get(store.footage)!.get('a1')?.main?.recording_since_us).toBe(300);
    done();
  });
});

describe('the catalog order', () => {
  const camera = (id: string, name: string): CatalogCamera => ({ id, name, enabled: true, state: 'active' });

  it.each([
    [['Camera 10', 'Camera 2', 'Camera 1'], ['Camera 1', 'Camera 2', 'Camera 10']],
    [['porch', 'Driveway', 'back yard'], ['back yard', 'Driveway', 'porch']],
    [['Gate', 'Gate'], ['Gate', 'Gate']],
  ])('orders %j by name as a person reads it', (names, expected) => {
    const sorted = names.map((name, index) => camera(`id-${index}`, name)).sort(catalogOrder);
    expect(sorted.map((item) => item.name)).toEqual(expected);
  });

  it('orders equal names by ID, whatever order they arrive in', () => {
    const one = [camera('b', 'Gate'), camera('a', 'Gate')].sort(catalogOrder).map((item) => item.id);
    const two = [camera('a', 'Gate'), camera('b', 'Gate')].sort(catalogOrder).map((item) => item.id);
    expect(one).toEqual(['a', 'b']);
    expect(two).toEqual(['a', 'b']);
  });

  it('reads the catalog of the API fixture, every camera with its state', () => {
    const data = new MirrorData();
    data.replace({ generation: snapshot.generation, after: snapshot.revision }, snapshot.items as Entry[]);
    const catalog = catalogFrom(data.state);
    expect(catalog.length).toBeGreaterThan(0);
    expect(catalog.every((item) => typeof item.name === 'string' && ['active', 'hidden', 'disabled'].includes(item.state))).toBe(true);
    const disabled = catalogFrom(published([catalogEntry('r', 'Old', { enabled: false, state: 'disabled' })]));
    expect(disabled).toEqual([{ id: 'r', name: 'Old', enabled: false, state: 'disabled' }]);
  });
});

describe('tracks that are not moving, for the media worker', () => {
  function trackEntry(id: string, since: number | null, version = 1): Entry {
    return { id, version, resource: { kind: 'track', data: { camera_id: 'a', class: 2, start_us: 1, last_us: 2, max_confidence: 0.9,
      stationary_since_us: since } } } as Entry;
  }

  it('gives the set when it changes, nothing when it does not, and an empty set when the session ends', async () => {
    const send = vi.fn<typeof fetch>(async (input) => {
      const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
      if (path === '/session') return Response.json(session);
      if (path === '/info') return Response.json(info);
      if (path === '/logout') return new Response(null, { status: 204 });
      return Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
    });
    const { make, state } = standIn();
    const sets: [string, number | null][][] = [];
    const store = new SessionStore({
      origin, send, deviceName: () => 'Safari on Mac', mirror: make, stillTracks: (tracks) => sets.push([...tracks]),
      media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
    });
    await store.start();
    const camera = catalogEntry('a', 'Carport');
    state.set(published([camera, trackEntry('car', 100), trackEntry('walker', null)]));
    expect(sets).toEqual([[['car', 100], ['walker', null]]]);
    // Another kind changing, or a track changing something else, sends nothing.
    state.set(published([camera, healthEntry('a', 'streaming'), trackEntry('car', 100, 2), trackEntry('walker', null, 2)]));
    expect(sets).toHaveLength(1);
    state.set(published([camera, trackEntry('car', 100, 3), trackEntry('walker', 500, 3)]));
    expect(sets.at(-1)).toEqual([['car', 100], ['walker', 500]]);
    // The car set off: the server cleared stationary_since_us and its entry stays, moving.
    state.set(published([camera, trackEntry('car', null, 4), trackEntry('walker', 500, 3)]));
    expect(sets.at(-1)).toEqual([['car', null], ['walker', 500]]);
    // Then it ended and its entry left the mirror.
    state.set(published([camera, trackEntry('walker', 500, 3)]));
    expect(sets.at(-1)).toEqual([['walker', 500]]);
    expect(sets).toHaveLength(4);
    await store.signOut();
    expect(sets.at(-1)).toEqual([]);
    expect(sets).toHaveLength(5);
    store.dispose();
  });
});

describe('the event socket and this person’s access, for Settings', () => {
  const at = (state: MirrorState, change: Partial<MirrorState>): MirrorState => ({ ...state, ...change });

  it('is not down while it first connects; down from the drop, through every retry, snapshot and connecting phase, until a socket opens', async () => {
    const { store, mirrorState, setClock } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set({ ...EMPTY, phase: 'connecting' });
    expect(get(store.connection)).toEqual({ down: false, retryAt: null, since: null, unreachable: false });
    const ready = published([catalogEntry('cam-1', 'Porch')]);
    mirrorState.set(ready);
    expect(get(store.connection).down).toBe(false);
    // The socket closed: the mirror says so at once, before its /info check answers. Since says when.
    setClock(2_000);
    mirrorState.set(at(ready, { phase: 'retrying' }));
    expect(get(store.connection)).toEqual({ down: true, retryAt: null, since: 2_000, unreachable: false });
    setClock(3_000);
    mirrorState.set(at(ready, { phase: 'retrying', retryAt: 5_000 }));
    expect(get(store.connection)).toEqual({ down: true, retryAt: 5_000, since: 2_000, unreachable: false });
    mirrorState.set(at(ready, { phase: 'snapshot' }));
    expect(get(store.connection)).toEqual({ down: true, retryAt: null, since: 2_000, unreachable: false });
    mirrorState.set(at(ready, { phase: 'connecting' }));
    expect(get(store.connection)).toEqual({ down: true, retryAt: null, since: 2_000, unreachable: false });
    mirrorState.set(ready);
    expect(get(store.connection)).toEqual({ down: false, retryAt: null, since: null, unreachable: false });
    store.dispose();
  });

  it('stays down through a reconnect attempt when no socket ever opened', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    mirrorState.set({ ...EMPTY, phase: 'connecting' });
    mirrorState.set({ ...EMPTY, phase: 'retrying', retryAt: 9 });
    mirrorState.set({ ...EMPTY, phase: 'snapshot' });
    expect(get(store.connection).down).toBe(true);
    mirrorState.set({ ...EMPTY, phase: 'connecting' });
    expect(get(store.connection).down).toBe(true);
    mirrorState.set(published([]));
    expect(get(store.connection).down).toBe(false);
    store.dispose();
  });

  it('is down when the first attempt fails, and up again when someone signs out', async () => {
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info), '/logout': () => new Response(null, { status: 204 }) });
    await store.start();
    mirrorState.set({ ...EMPTY, phase: 'retrying', retryAt: 9 });
    expect(get(store.connection)).toEqual({ down: true, retryAt: 9, since: 1_000, unreachable: false });
    await store.signOut();
    expect(get(store.connection)).toEqual({ down: false, retryAt: null, since: null, unreachable: false });
    store.dispose();
  });

  it('the browser’s online event tries the event socket again at once while it waits', async () => {
    const { store, mirrorState, network } = storeFor({ '/session': ok(session), '/info': ok(info) });
    const retryNow = vi.spyOn(store, 'retryConnection');
    await store.start();
    mirrorState.set(published([]));
    network.dispatchEvent(new Event('online'));
    expect(retryNow).toHaveBeenCalledOnce();
    store.dispose();
    network.dispatchEvent(new Event('online'));
    expect(retryNow).toHaveBeenCalledOnce();
  });

  it('a reset that throws the entries away checks access until /session is read for its new snapshot; one that resumes does not', async () => {
    let reads = 0;
    const { store, mirrorState } = storeFor({ '/session': () => { reads++; return Response.json(session); }, '/info': ok(info) });
    await store.start();
    const first = published([catalogEntry('cam-1', 'Porch')]);
    mirrorState.set(first);
    expect(get(store.access)).toBe('current');
    // A reset the mirror resumes from keeps its entries: no check.
    mirrorState.set(at(first, { cursor: null, phase: 'snapshot', resets: 1 }));
    expect(get(store.access)).toBe('current');
    mirrorState.set(at(first, { resets: 1 }));
    // Permissions changed: the entries are thrown away and access is checked until the read for the new snapshot.
    mirrorState.set({ ...EMPTY, resets: 2, discards: 1, detail: 'permissions_changed' });
    expect(get(store.access)).toBe('checking');
    const before = reads;
    mirrorState.set({ ...published([]), resets: 2, discards: 1 });
    await vi.waitFor(() => expect(get(store.access)).toBe('current'));
    expect(reads).toBe(before + 1);
    store.dispose();
  });

  /** Holds every read of /session until `answer(i, reply)` releases the i-th. */
  function holdSessions(store: SessionStore) {
    const held: ((reply: Response) => void)[] = [];
    const send = (store.client as unknown as { send: typeof fetch }).send;
    (store.client as unknown as { send: typeof fetch }).send = async (input, init) => {
      if (String(input).endsWith('/v0/session')) return new Promise<Response>((done) => { held.push(done); });
      return send(input, init);
    };
    return { held, answer: (i: number, reply: Response) => held[i](reply) };
  }
  const viewer = { ...session, role: 'viewer' as const };

  it('a failed check keeps access unknown (not the cached role) until a check succeeds', async () => {
    const { store } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const { answer } = holdSessions(store);
    const check = store.checkAccess();
    expect(get(store.access)).toBe('checking');
    answer(0, Response.json({ code: 'unavailable', message: 'Busy.' }, { status: 503 }));
    await check;
    expect(get(store.access)).toBe('check-failed');
    const again = store.checkAccess();
    expect(get(store.access)).toBe('checking');
    answer(1, Response.json(viewer));
    await again;
    expect(get(store.access)).toBe('current');
    expect(get(store.recorder)?.session.role).toBe('viewer');
    store.dispose();
  });

  it('an older /session answer (a visibility refresh already out) never settles a check', async () => {
    const { store } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const { held, answer } = holdSessions(store);
    const visible = store.refresh();
    await vi.waitFor(() => expect(held).toHaveLength(1));
    const check = store.checkAccess();
    await vi.waitFor(() => expect(held).toHaveLength(2));
    // The refresh that was already out answers first, with the old admin role: still checking.
    answer(0, Response.json(session));
    await visible;
    expect(get(store.access)).toBe('checking');
    answer(1, Response.json(viewer));
    await check;
    expect(get(store.access)).toBe('current');
    expect(get(store.recorder)?.session.role).toBe('viewer');
    store.dispose();
  });

  it('a newer read (a visibility refresh after the check) settles it when it answers, and the check’s own superseded answer doesn’t', async () => {
    const { store } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const { held, answer } = holdSessions(store);
    const check = store.checkAccess();
    await vi.waitFor(() => expect(held).toHaveLength(1));
    const visible = store.refresh();
    await vi.waitFor(() => expect(held).toHaveLength(2));
    answer(0, Response.json(session));
    await check;
    expect(get(store.access)).toBe('checking');
    answer(1, Response.json(viewer));
    await visible;
    expect(get(store.access)).toBe('current');
    expect(get(store.recorder)?.session.role).toBe('viewer');
    store.dispose();
  });

  it('a reset’s check that keeps failing offers Try Again (check-failed), and Try Again reads at once', async () => {
    let failing = true;
    const { store, mirrorState } = storeFor({
      '/session': () => (failing ? Response.json({ code: 'unavailable', message: 'Busy.' }, { status: 503 }) : Response.json(session)),
      '/info': ok(info),
    });
    failing = false;
    await store.start();
    mirrorState.set(published([catalogEntry('cam-1', 'Porch')]));
    failing = true;
    mirrorState.set({ ...EMPTY, resets: 1, discards: 1, detail: 'permissions_changed' });
    mirrorState.set({ ...published([]), resets: 1, discards: 1 });
    await vi.waitFor(() => expect(get(store.access)).toBe('check-failed'));
    failing = false;
    const again = store.checkAccess();
    expect(get(store.access)).toBe('checking');
    await again;
    await vi.waitFor(() => expect(get(store.access)).toBe('current'));
    expect(get(store.grants)).toEqual({ reset: 1, ready: true });
    store.dispose();
  });

  it('the sign-in generation is null behind the signed-out sheet, which still shows the admin', async () => {
    const { store, mirror } = storeFor({ '/session': ok({ ...session, role: 'admin' }), '/info': ok(info) });
    await store.start();
    const first = store.signInGeneration();
    expect(first).not.toBeNull();
    mirror.signedOut();
    expect(get(store).phase).toBe('ended');
    // The sheet still shows who was signed in, but nothing belongs to that sign-in any more.
    expect(get(store.recorder)?.session.role).toBe('admin');
    expect(store.signInGeneration()).toBeNull();
    store.dispose();
  });

  it('checkAccess reads /session again and is checking until it answers', async () => {
    let answer!: () => void;
    const { store } = storeFor({ '/session': ok(session), '/info': ok(info) });
    await store.start();
    const send = (store.client as unknown as { send: typeof fetch }).send;
    (store.client as unknown as { send: typeof fetch }).send = async (input, init) => {
      if (String(input).endsWith('/v0/session')) await new Promise<void>((done) => { answer = done; });
      return send(input, init);
    };
    const check = store.checkAccess();
    expect(get(store.access)).toBe('checking');
    answer();
    await check;
    expect(get(store.access)).toBe('current');
    store.dispose();
  });
});


/** A clock whose timers run only when the test moves it on: `advance` runs each due timer in order, letting promises settle between. */
function fakeClock(start = 1_000) {
  let now = start;
  const timers: { at: number; run: () => void; live: boolean }[] = [];
  const clock: Clock = {
    now: () => now,
    after(ms, run) {
      const timer = { at: now + ms, run, live: true };
      timers.push(timer);
      return () => { timer.live = false; };
    },
  };
  const settle = async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); };
  return {
    clock,
    now: () => now,
    async advance(ms: number) {
      const end = now + ms;
      for (;;) {
        await settle();
        const next = timers.filter((timer) => timer.live && timer.at <= end).sort((a, b) => a.at - b.at)[0];
        if (!next) break;
        now = next.at;
        next.live = false;
        next.run();
      }
      now = end;
      await settle();
    },
  };
}

describe('out of reach only when the server is', () => {
  /** A store on a fake clock whose /info probes the test answers: each probe waits in `probes` until answered. */
  async function signedIn(mediaOpen = false) {
    const time = fakeClock();
    const probes: { answer: (reply: Response | 'network') => void; signal: AbortSignal | null | undefined }[] = [];
    let probing = false;
    const mediaListeners = new Set<() => void>();
    const { store, mirrorState } = storeFor({ '/session': ok(session), '/info': ok(info) },
      { clock: time.clock, now: time.now, mediaLink: { open: () => mediaOpen, watch: (listener) => { mediaListeners.add(listener); return () => mediaListeners.delete(listener); } } });
    await store.start();
    const send = (store.client as unknown as { send: typeof fetch }).send;
    (store.client as unknown as { send: typeof fetch }).send = async (input, init) => {
      if (!probing || !String(input).endsWith('/v0/info')) return send(input, init);
      return new Promise<Response>((done, fail) => {
        init?.signal?.addEventListener('abort', () => fail(new DOMException('Aborted', 'AbortError')));
        probes.push({ signal: init?.signal, answer: (reply) => reply === 'network' ? fail(new TypeError('Failed to fetch')) : done(reply) });
      });
    };
    const ready = published([catalogEntry('cam-1', 'Porch')]);
    mirrorState.set(ready);
    probing = true;
    const drop = (retryAt?: number) => mirrorState.set({ ...ready, phase: 'retrying', lost: true, retryAt });
    const kind = () => linkStatus(get(store.connection)).kind;
    return { store, mirrorState, ready, time, probes, drop, kind, setMedia: (open: boolean) => { mediaOpen = open; for (const listener of [...mediaListeners]) listener(); } };
  }

  it('the event socket alone down while /info answers: Reconnecting, never the banner, and /info is asked again each round', async () => {
    const { store, time, probes, drop, kind } = await signedIn();
    drop();
    expect(kind()).toBe('reconnecting');
    // The drop's own check, at once: answered, it decides nothing.
    expect(probes).toHaveLength(1);
    probes[0].answer(Response.json(info));
    await time.advance(2_999);
    expect(probes).toHaveLength(1);
    await time.advance(1);
    expect(probes).toHaveLength(2);
    probes[1].answer(Response.json(info));
    await time.advance(0);
    expect(kind()).toBe('reconnecting');
    expect(get(store.connection).unreachable).toBe(false);
    // The mirror's next round: asked again, and still answered.
    drop(time.now() + 15_000);
    await time.advance(0);
    expect(probes).toHaveLength(3);
    probes[2].answer(Response.json(info));
    await time.advance(60_000);
    expect(kind()).toBe('reconnecting');
    store.dispose();
  });

  it('/info held past its 5 s deadline, with no media socket open: the banner', async () => {
    const { store, time, probes, drop, kind } = await signedIn();
    drop();
    await time.advance(3_000);
    // The drop's own check, still out, is replaced: the deadline counts from 3 s.
    expect(probes).toHaveLength(2);
    expect(probes[0].signal?.aborted).toBe(true);
    await time.advance(4_999);
    expect(kind()).toBe('reconnecting');
    await time.advance(1);
    expect(probes[1].signal?.aborted).toBe(true);
    expect(kind()).toBe('offline');
    expect(get(store.connection).unreachable).toBe(true);
    store.dispose();
  });

  it('/info failing while a media socket is still open: Reconnecting; once media is down too, the banner', async () => {
    const { store, time, probes, drop, kind, setMedia } = await signedIn(true);
    drop();
    await time.advance(3_000);
    probes[1].answer('network');
    await time.advance(0);
    expect(kind()).toBe('reconnecting');
    setMedia(false);
    drop(time.now() + 2_000);
    await time.advance(0);
    expect(kind()).toBe('offline');
    // The mirror's next round asks again, and still no answer: still the banner.
    expect(probes).toHaveLength(3);
    probes[2].answer('network');
    await time.advance(0);
    expect(kind()).toBe('offline');
    store.dispose();
  });

  it('/info failed with media open, then media closes: the banner at once, with no new check', async () => {
    const { store, time, probes, drop, kind, setMedia } = await signedIn(true);
    drop();
    await time.advance(3_000);
    probes[1].answer('network');
    await time.advance(0);
    expect(kind()).toBe('reconnecting');
    setMedia(false);
    expect(kind()).toBe('offline');
    expect(get(store.connection).unreachable).toBe(true);
    expect(probes).toHaveLength(2);
    store.dispose();
  });

  it('the banner showing, then media opens: it goes, and comes back when media closes again', async () => {
    const { store, time, probes, drop, kind, setMedia } = await signedIn();
    drop();
    await time.advance(3_000);
    probes[1].answer('network');
    await time.advance(0);
    expect(kind()).toBe('offline');
    setMedia(true);
    expect(kind()).toBe('reconnecting');
    expect(get(store.connection).unreachable).toBe(false);
    setMedia(false);
    expect(kind()).toBe('offline');
    expect(probes).toHaveLength(2);
    store.dispose();
  });

  it('media changes while the event socket is up change nothing', async () => {
    const { store, time, probes, kind, setMedia } = await signedIn(true);
    setMedia(false);
    setMedia(true);
    await time.advance(10_000);
    expect(kind()).toBe('connected');
    expect(probes).toHaveLength(0);
    store.dispose();
  });

  it('the drop’s own check failing decides nothing: Reconnecting until the check sent at 3 s fails', async () => {
    const { store, time, probes, drop, kind } = await signedIn();
    drop();
    probes[0].answer('network');
    await time.advance(2_999);
    expect(kind()).toBe('reconnecting');
    expect(get(store.connection).unreachable).toBe(false);
    await time.advance(1);
    expect(probes).toHaveLength(2);
    probes[1].answer('network');
    await time.advance(0);
    expect(kind()).toBe('offline');
    store.dispose();
  });

  it('a slow mirror reset is no lost link: nothing shows, and /info is not probed', async () => {
    const { store, mirrorState, ready, time, probes, kind } = await signedIn();
    mirrorState.set({ ...ready, phase: 'retrying', lost: false, retryAt: time.now() + 250 });
    expect(kind()).toBe('connected');
    mirrorState.set({ ...ready, cursor: null, phase: 'snapshot', resets: 1 });
    await time.advance(20_000);
    expect(get(store.connection).down).toBe(false);
    expect(probes).toHaveLength(0);
    expect(kind()).toBe('connected');
    store.dispose();
  });

  it('a pending /info that answers 401: the signed-out sheet, never the banner', async () => {
    const { store, time, probes, drop } = await signedIn();
    const seen: boolean[] = [];
    const stop = store.connection.subscribe((value) => seen.push(value.unreachable === true));
    drop();
    await time.advance(3_000);
    probes[1].answer(Response.json({ code: 'unauthenticated', message: 'No session' }, { status: 401 }));
    await time.advance(10_000);
    expect(store.current.phase).toBe('ended');
    expect(seen).not.toContain(true);
    stop();
    store.dispose();
  });
});


describe('one outage check, owned by the session; the real mirror and the session together', () => {
  type Socket = { onopen?: () => void; onclose?: () => void; onmessage?: (event: MessageEvent) => void; close: () => void };
  /**
   * The real mirror under the real session, on fake timers: /info answers at once until `hold()`, then waits for the
   * test; every new event socket fails at once while `failing`, as one to a server that is not there does.
   */
  async function together() {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const clock: Clock = { now: () => Date.now(), after: (ms, run) => { const timer = setTimeout(run, ms); return () => clearTimeout(timer); } };
    const infos: { signal?: AbortSignal | null; answered: boolean; answer: (reply: Reply) => void }[] = [];
    let holding = false;
    let failing = false;
    let ended = false;
    const sockets: Socket[] = [];
    const send = vi.fn<typeof fetch>(async (input, init) => {
      const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
      if (ended && path !== '/logout') return Response.json({ code: 'unauthenticated', message: 'No session' }, { status: 401 });
      if (path === '/info' && holding) {
        return new Promise<Response>((done, fail) => {
          const entry = { signal: init?.signal, answered: false, answer: (reply: Reply) => {
            entry.answered = true;
            if (reply === 'network') fail(new TypeError('Failed to fetch'));
            else done(reply);
          } };
          init?.signal?.addEventListener('abort', () => fail(new DOMException('Aborted', 'AbortError')));
          infos.push(entry);
        });
      }
      if (path === '/session') return Response.json(session);
      if (path === '/info') return Response.json(info);
      if (path === '/snapshot') return Response.json(snapshot);
      if (path === '/logout') return new Response(null, { status: 204 });
      return Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
    });
    const store = new SessionStore({
      origin, send, deviceName: () => 'Safari on Mac', now: () => Date.now(), clock,
      media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }), network: new EventTarget(),
      mediaLink: { open: () => false, watch: () => () => {} },
      mirror: (client, signedOut) => mirrorStores(Object.assign(Object.create(client), {
        events: () => {
          const socket: Socket = { close: vi.fn() };
          sockets.push(socket);
          if (failing) setTimeout(() => socket.onclose?.(), 0);
          return socket as unknown as WebSocket;
        },
      }), signedOut),
    });
    await store.start();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0].onopen?.();
    expect(linkStatus(get(store.connection)).kind).toBe('connected');
    /** /info requests sent and neither answered nor aborted. */
    const out = () => infos.filter((entry) => !entry.answered && !entry.signal?.aborted);
    return {
      store, sockets, infos, out,
      kind: () => linkStatus(get(store.connection)).kind,
      /** The server stops answering: the open socket closes, every new one fails, /info is held. */
      drop() { holding = true; failing = true; sockets.at(-1)!.onclose?.(); },
      back() { failing = false; },
      /** The server ends the session: the socket closes, and every request (and socket) is refused. */
      end() { ended = true; failing = true; sockets.at(-1)!.onclose?.(); },
    };
  }
  afterEach(() => { vi.useRealTimers(); });

  it('every reply held: one /info at a time (the drop’s own at once, replaced at 3 s by the outage check), and the banner when that one’s 5 s run out, at 8 s', async () => {
    const t = await together();
    t.drop();
    await vi.advanceTimersByTimeAsync(0);
    expect(t.out()).toHaveLength(1);
    let most = 0;
    for (let ms = 0; ms < 7_999; ms += 1) {
      await vi.advanceTimersByTimeAsync(1);
      most = Math.max(most, t.out().length);
      if (ms === 3_000) expect(t.infos[0].signal?.aborted).toBe(true);
    }
    expect(t.kind()).toBe('reconnecting');
    expect(t.infos).toHaveLength(2);
    expect(t.infos[1].signal?.aborted).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(t.kind()).toBe('offline');
    expect(t.infos[1].signal?.aborted).toBe(true);
    expect(most).toBe(1);
    t.store.dispose();
  });

  it('the server ends the session: its 401 is found at the drop, before the mirror tries its socket again', async () => {
    const t = await together();
    const seen: boolean[] = [];
    const stop = t.store.connection.subscribe((value) => seen.push(value.unreachable === true));
    t.end();
    await vi.advanceTimersByTimeAsync(0);
    expect(t.store.current.phase).toBe('ended');
    await vi.advanceTimersByTimeAsync(30_000);
    expect(t.sockets).toHaveLength(1);
    expect(seen).not.toContain(true);
    stop();
    t.store.dispose();
  });

  it('a 401 still pending when the event socket comes back: dropped, no sheet, nothing left asking', async () => {
    const t = await together();
    t.drop();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(t.out()).toHaveLength(1);
    const pending = t.out()[0];
    t.back();
    // The mirror's next round opens a socket that stays open.
    await vi.advanceTimersByTimeAsync(5_000);
    t.sockets.at(-1)!.onopen?.();
    expect(t.kind()).toBe('connected');
    expect(pending.signal?.aborted).toBe(true);
    pending.answer(Response.json({ code: 'unauthenticated', message: 'No session' }, { status: 401 }));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(t.store.current.phase).toBe('signed-in');
    expect(t.kind()).toBe('connected');
    expect(t.out()).toHaveLength(0);
    t.store.dispose();
  });

  it('signed out while the check is out: its request aborted, no deadline left to fire, nothing asked again', async () => {
    const t = await together();
    t.drop();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(t.out()).toHaveLength(1);
    const pending = t.out()[0];
    await t.store.signOut();
    await vi.advanceTimersByTimeAsync(0);
    expect(t.store.current.phase).toBe('signed-out');
    expect(pending.signal?.aborted).toBe(true);
    const asked = t.infos.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(t.infos).toHaveLength(asked);
    expect(get(t.store.connection).unreachable).not.toBe(true);
    expect(vi.getTimerCount()).toBe(0);
    t.store.dispose();
  });
});
