// The session's `people` store: people, devices and keys from the mirror's `user`, `device` and `key` entries,
// null until the first snapshot and whenever no one is signed in, and published only when one of them changed.
import { describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import userItem from '../../crates/sw-api/fixtures/user.json';
import type { Entry } from '../src/lib/sw/api';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { SessionStore, type SessionMirror } from '../src/ui/session';

const origin = 'https://127.0.0.1:8443';
const info = { id: 'installation', versions: ['v0'], capabilities: [], timezone: 'Etc/UTC', now_us: 1, build: 'test', classes: [] };
const session = { kind: 'device', principal_id: 'device-1', user_id: userItem.id, role: 'admin', grants: [] };
const EMPTY: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' };

function storeWithMirror() {
  const state = writable<MirrorState>(EMPTY);
  const make = (): SessionMirror => ({ start() {}, stop() { state.set({ ...EMPTY, phase: 'signed-out' }); }, state });
  const send = vi.fn<typeof fetch>(async (input) => {
    const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
    if (path === '/session') return Response.json(session);
    if (path === '/info') return Response.json(info);
    if (path === '/logout') return new Response(null, { status: 204 });
    return Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
  });
  const store = new SessionStore({
    origin, send, deviceName: () => 'Browser', mirror: make,
    media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
  });
  return { store, state };
}

function published(entries: readonly Entry[]): MirrorState {
  const data = new MirrorData();
  data.replace({ generation: 'g', after: 1 }, entries);
  return { ...data.state, phase: 'connected' };
}

const user = (version = 1, name = 'Viewer') => ({ id: userItem.id, version, resource: { kind: 'user', data: { ...userItem.value, name } } }) as unknown as Entry;
const device = (id: string) => ({ id, version: 1, resource: { kind: 'device', data: { user_id: userItem.id, name: id, created_us: 5, expires_us: null, grants: null } } }) as unknown as Entry;
const key = (id: string) => ({ id, version: 1, resource: { kind: 'key', data: { user_id: userItem.id, name: id, created_us: 7, grants: [] } } }) as unknown as Entry;
const catalog = { id: 'cam', version: 1, resource: { kind: 'catalog', data: { name: 'Cam', enabled: true, retired: false } } } as unknown as Entry;

describe('the session’s people', () => {
  it('null until the first snapshot; then people, devices and keys by ID with their versions', async () => {
    const { store, state } = storeWithMirror();
    await store.start();
    expect(get(store.people)).toBeNull();
    state.set(published([user(), device('d1'), key('k1')]));
    const people = get(store.people);
    expect(people?.users.get(userItem.id)).toEqual({ id: userItem.id, version: 1, value: { ...userItem.value, name: 'Viewer' } });
    expect([...people!.devices.keys()]).toEqual(['d1']);
    expect(people?.keys.get('k1')?.value.created_us).toBe(7);
    store.dispose();
  });

  it('published again only when a person, device or key changed, a new version included', async () => {
    const { store, state } = storeWithMirror();
    await store.start();
    state.set(published([user(), device('d1'), catalog]));
    const seen: unknown[] = [];
    const stop = store.people.subscribe((value) => seen.push(value));
    // A resnapshot with the same entries, and another kind changing, publish nothing.
    state.set(published([user(), device('d1'), catalog]));
    state.set(published([user(), device('d1'), { ...catalog, version: 2 } as Entry]));
    expect(seen).toHaveLength(1);
    // The same person written again unchanged still has a new version for the next If-Match.
    state.set(published([user(2), device('d1'), catalog]));
    expect(seen).toHaveLength(2);
    expect(get(store.people)?.users.get(userItem.id)?.version).toBe(2);
    state.set(published([user(2, 'Sam'), device('d1'), catalog]));
    expect(get(store.people)?.users.get(userItem.id)?.value.name).toBe('Sam');
    stop();
    store.dispose();
  });

  it('cleared when the mirror throws its entries away (an authorization reset), and published again only from the fresh snapshot', async () => {
    const { store, state } = storeWithMirror();
    await store.start();
    state.set(published([user(), device('d1'), key('k1')]));
    expect(get(store.people)?.keys.size).toBe(1);
    const seen: unknown[] = [];
    const stop = store.people.subscribe((value) => seen.push(value));
    // A cursorless reset that discards: nothing of the admin projection is kept, even before access is checked.
    state.set({ ...EMPTY, resets: 1, discards: 1, detail: 'permissions_changed' });
    expect(get(store.access)).toBe('checking');
    expect(get(store.people)).toBeNull();
    // The fresh snapshot (now a viewer's: their own devices only) is what is published next.
    state.set({ ...published([user(), device('d1')]), resets: 1, discards: 1 });
    expect(get(store.people)?.keys.size).toBe(0);
    expect([...get(store.people)!.devices.keys()]).toEqual(['d1']);
    expect(seen.map((value) => value === null ? null : 'people')).toEqual(['people', null, 'people']);
    stop();
    store.dispose();
  });

  it('gone when the session ends', async () => {
    const { store, state } = storeWithMirror();
    await store.start();
    state.set(published([user()]));
    expect(get(store.people)).not.toBeNull();
    store.reportSignedOut();
    expect(store.current.phase).toBe('ended');
    expect(get(store.people)).toBeNull();
    store.dispose();
  });
});
