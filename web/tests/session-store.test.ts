import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import { Mirror, type MirrorState } from '../src/lib/sw/mirror';
import { recorderOf, SessionStore, type Recorder, type SessionState, type SignInState } from '../src/ui/session';

const origin = 'https://127.0.0.1:8443';
const info = { id: 'installation', versions: ['v0'], capabilities: [], timezone: 'Etc/UTC', now_us: 1, build: 'test', classes: [] };
const session = { kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'viewer', grants: [] };
const CODE = 'Zk3q-9vXPa_secret-invitation-code-0123456789';

type Reply = Response | 'network';
type Handler = (init: RequestInit | undefined) => Reply;

/** A recorder behind the control client: one scripted answer per path, recording each request. */
function fakeRecorder(routes: Record<string, Handler>) {
  const calls: { path: string; init?: RequestInit }[] = [];
  const send = vi.fn<typeof fetch>(async (input, init) => {
    const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
    calls.push({ path, init });
    const reply = routes[path]?.(init) ?? Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
    if (reply === 'network') throw new TypeError('Failed to fetch');
    return reply;
  });
  return { send, calls, routes };
}

const ok = (body: unknown, status = 200): Handler => () => Response.json(body, { status });
const error = (status: number, code: string, headers: Record<string, string> = {}): Handler => () =>
  Response.json({ code, message: `Server message for ${code}` }, { status, headers });
const signedIn = () => ({ '/session': ok(session), '/info': ok(info) });
const signedOut = () => ({ '/session': error(401, 'unauthenticated'), '/info': error(401, 'unauthenticated') });

class FakeVisibility extends EventTarget { visibilityState = 'visible'; }

