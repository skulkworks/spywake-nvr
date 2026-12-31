import { afterEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import type { Activity, ActivityQuery, Info } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { SessionStore, type SessionMirror } from '../src/ui/session';
import { daysInInterval } from '../src/ui/timeline/days';
import { SettledActivityQuery } from '../src/ui/timeline/overview-activity';
import { OverviewHold } from '../src/ui/timeline/overview-hold';
import { CAM1, FakeClock, INFO, INFO_WITHOUT_ANALYSIS } from './events-fakes';

// The grants signal the session publishes after a mirror reset (SessionStore.grants), and the all-cameras timeline's
// hold on it (OverviewHold): from the start of a reset until a read of /session for it has succeeded, nothing that
// names cameras by grant is asked for.

const origin = 'https://127.0.0.1:8443';
const EMPTY: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' };
const grantsOf = (playback: boolean) => ({ kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'viewer',
  grants: [{ camera_id: CAM1, live: true, playback }] });

const BASE_INFO: Info = {
  id: 'installation', versions: ['v0'], capabilities: [...INFO.capabilities], timezone: INFO.timezone, now_us: 1_800_000_000_000_000,
  build: 'test', classes: [...INFO.classes],
  limits: {
    export_max_duration_us: 3_600_000_000, export_max_bytes: 4_294_967_296, playback_credit_max: 64, playback_max_duration_us: 604_800_000_000,
    media_instances_per_credential: 4, coverage_max_cameras: 16, coverage_max_buckets: 2048, export_max_gaps: 128,
  },
};
const PHASE1_INFO: Info = { ...BASE_INFO, capabilities: [...INFO_WITHOUT_ANALYSIS.capabilities] };

type Reply = Response | Promise<Response>;

function harness(info: Info) {
  const routes: Record<string, () => Reply> = { '/session': () => Response.json(grantsOf(true)), '/info': () => Response.json(info) };
  const reads: string[] = [];
  const send = vi.fn<typeof fetch>(async (input) => {
    const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
    reads.push(path);
    const route = routes[path];
    return route ? route() : Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
  });
  const state = writable<MirrorState>(EMPTY);
  const make = (): SessionMirror => ({ start() {}, stop() { state.set({ ...EMPTY, phase: 'signed-out' }); }, state });
  const clock = new FakeClock();
  const store = new SessionStore({
    origin, send, clock, deviceName: () => 'Safari on Mac', mirror: make,
    media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
  });
  /** A complete snapshot after `resets` resets. */
  const snapshot = (resets: number) => {
    const data = new MirrorData();
    data.replace({ generation: `g${resets}`, after: 1 }, []);
    state.set({ ...data.state, phase: 'connected', resets });
  };
  /** The start of a reset: the mirror threw its cursor away and is taking a new snapshot. */
  const resetStarts = (resets: number, detail = 'generation_changed') => state.set({ ...EMPTY, resets, detail, discards: resets });
  const sessionReads = () => reads.filter((path) => path === '/session').length;
  return { store, routes, clock, snapshot, resetStarts, sessionReads };
}

/** Lets the replies already given settle (fetch, JSON and the store's own promise chain). */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function deferred() {
  let resolve!: (reply: Response) => void;
  const promise = new Promise<Response>((done) => { resolve = done; });
  return { promise, resolve };
}

afterEach(() => { vi.restoreAllMocks(); });

describe('the session\'s grants after a mirror reset', () => {
  it('are not ready from the start of a reset until /session is read after its snapshot, and then carry the new grants', async () => {
    const t = harness(PHASE1_INFO);
    await t.store.start();
    t.snapshot(0);
    expect(get(t.store.grants)).toEqual({ reset: null, ready: true });
    const before = t.sessionReads();
    t.routes['/session'] = () => Response.json(grantsOf(false));
    t.resetStarts(1);
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: false });
    t.snapshot(1);
    expect(t.sessionReads()).toBe(before + 1);
    expect(get(t.store.grants).ready).toBe(false);
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: true });
    expect(t.store.current.phase === 'signed-in' && t.store.current.session.grants[0].playback).toBe(false);
    t.store.dispose();
  });

  it('stay not ready while the read fails, and read again until it succeeds', async () => {
    const t = harness(PHASE1_INFO);
    await t.store.start();
    t.snapshot(0);
    t.routes['/session'] = () => Response.json({ code: 'unavailable', message: 'busy' }, { status: 503 });
    t.resetStarts(1);
    t.snapshot(1);
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: false });
    const reads = t.sessionReads();
    t.routes['/session'] = () => Response.json(grantsOf(true));
    t.clock.advance(250);
    expect(t.sessionReads()).toBe(reads + 1);
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: true });
    t.store.dispose();
  });

  it('stay not ready when a second reset starts while the first one\'s read is out, until the second\'s own read', async () => {
    const t = harness(PHASE1_INFO);
    await t.store.start();
    t.snapshot(0);
    const first = deferred();
    t.routes['/session'] = () => first.promise;
    t.resetStarts(1);
    t.snapshot(1);
    t.resetStarts(2);
    expect(get(t.store.grants)).toEqual({ reset: 2, ready: false });
    // The first read answers after the second reset started: it says nothing about the grants now.
    first.resolve(Response.json(grantsOf(true)));
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 2, ready: false });
    t.routes['/session'] = () => Response.json(grantsOf(false));
    t.snapshot(2);
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 2, ready: true });
    t.store.dispose();
  });

  it('stay not ready when another read of /session supersedes the grants read, and read again', async () => {
    const t = harness(PHASE1_INFO);
    await t.store.start();
    t.snapshot(0);
    const first = deferred();
    t.routes['/session'] = () => first.promise;
    t.resetStarts(1);
    t.snapshot(1);
    // A visibility refresh goes out after the grants read and answers first.
    t.routes['/session'] = () => Response.json(grantsOf(true));
    const refresh = t.store.refresh();
    first.resolve(Response.json(grantsOf(true)));
    await refresh;
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: false });
    const reads = t.sessionReads();
    t.clock.advance(250);
    expect(t.sessionReads()).toBe(reads + 1);
    await settle();
    expect(get(t.store.grants)).toEqual({ reset: 1, ready: true });
    t.store.dispose();
  });
});