/** These tests are about the session's own calls; its mirror is a stand-in that makes none (session-mirror.test.ts). */
const idleMirror = () => ({
  start() {}, stop() {},
  state: writable<MirrorState>({ cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' }),
});

function storeFor(routes: Record<string, Handler>) {
  const recorder = fakeRecorder(routes);
  const media = new EventTarget();
  const visibility = new FakeVisibility();
  const network = new EventTarget();
  const dropPictures = vi.fn();
  const store = new SessionStore({
    origin, send: recorder.send, deviceName: () => 'Safari on Mac', dropPictures, media, visibility, network, mirror: idleMirror,
  });
  const states: SessionState[] = [];
  const forms: SignInState[] = [];
  store.subscribe((state) => states.push(state));
  store.form.subscribe((form) => forms.push(form));
  return { store, recorder, media, visibility, network, dropPictures, states, forms };
}

let consoleCalls: unknown[][];
beforeEach(() => {
  consoleCalls = [];
  for (const method of ['log', 'info', 'warn', 'error', 'debug'] as const) {
    vi.spyOn(console, method).mockImplementation((...args) => { consoleCalls.push(args); });
  }
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('app start', () => {
  it('starts signed in with what /info and /session returned', async () => {
    const { store, states, recorder } = storeFor(signedIn());
    expect(store.current).toEqual({ phase: 'loading' });
    await store.start();
    expect(store.current).toEqual({ phase: 'signed-in', info, session });
    expect(states.map((state) => state.phase)).toEqual(['loading', 'signed-in']);
    expect(recorder.calls.map((call) => call.path)).toEqual(['/session', '/info']);
    store.dispose();
  });

  it('starts signed out when /session answers 401, without asking /info', async () => {
    const { store, recorder, dropPictures } = storeFor(signedOut());
    await store.start();
    expect(store.current).toEqual({ phase: 'signed-out' });
    expect(recorder.calls.map((call) => call.path)).toEqual(['/session']);
    expect(dropPictures).not.toHaveBeenCalled();
    store.dispose();
  });

  it('starts unreachable, retries, and signs in once the recorder answers', async () => {
    const { store, recorder, states } = storeFor({ '/session': () => 'network', '/info': ok(info) });
    await store.start();
    expect(store.current).toMatchObject({ phase: 'unreachable', retrying: false });

    recorder.routes['/session'] = () => Response.json({ code: 'unavailable', message: 'Busy' }, { status: 503 });
    await store.retry();
    expect(store.current).toMatchObject({ phase: 'unreachable', retrying: false });

    recorder.routes['/session'] = ok(session);
    const retried = store.retry();
    expect(store.current).toEqual({ phase: 'unreachable', retrying: true, retryAt: null });
    await retried;
    expect(store.current).toEqual({ phase: 'signed-in', info, session });
    expect(states.map((state) => state.phase)).toEqual(
      ['loading', 'unreachable', 'unreachable', 'unreachable', 'unreachable', 'signed-in']);
    store.dispose();
  });

  it('treats an unreadable /info as unreachable', async () => {
    const { store } = storeFor({ '/session': ok(session), '/info': () => new Response('<html>', { status: 502 }) });
    await store.start();
    expect(store.current).toMatchObject({ phase: 'unreachable', retrying: false });
    store.dispose();
  });

  it('out of reach at start, it tries again by itself after 1, 2, 4 and 8 s, then every 15 s, saying when', async () => {
    vi.useFakeTimers();
    // The middle of each wait's spread.
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    vi.setSystemTime(1_000_000);
    const { store, recorder } = storeFor({ '/session': () => 'network', '/info': ok(info) });
    await store.start();
    const waits: number[] = [];
    for (let attempt = 0; attempt < 6; attempt++) {
      const state = store.current;
      if (state.phase !== 'unreachable' || state.retryAt === null) throw new Error('Expected a wait.');
      expect(state.retrying).toBe(false);
      waits.push(state.retryAt - Date.now());
      await vi.advanceTimersByTimeAsync(state.retryAt - Date.now());
    }
    expect(waits).toEqual([1_000, 2_000, 4_000, 8_000, 15_000, 15_000]);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(7);
    recorder.routes['/session'] = ok(session);
    await vi.advanceTimersByTimeAsync(15_000);
    expect(store.current).toEqual({ phase: 'signed-in', info, session });
    store.dispose();
  });

  it('out of reach at start, each wait is spread, and the countdown is to the try', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    vi.spyOn(Math, 'random').mockReturnValue(0.1);
    const { store, recorder } = storeFor({ '/session': () => 'network', '/info': ok(info) });
    await store.start();
    const state = store.current;
    if (state.phase !== 'unreachable' || state.retryAt === null) throw new Error('Expected a wait.');
    expect(state.retryAt - Date.now()).toBe(840);
    await vi.advanceTimersByTimeAsync(839);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(2);
    store.dispose();
  });

  it('Retry now and the browser’s online event try at once, and the wait starts again from 1 s', async () => {
    vi.useFakeTimers();
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    vi.setSystemTime(1_000_000);
    const { store, recorder, network } = storeFor({ '/session': () => 'network', '/info': ok(info) });
    await store.start();
    await vi.advanceTimersByTimeAsync(1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(store.current).toMatchObject({ phase: 'unreachable', retryAt: Date.now() + 4_000 });
    await store.retry();
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(4);
    expect(store.current).toMatchObject({ phase: 'unreachable', retrying: false, retryAt: Date.now() + 1_000 });
    network.dispatchEvent(new Event('online'));
    await vi.advanceTimersByTimeAsync(0);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(5);
    expect(store.current).toMatchObject({ phase: 'unreachable', retryAt: Date.now() + 1_000 });
    // The timer it replaced asks nothing more.
    await vi.advanceTimersByTimeAsync(999);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(5);
    store.dispose();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(recorder.calls.filter((call) => call.path === '/session')).toHaveLength(5);
  });
});

describe('redeeming a code', () => {
  async function signedOutStore(redeem: Handler) {
    const parts = storeFor({ ...signedOut(), '/pairings/redeem': redeem });
    await parts.store.start();
    return parts;
  }

  it('signs in with the code, a fresh key and the made-up device name, then reads the session', async () => {
    const parts = await signedOutStore(ok({ item: {} }, 201));
    parts.recorder.routes['/session'] = ok(session);
    parts.recorder.routes['/info'] = ok(info);
    const outcome = await parts.store.signIn(`  \n${CODE}\r\n `);
    expect(outcome).toEqual({ ok: true });
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session });
    const redeem = parts.recorder.calls.find((call) => call.path === '/pairings/redeem')!;
    expect(JSON.parse(String(redeem.init?.body))).toEqual({ code: CODE, name: 'Safari on Mac', delivery: 'cookie' });
    expect(new Headers(redeem.init?.headers).get('Idempotency-Key')).toMatch(/^[0-9a-f-]{36}$/);
    expect(get(parts.store.form)).toEqual({ busy: false, problem: null, waitSeconds: 0 });
    parts.store.dispose();
  });

  it('marks the form busy during the attempt', async () => {
    let answer!: (response: Response) => void;
    const parts = storeFor({ ...signedOut() });
    await parts.store.start();
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { answer = done; }));
    const attempt = parts.store.signIn(CODE);
    expect(get(parts.store.form)).toEqual({ busy: true, problem: null, waitSeconds: 0 });
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem: 'failed' });
    answer(Response.json({ code: 'unauthenticated', message: 'No' }, { status: 401 }));
    expect(await attempt).toEqual({ ok: false, problem: 'wrong' });
    parts.store.dispose();
  });

  it.each([
    ['a wrong code (401)', error(401, 'unauthenticated'), 'wrong'],
    ['a code already used (409)', error(409, 'already_issued'), 'used'],
    ['an expired code (410)', error(410, 'expired'), 'expired'],
    ['a refused origin (403)', error(403, 'forbidden'), 'failed'],
    ['a busy recorder (503)', error(503, 'unavailable'), 'failed'],
    ['an unreadable answer', (): Reply => new Response('<html>', { status: 500 }), 'failed'],
    ['no answer at all', (): Reply => 'network', 'unreachable'],
  ] as const)('names %s in the form and stays signed out', async (_, redeem, problem) => {
    const parts = await signedOutStore(redeem);
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem });
    expect(get(parts.store.form)).toEqual({ busy: false, problem, waitSeconds: 0 });
    expect(parts.store.current).toEqual({ phase: 'signed-out' });
    expect(parts.dropPictures).not.toHaveBeenCalled();
    parts.store.dispose();
  });

  it('keeps the idempotency key when the same code is tried again after a network failure, and only then', async () => {
    const parts = await signedOutStore(() => 'network');
    await parts.store.signIn(CODE);
    await parts.store.signIn(` ${CODE} `);
    await parts.store.signIn('another-code');
    parts.recorder.routes['/pairings/redeem'] = error(401, 'unauthenticated');
    await parts.store.signIn('another-code');
    await parts.store.signIn('another-code');
    const keys = parts.recorder.calls.filter((call) => call.path === '/pairings/redeem')
      .map((call) => new Headers(call.init?.headers).get('Idempotency-Key'));
    expect(keys[1]).toBe(keys[0]);
    expect(keys[2]).not.toBe(keys[1]);
    expect(keys[3]).toBe(keys[2]);
    expect(keys[4]).not.toBe(keys[3]);
    parts.store.dispose();
  });

  it('ignores an empty code without calling the recorder', async () => {
    const parts = await signedOutStore(ok({}, 201));
    expect(await parts.store.signIn(' \n\t ')).toEqual({ ok: false, problem: 'empty' });
    expect(parts.recorder.calls.some((call) => call.path === '/pairings/redeem')).toBe(false);
    parts.store.dispose();
  });

  it('clears a problem when the code is edited', async () => {
    const parts = await signedOutStore(error(409, 'already_issued'));
    await parts.store.signIn(CODE);
    parts.store.dismissProblem();
    expect(get(parts.store.form)).toEqual({ busy: false, problem: null, waitSeconds: 0 });
    parts.store.dispose();
  });

  it('names the failure once when the code is accepted but /session answers 401', async () => {
    const parts = await signedOutStore(ok({}, 201));
    const before = parts.forms.length;
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem: 'failed' });
    expect(parts.forms.slice(before)).toEqual([
      { busy: true, problem: null, waitSeconds: 0 },
      { busy: false, problem: 'failed', waitSeconds: 0 },
    ]);
    parts.store.dispose();
  });

  it('names no problem when a later read took over from the attempt', async () => {
    const parts = await signedOutStore(ok({}, 201));
    let held!: (response: Response) => void;
    parts.recorder.send.mockImplementationOnce(async () => Response.json({}, { status: 201 }));
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { held = done; }));
    const before = parts.forms.length;
    const attempt = parts.store.signIn(CODE);
    await vi.waitFor(() => expect(held).toBeDefined());
    const later = parts.store.start();
    held(Response.json({ code: 'unauthenticated', message: 'No' }, { status: 401 }));
    expect(await attempt).toEqual({ ok: false, problem: 'failed' });
    await later;
    expect(parts.forms.slice(before)).toEqual([
      { busy: true, problem: null, waitSeconds: 0 },
      { busy: false, problem: null, waitSeconds: 0 },
    ]);
    parts.store.dispose();
  });

  it('goes to the start screen when the recorder vanishes right after accepting the code', async () => {
    const parts = await signedOutStore(ok({}, 201));
    parts.recorder.routes['/session'] = () => 'network';
    expect(await parts.store.signIn(CODE)).toEqual({ ok: true });
    expect(parts.store.current).toMatchObject({ phase: 'unreachable', retrying: false });
    parts.recorder.routes['/session'] = ok(session);
    parts.recorder.routes['/info'] = ok(info);
    await parts.store.retry();
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session });
    parts.store.dispose();
  });
});

describe('the wait after too many attempts', () => {
  it('counts down from Retry-After, refuses attempts meanwhile, and ends', async () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const parts = storeFor({ ...signedOut(), '/pairings/redeem': error(429, 'rate_limited', { 'Retry-After': '3' }) });
    await parts.store.start();
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem: 'rate-limited' });
    expect(get(parts.store.form)).toEqual({ busy: false, problem: 'rate-limited', waitSeconds: 3 });

    const before = parts.recorder.calls.length;
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem: 'rate-limited' });
    expect(parts.recorder.calls.length).toBe(before);
    parts.store.dismissProblem();
    expect(get(parts.store.form).waitSeconds).toBe(3);

    await vi.advanceTimersByTimeAsync(1_000);
    expect(get(parts.store.form)).toEqual({ busy: false, problem: 'rate-limited', waitSeconds: 2 });
    await vi.advanceTimersByTimeAsync(999);
    expect(get(parts.store.form).waitSeconds).toBe(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(get(parts.store.form).waitSeconds).toBe(1);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(get(parts.store.form)).toEqual({ busy: false, problem: null, waitSeconds: 0 });
    expect(parts.forms.map((form) => form.waitSeconds)).toEqual([0, 0, 3, 2, 1, 0]);

    parts.recorder.routes['/pairings/redeem'] = error(401, 'unauthenticated');
    expect(await parts.store.signIn(CODE)).toEqual({ ok: false, problem: 'wrong' });
    parts.store.dispose();
  });

  it('waits a minute when the 429 carries no usable Retry-After', async () => {
    vi.useFakeTimers({ now: 0 });
    const parts = storeFor({ ...signedOut(), '/pairings/redeem': () => new Response(null, { status: 429 }) });
    await parts.store.start();
    await parts.store.signIn(CODE);
    expect(get(parts.store.form)).toEqual({ busy: false, problem: 'rate-limited', waitSeconds: 60 });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(get(parts.store.form).waitSeconds).toBe(0);
    parts.store.dispose();
  });

  it('recomputes the wait as soon as the page is shown again', async () => {
    let clock = 0;
    vi.useFakeTimers({ now: 0 });
    const recorder = fakeRecorder({ ...signedOut(), '/pairings/redeem': error(429, 'rate_limited', { 'Retry-After': '10' }) });
    const visibility = new FakeVisibility();
    const store = new SessionStore({ origin, send: recorder.send, deviceName: () => 'x', now: () => clock,
      media: new EventTarget(), visibility });
    await store.start();
    await store.signIn(CODE);
    expect(get(store.form).waitSeconds).toBe(10);
    // The tab slept past the wait and no timer has fired yet.
    clock = 15_000;
    expect(get(store.form).waitSeconds).toBe(10);
    visibility.dispatchEvent(new Event('visibilitychange'));
    expect(get(store.form)).toEqual({ busy: false, problem: null, waitSeconds: 0 });
    expect(vi.getTimerCount()).toBe(0);
    store.dispose();
  });

  it('lets an attempt through once the time has passed, even before any timer fires', async () => {
    let clock = 0;
    vi.useFakeTimers({ now: 0 });
    const recorder = fakeRecorder({ ...signedOut(), '/pairings/redeem': error(429, 'rate_limited', { 'Retry-After': '10' }) });
    const store = new SessionStore({ origin, send: recorder.send, deviceName: () => 'x', now: () => clock,
      media: new EventTarget(), visibility: new FakeVisibility() });
    await store.start();
    await store.signIn(CODE);
    clock = 9_000;
    expect(await store.signIn(CODE)).toEqual({ ok: false, problem: 'rate-limited' });
    expect(get(store.form).waitSeconds).toBe(1);
    clock = 10_000;
    recorder.routes['/pairings/redeem'] = error(401, 'unauthenticated');
    const before = recorder.calls.length;
    expect(await store.signIn(CODE)).toEqual({ ok: false, problem: 'wrong' });
    expect(recorder.calls.length).toBe(before + 1);
    store.dispose();
  });

  it('keeps counting by the clock when a timer fires late', async () => {
    let clock = 0;
    vi.useFakeTimers({ now: 0 });
    const recorder = fakeRecorder({ ...signedOut(), '/pairings/redeem': error(429, 'rate_limited', { 'Retry-After': '10' }) });
    const store = new SessionStore({ origin, send: recorder.send, deviceName: () => 'x', now: () => clock,
      media: new EventTarget(), visibility: new FakeVisibility() });
    await store.start();
    await store.signIn(CODE);
    expect(get(store.form).waitSeconds).toBe(10);
    clock = 7_500;
    await vi.advanceTimersByTimeAsync(1_000);
    expect(get(store.form).waitSeconds).toBe(3);
    store.dispose();
  });
});