describe('OverviewHold', () => {
  it('holds at once when the sheet opens during a reset, and resumes once the grants are read', async () => {
    const t = harness(PHASE1_INFO);
    await t.store.start();
    t.snapshot(0);
    t.resetStarts(1);
    const calls: string[] = [];
    const hold = new OverviewHold(t.store.grants, { hold: () => calls.push('hold'), resume: () => calls.push('resume') });
    expect(calls).toEqual(['hold']);
    expect(hold.held).toBe(true);
    t.snapshot(1);
    await settle();
    expect(calls).toEqual(['hold', 'resume']);
    expect(hold.held).toBe(false);
    hold.dispose();
    t.store.dispose();
  });

  it('starts activity once after a reset with unchanged grants: the rebuilt mirror asks nothing while held', async () => {
    const t = harness(BASE_INFO);
    await t.store.start();
    t.snapshot(0);
    const events = get(t.store.events)!;
    const asked: { query: ActivityQuery; signal: AbortSignal }[] = [];
    const buckets = events.activityBuckets({
      clock: t.clock,
      fetchActivity: (query, signal) => {
        asked.push({ query, signal });
        return new Promise<Result<Activity>>(() => {});
      },
    });
    const settled = new SettledActivityQuery(buckets, t.clock);
    const endUs = Date.parse('2026-11-12T19:00:00Z') * 1_000;
    const query = (cameras: string[]) => ({ cameras, filter: { kinds: ['object' as const] }, startUs: endUs - 3_600_000_000, endUs, resolutionUs: 60_000_000 });
    const days = daysInInterval(endUs - 3_600_000_000, endUs, INFO.timezone).length;
    const hold = new OverviewHold(t.store.grants, {
      hold: () => settled.set(query([])),
      resume: () => settled.set(query([CAM1])),
    });
    settled.set(query([CAM1]));
    expect(asked).toHaveLength(days);

    // A reset the mirror can resume from, with the grants unchanged.
    t.resetStarts(1, 'cursor_expired');
    expect(asked.every((each) => each.signal.aborted)).toBe(true);
    t.snapshot(1);
    // The rebuilt incidents asked for nothing: the query names no camera while held.
    expect(asked).toHaveLength(days);
    await settle();
    // Resumed once the grants were read: each day asked for once.
    expect(get(t.store.grants).ready).toBe(true);
    expect(asked).toHaveLength(2 * days);
    expect(asked.slice(days).every((each) => !each.signal.aborted && each.query.cameras === CAM1)).toBe(true);
    hold.dispose();
    settled.dispose();
    t.store.dispose();
  });
});