describe('signed out while using it', () => {
  async function signedInStore() {
    const parts = storeFor({ ...signedIn(), '/catalog': ok({ items: [], next_cursor: null }) });
    await parts.store.start();
    return parts;
  }

  it('ends the session when any call answers 401, dropping pictures and running every cleanup', async () => {
    const parts = await signedInStore();
    const mirrorStop = vi.fn();
    const failing = vi.fn(() => { throw new Error('cleanup failed'); });
    parts.store.onSignedOut(failing);
    parts.store.onSignedOut(mirrorStop);
    parts.recorder.routes['/catalog'] = error(401, 'unauthenticated');
    const result = await parts.store.client.catalog();
    expect(result).toMatchObject({ ok: false, status: 401 });
    expect(parts.store.current).toEqual({ phase: 'ended', info, session });
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    expect(mirrorStop).toHaveBeenCalledTimes(1);
    expect(failing).toHaveBeenCalledTimes(1);

    // Further 401s do not end it twice.
    await parts.store.client.catalog();
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    parts.store.dispose();
  });

  it('ends the session when the page comes back into view and /session answers 401', async () => {
    const parts = await signedInStore();
    parts.recorder.routes['/session'] = error(401, 'unauthenticated');
    parts.visibility.visibilityState = 'hidden';
    parts.visibility.dispatchEvent(new Event('visibilitychange'));
    await vi.waitFor(() => expect(parts.recorder.calls.length).toBe(2));
    parts.visibility.visibilityState = 'visible';
    parts.visibility.dispatchEvent(new Event('visibilitychange'));
    await vi.waitFor(() => expect(parts.store.current.phase).toBe('ended'));
    parts.store.dispose();
  });

  it('keeps the newest /session after a refresh', async () => {
    const parts = await signedInStore();
    const admin = { ...session, role: 'admin' };
    parts.recorder.routes['/session'] = ok(admin);
    await parts.store.refresh();
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session: admin });
    parts.store.dispose();
  });

  it('never lets an older /session answer replace a newer one', async () => {
    const parts = await signedInStore();
    let slow!: (response: Response) => void;
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { slow = done; }));
    const older = parts.store.refresh();
    const admin = { ...session, role: 'admin' };
    parts.recorder.routes['/session'] = ok(admin);
    await parts.store.refresh();
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session: admin });
    slow(Response.json(session));
    await older;
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session: admin });
    parts.store.dispose();
  });

  it('ends the session on the media worker’s signed-out report', async () => {
    const parts = await signedInStore();
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    expect(parts.store.current.phase).toBe('ended');
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    parts.store.dispose();
  });

  it('ends the session on the mirror’s signed-out report', async () => {
    const parts = await signedInStore();
    parts.recorder.routes['/snapshot'] = error(401, 'unauthenticated');
    const report = vi.spyOn(parts.store, 'reportSignedOut');
    const mirror = new Mirror(parts.store.client, () => {}, parts.store.reportSignedOut);
    parts.store.onSignedOut(() => mirror.stop());
    mirror.start();
    await vi.waitFor(() => expect(parts.store.current.phase).toBe('ended'));
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    report.mockRestore();
    parts.store.dispose();

    // The mirror's own callback, with no control client in between, ends a session too.
    const direct = await signedInStore();
    const stopped = new Mirror({ snapshot: async () => ({ ok: false, kind: 'api', code: 'unauthenticated',
      error: { code: 'unauthenticated', message: 'No' }, status: 401 }), events: () => { throw new Error(); } },
    () => {}, direct.store.reportSignedOut);
    stopped.start();
    await vi.waitFor(() => expect(direct.store.current.phase).toBe('ended'));
    direct.store.dispose();
  });

  it('ignores 401 reports while signed out, and from redeem or logout', async () => {
    const parts = storeFor({ ...signedOut(), '/pairings/redeem': error(401, 'unauthenticated') });
    await parts.store.start();
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    await parts.store.signIn(CODE);
    expect(parts.store.current).toEqual({ phase: 'signed-out' });
    expect(parts.dropPictures).not.toHaveBeenCalled();
    parts.store.dispose();
  });

  it('signs in again from the sheet, and a late 401 from before does not reopen it', async () => {
    const parts = await signedInStore();
    let lateAnswer!: (response: Response) => void;
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { lateAnswer = done; }));
    const late = parts.store.client.catalog();
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    expect(parts.store.current.phase).toBe('ended');

    parts.recorder.routes['/pairings/redeem'] = ok({}, 201);
    expect(await parts.store.signIn(CODE)).toEqual({ ok: true });
    expect(parts.store.current).toEqual({ phase: 'signed-in', info, session });
    lateAnswer(Response.json({ code: 'unauthenticated', message: 'No' }, { status: 401 }));
    await late;
    expect(parts.store.current.phase).toBe('signed-in');
    parts.store.dispose();
  });
});

describe('after dispose', () => {
  /** A store whose next request is held until `answer` is called. */
  async function heldStore(routes: Record<string, Handler>) {
    vi.useFakeTimers({ now: 0 });
    const parts = storeFor(routes);
    await parts.store.start();
    let answer!: (response: Response) => void;
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { answer = done; }));
    return { ...parts, answer: (response: Response) => answer(response) };
  }

  function expectQuiet(parts: Awaited<ReturnType<typeof heldStore>>, states: number, forms: number, requests: number) {
    expect(parts.states.length).toBe(states);
    expect(parts.forms.length).toBe(forms);
    expect(parts.recorder.send.mock.calls.length).toBe(requests);
    expect(vi.getTimerCount()).toBe(0);
  }

  it('a 429 that arrives after dispose sets no wait and no timer', async () => {
    const parts = await heldStore(signedOut());
    const attempt = parts.store.signIn(CODE);
    parts.store.dispose();
    const counts = [parts.states.length, parts.forms.length, parts.recorder.send.mock.calls.length] as const;
    parts.answer(Response.json({ code: 'rate_limited', message: 'Wait' }, { status: 429, headers: { 'Retry-After': '30' } }));
    await attempt;
    await vi.advanceTimersByTimeAsync(31_000);
    expectQuiet(parts, ...counts);
  });

  it('a 201 that arrives after dispose starts no request and signs nobody in', async () => {
    const parts = await heldStore({ ...signedOut() });
    parts.recorder.routes['/session'] = ok(session);
    parts.recorder.routes['/info'] = ok(info);
    const attempt = parts.store.signIn(CODE);
    parts.store.dispose();
    const counts = [parts.states.length, parts.forms.length, parts.recorder.send.mock.calls.length] as const;
    parts.answer(Response.json({}, { status: 201 }));
    await attempt;
    expectQuiet(parts, ...counts);
    expect(parts.store.current.phase).toBe('signed-out');
  });

  it('a 401 from another call after dispose runs no cleanup and changes nothing', async () => {
    const parts = await heldStore(signedIn());
    const cleanup = vi.fn();
    parts.store.onSignedOut(cleanup);
    const call = parts.store.client.catalog();
    parts.store.dispose();
    const counts = [parts.states.length, parts.forms.length, parts.recorder.send.mock.calls.length] as const;
    parts.answer(Response.json({ code: 'unauthenticated', message: 'No' }, { status: 401 }));
    await call;
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    parts.store.reportSignedOut();
    expectQuiet(parts, ...counts);
    expect(cleanup).not.toHaveBeenCalled();
    expect(parts.dropPictures).not.toHaveBeenCalled();
    expect(parts.store.current.phase).toBe('signed-in');
  });

  it('starts no request once disposed', async () => {
    const parts = storeFor(signedIn());
    await parts.store.start();
    parts.store.dispose();
    const requests = parts.recorder.send.mock.calls.length;
    await parts.store.refresh();
    await parts.store.signIn(CODE);
    await parts.store.signOut();
    await parts.store.start();
    await parts.store.retry();
    expect(parts.recorder.send.mock.calls.length).toBe(requests);
    expect(parts.store.current.phase).toBe('signed-in');
  });
});

describe('signing out', () => {
  it('calls the server, then goes to the signed-out state and drops protected data', async () => {
    const parts = storeFor({ ...signedIn(), '/logout': () => new Response(null, { status: 204 }) });
    await parts.store.start();
    const cleanup = vi.fn();
    parts.store.onSignedOut(cleanup);
    expect(await parts.store.signOut()).toBe(true);
    expect(parts.recorder.calls.at(-1)?.init?.method).toBe('POST');
    expect(parts.store.current).toEqual({ phase: 'signed-out' });
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    parts.store.dispose();
  });

  it('treats a 401 from logout as already signed out, without the sheet', async () => {
    const parts = storeFor({ ...signedIn(), '/logout': error(401, 'unauthenticated') });
    await parts.store.start();
    expect(await parts.store.signOut()).toBe(true);
    expect(parts.states.map((state) => state.phase)).toEqual(['loading', 'signed-in', 'signed-out']);
    parts.store.dispose();
  });

  it('stays signed in when the recorder cannot be reached', async () => {
    const parts = storeFor({ ...signedIn(), '/logout': () => 'network' });
    await parts.store.start();
    expect(await parts.store.signOut()).toBe(false);
    expect(parts.store.current.phase).toBe('signed-in');
    expect(parts.dropPictures).not.toHaveBeenCalled();
    parts.store.dispose();
  });

  it('shares one attempt between two calls made at once', async () => {
    let answer!: (response: Response) => void;
    const parts = storeFor({ ...signedIn() });
    await parts.store.start();
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { answer = done; }));
    const first = parts.store.signOut();
    const second = parts.store.signOut();
    expect(second).toBe(first);
    // The revocation makes another call answer 401 before the sign-out finishes: no sheet.
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    answer(new Response(null, { status: 204 }));
    expect(await Promise.all([first, second])).toEqual([true, true]);
    expect(parts.states.map((state) => state.phase)).toEqual(['loading', 'signed-in', 'signed-out']);
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    parts.store.dispose();
  });

  it('two failing calls at once stay one attempt, and nothing ends in between', async () => {
    let answer!: (response: Response) => void;
    const parts = storeFor({ ...signedIn() });
    await parts.store.start();
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { answer = done; }));
    const first = parts.store.signOut();
    const second = parts.store.signOut();
    answer(Response.json({ code: 'unavailable', message: 'Busy' }, { status: 503 }));
    expect(await Promise.all([first, second])).toEqual([false, false]);
    expect(parts.store.current.phase).toBe('signed-in');
    expect(parts.recorder.send.mock.calls.filter(([url]) => String(url).endsWith('/logout'))).toHaveLength(1);
    parts.store.dispose();
  });

  it('keeps a 401 that arrives during a sign-out which then fails, and ends with the sheet', async () => {
    let answer!: (response: Response) => void;
    const parts = storeFor({ ...signedIn(), '/catalog': error(401, 'unauthenticated') });
    await parts.store.start();
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((done) => { answer = done; }));
    const leaving = parts.store.signOut();
    await parts.store.client.catalog();
    expect(parts.store.current.phase).toBe('signed-in');
    answer(Response.json({ code: 'unavailable', message: 'Busy' }, { status: 503 }));
    expect(await leaving).toBe(false);
    expect(parts.store.current).toEqual({ phase: 'ended', info, session });
    expect(parts.dropPictures).toHaveBeenCalledTimes(1);
    parts.store.dispose();
  });

  it('keeps the media’s report during a sign-out the recorder never answers, and ends with the sheet', async () => {
    let fail!: (error: Error) => void;
    const parts = storeFor({ ...signedIn() });
    await parts.store.start();
    parts.recorder.send.mockImplementationOnce(() => new Promise<Response>((_, reject) => { fail = reject; }));
    const leaving = parts.store.signOut();
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    expect(parts.store.current.phase).toBe('signed-in');
    fail(new TypeError('Failed to fetch'));
    expect(await leaving).toBe(false);
    expect(parts.store.current.phase).toBe('ended');
    parts.store.dispose();
  });

  it('stops listening once disposed', async () => {
    const parts = storeFor(signedIn());
    await parts.store.start();
    parts.store.dispose();
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    expect(parts.store.current.phase).toBe('signed-in');
  });
});

/** Every string reachable from `root` by enumerating own properties, enumerable or not, and by serialising it. */
function reachable(root: unknown): string {
  const seen = new Set<unknown>();
  const strings: string[] = [];
  const walk = (value: unknown, depth: number) => {
    if (typeof value === 'string') { strings.push(value); return; }
    if (value === null || typeof value !== 'object' || seen.has(value) || depth > 8) return;
    seen.add(value);
    for (const key of Reflect.ownKeys(value)) {
      if (typeof key === 'string') strings.push(key);
      let child: unknown;
      try { child = (value as Record<PropertyKey, unknown>)[key]; } catch { continue; }
      walk(child, depth + 1);
    }
  };
  walk(root, 0);
  let serialised = '';
  try { serialised = JSON.stringify(root); } catch { serialised = ''; }
  return strings.join('\n') + '\n' + serialised;
}

describe('the code stays secret', () => {
  it('appears in nothing reachable from the store or logged, after every outcome, the end of a session and dispose', async () => {
    vi.useFakeTimers({ now: 0 });
    const outcomes: [string, Handler][] = [
      ['network', () => 'network'], ['wrong', error(401, 'unauthenticated')], ['network again', () => 'network'],
      ['used', error(409, 'already_issued')], ['expired', error(410, 'expired')],
      ['unreadable', () => new Response('<html>', { status: 500 })], ['network once more', () => 'network'],
      ['rate limited', error(429, 'rate_limited', { 'Retry-After': '1' })], ['signed in', ok({}, 201)],
    ];
    const parts = storeFor({ ...signedOut(), '/logout': () => new Response(null, { status: 204 }) });
    const check = (when: string) => {
      const text = reachable({ store: parts.store, client: parts.store.client, form: parts.store.form, states: parts.states, forms: parts.forms });
      expect(text.includes(CODE), when).toBe(false);
      expect(text.includes('secret-invitation'), when).toBe(false);
    };
    await parts.store.start();
    for (const [name, outcome] of outcomes) {
      parts.recorder.routes['/pairings/redeem'] = outcome;
      if (name === 'signed in') {
        parts.recorder.routes['/session'] = ok(session);
        parts.recorder.routes['/info'] = ok(info);
      }
      const result = await parts.store.signIn(`\n${CODE} `);
      expect(JSON.stringify(result)).not.toContain(CODE);
      check(`straight after ${name}`);
      parts.store.dismissProblem();
      check(`after dismissing ${name}`);
      await vi.advanceTimersByTimeAsync(1_000);
      check(`a second after ${name}`);
    }
    expect(parts.store.current.phase).toBe('signed-in');

    // From the sheet: a network failure holds the code's key; signing out ends the session and drops it.
    parts.media.dispatchEvent(new Event('sw-media-signed-out'));
    expect(parts.store.current.phase).toBe('ended');
    parts.recorder.routes['/pairings/redeem'] = () => 'network';
    await parts.store.signIn(CODE);
    check('after a network failure on the sheet');
    expect(await parts.store.signOut()).toBe(true);
    check('after the session ended');
    await parts.store.signIn(CODE);
    const keys = parts.recorder.calls.filter((call) => call.path === '/pairings/redeem')
      .map((call) => new Headers(call.init?.headers).get('Idempotency-Key'));
    expect(keys.at(-1)).not.toBe(keys.at(-2));
    check('after another network failure');
    parts.store.dispose();
    check('after dispose');

    expect(JSON.stringify(consoleCalls)).not.toContain(CODE);
    expect(consoleCalls).toEqual([]);
  });
});

describe('what a screen draws from', () => {
  it('gives the information and the session while signed in and under the sheet, and nothing otherwise', () => {
    // The fake recorder's information has only the fields these tests use.
    const signedInState = { phase: 'signed-in', info, session } as unknown as SessionState;
    const endedState = { phase: 'ended', info, session } as unknown as SessionState;
    expect(recorderOf({ phase: 'loading' })).toBeNull();
    expect(recorderOf({ phase: 'unreachable', retrying: false, retryAt: 9 })).toBeNull();
    expect(recorderOf({ phase: 'unreachable', retrying: true, retryAt: null })).toBeNull();
    expect(recorderOf({ phase: 'signed-out' })).toBeNull();
    expect(recorderOf(signedInState)).toEqual({ info, session });
    expect(recorderOf(endedState)).toEqual({ info, session });
  });

  it('follows the store, and does not change when the session ends under the sheet', async () => {
    const parts = storeFor({
      ...signedIn(), '/catalog': ok({ items: [], next_cursor: null }),
      '/pairings/redeem': ok({ item: {} }, 201), '/logout': () => new Response(null, { status: 204 }),
    });
    const seen: (Recorder | null)[] = [];
    const stop = parts.store.recorder.subscribe((value) => seen.push(value));
    expect(seen).toEqual([null]);

    await parts.store.start();
    expect(seen).toEqual([null, { info, session }]);

    parts.recorder.routes['/catalog'] = error(401, 'unauthenticated');
    await parts.store.client.catalog();
    expect(parts.store.current.phase).toBe('ended');
    expect(seen).toHaveLength(2);

    // Signing in again from the sheet reads the recorder afresh.
    const admin = { ...session, role: 'admin' };
    parts.recorder.routes['/session'] = ok(admin);
    expect(await parts.store.signIn(CODE)).toEqual({ ok: true });
    expect(seen).toEqual([null, { info, session }, { info, session: admin }]);

    // A screen that subscribes later gets the current value straight away.
    stop();
    const late: (Recorder | null)[] = [];
    const stopLate = parts.store.recorder.subscribe((value) => late.push(value));
    expect(late).toEqual([{ info, session: admin }]);

    expect(await parts.store.signOut()).toBe(true);
    expect(late).toEqual([{ info, session: admin }, null]);
    expect(get(parts.store.recorder)).toBeNull();
    stopLate();
    parts.store.dispose();
  });
});

describe('a full sign-in asked for', () => {
  const refusal = () => Response.json({ code: 'forbidden', message: 'No', reason: 'full_sign_in_required' }, { status: 403 });
  const signingOut = () => ({ ...signedIn(), '/logout': () => new Response(null, { status: 204 }) });

  it('is asked for that reason only, and a sign-out clears it', async () => {
    const { store, recorder } = storeFor(signingOut());
    await store.start();
    recorder.routes['/server-settings/account-email'] = error(403, 'forbidden');
    await store.client.setAccountEmail(null);
    expect(get(store.fullSignIn)).toBe(false);
    recorder.routes['/server-settings/account-email'] = refusal;
    expect(await store.client.setAccountEmail(null)).toMatchObject({ ok: false, error: { reason: 'full_sign_in_required' } });
    expect(get(store.fullSignIn)).toBe(true);
    await store.signOut();
    expect(get(store.fullSignIn)).toBe(false);
    store.dispose();
  });

  it('is cleared when the session ends and when another begins', async () => {
    const { store, recorder } = storeFor(signingOut());
    recorder.routes['/server-settings/account-email'] = refusal;
    await store.start();
    await store.client.setAccountEmail(null);
    store.reportSignedOut();
    expect(get(store.fullSignIn)).toBe(false);
    await store.start();
    await store.client.setAccountEmail(null);
    expect(get(store.fullSignIn)).toBe(true);
    await store.start();
    expect(get(store.fullSignIn)).toBe(false);
    store.dispose();
  });

  it('ignores a refusal of a request from an earlier session', async () => {
    const { store, recorder } = storeFor(signingOut());
    await store.start();
    let answer = (_: Response) => {};
    recorder.send.mockImplementationOnce(() => new Promise((resolve) => { answer = resolve; }));
    const late = store.client.setAccountEmail(null);
    await store.signOut();
    await store.start();
    answer(refusal());
    expect(await late).toMatchObject({ ok: false, status: 403 });
    expect(get(store.fullSignIn)).toBe(false);
    store.dispose();
  });
});
