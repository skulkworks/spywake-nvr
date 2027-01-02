import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Lane, MediaConnection, MediaReply, Subscriptions } from '../src/lib/sw/api';
import { MediaSession } from '../src/lib/sw/media';
import type { Control } from '../src/lib/sw/control';

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

function fixture(principal = 'p1') {
  vi.stubGlobal('WebSocket', { OPEN: 1 });
  const sockets: { onmessage?: (event: MessageEvent) => void; onclose?: () => void; send: ReturnType<typeof vi.fn> }[] = [];
  const media = vi.fn((_connection: MediaConnection, _initial: Subscriptions) => {
    const socket = { readyState: 1, send: vi.fn(), close: vi.fn() };
    sockets.push(socket);
    return socket as unknown as WebSocket;
  });
  const info = vi.fn().mockResolvedValue({ ok: false, kind: 'api', status: 401 });
  const signedOut = vi.fn();
  const session = new MediaSession({ media, info, session: vi.fn().mockResolvedValue({ ok: true, value: { principal_id: principal } }) } as unknown as Control, signedOut);
  const receive = (socket: number, reply: MediaReply) => sockets[socket].onmessage?.({ data: JSON.stringify(reply) } as MessageEvent);
  const callbacks = () => ({ reply: vi.fn(), record: vi.fn(), disconnected: vi.fn() });
  return { media, sockets, receive, info, signedOut, session, callbacks };
}

const lane = (camera_id: string): Lane => ({
  lane: 1, camera_id, stream: 'main', codecs: ['avc'], source: { kind: 'live' }, tracks: false,
});

it('multiplexes views with the same local lane on one connection', async () => {
  const { session, media, callbacks, receive, sockets } = fixture();
  const first = callbacks();
  const second = callbacks();
  const a = session.open('live', [lane('a')], first);
  const b = session.open('live', [lane('b')], second);
  await Promise.resolve();
  expect(media).toHaveBeenCalledOnce();
  expect(media.mock.calls[0][1].lanes).toEqual([]);
  receive(0, { type: 'accepted', request: 1 });
  await Promise.resolve();
  expect(JSON.parse(sockets[0].send.mock.lastCall?.[0])).toMatchObject({ lanes: [{ lane: 1, camera_id: 'a' }, { lane: 2, camera_id: 'b' }] });
  receive(0, { type: 'accepted', request: 2 });
  expect(first.reply.mock.lastCall?.[0].request).toBe(1);
  expect(second.reply.mock.lastCall?.[0].request).toBe(1);
  receive(0, { type: 'closed', lane: 2, reason: 'unavailable' });
  expect(first.reply).toHaveBeenCalledOnce();
  expect(second.reply.mock.lastCall?.[0]).toEqual({ type: 'closed', lane: 1, reason: 'unavailable' });
  b.close();
  await Promise.resolve();
  expect(JSON.parse(sockets[0].send.mock.lastCall?.[0])).toMatchObject({ type: 'subscribe', lanes: [{ lane: 1 }] });
  a.close();
});

it('closes the connection with a normal closure code when its last view closes and wants the slot back', async () => {
  const { session, callbacks, receive, sockets } = fixture();
  const a = session.open('live', [lane('a')], callbacks());
  const b = session.open('live', [lane('b')], callbacks());
  await Promise.resolve();
  receive(0, { type: 'accepted', request: 1 });
  await Promise.resolve();
  const socket = sockets[0] as unknown as { close: ReturnType<typeof vi.fn> };
  a.close();
  await Promise.resolve();
  expect(socket.close).not.toHaveBeenCalled();
  b.close(true);
  expect(socket.close.mock.calls).toEqual([[1000]]);
});

type Handlers = { readyState: number; send: ReturnType<typeof vi.fn>; close: ReturnType<typeof vi.fn>; onopen: (() => void) | null; onmessage: unknown; onclose: unknown };

// An open live connection starts its clock at once: the first probe is what shows it opened.
it('closes a connection still connecting at once, with a normal closure code, and its open event then does nothing', async () => {
  vi.useFakeTimers();
  const { session, callbacks, sockets } = fixture();
  vi.stubGlobal('WebSocket', { OPEN: 1, CONNECTING: 0 });
  const view = session.open('live', [lane('a')], callbacks());
  await Promise.resolve();
  const socket = sockets[0] as unknown as Handlers;
  socket.readyState = 0;
  const opened = socket.onopen!;
  view.close();
  expect(socket.close.mock.calls).toEqual([[1000]]);
  expect([socket.onopen, socket.onmessage, socket.onclose]).toEqual([null, null, null]);
  // Even a handler the browser had already taken runs nothing.
  socket.readyState = 1;
  opened();
  await vi.advanceTimersByTimeAsync(1_000);
  expect(socket.send).not.toHaveBeenCalled();
  expect(socket.close).toHaveBeenCalledOnce();
});

it('a connection closed while connecting and opened again at once leaves exactly one socket that can open', async () => {
  vi.useFakeTimers();
  const { session, callbacks, sockets, media } = fixture();
  vi.stubGlobal('WebSocket', { OPEN: 1, CONNECTING: 0 });
  const first = session.open('live', [lane('a')], callbacks());
  await Promise.resolve();
  (sockets[0] as unknown as Handlers).readyState = 0;
  first.close();
  const second = session.open('live', [lane('b')], callbacks());
  await Promise.resolve();
  expect(media).toHaveBeenCalledTimes(2);
  const [old, current] = sockets as unknown as Handlers[];
  expect(old.close.mock.calls).toEqual([[1000]]);
  expect([old.onopen, old.onmessage, old.onclose]).toEqual([null, null, null]);
  expect(current.close).not.toHaveBeenCalled();
  current.onopen!();
  expect(current.send).toHaveBeenCalled();
  expect(old.send).not.toHaveBeenCalled();
  second.close();
});

it('retries a refused omission and preserves the sibling lane', async () => {
  vi.useFakeTimers();
  const { session, callbacks, receive, sockets } = fixture();
  const a = session.open('live', [lane('a')], callbacks());
  await Promise.resolve();
  receive(0, { type: 'accepted', request: 1 });
  const b = session.open('live', [lane('b')], callbacks());
  await Promise.resolve();
  receive(0, { type: 'accepted', request: 2 });
  b.close();
  await Promise.resolve();
  receive(0, { type: 'rejected', request: 3, error: { code: 'rate_limited', message: 'Try again' } });
  await Promise.resolve();
  expect(sockets[0].send).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(250);
  expect(JSON.parse(sockets[0].send.mock.lastCall?.[0])).toMatchObject({ request: 4, lanes: [{ camera_id: 'a' }] });
  receive(0, { type: 'accepted', request: 4 });
  a.close();
});

it('isolates a missing camera even when a sibling joins during the initial upgrade', async () => {
  const { session, media, callbacks, receive, sockets } = fixture();
  const bad = callbacks();
  const good = callbacks();
  const a = session.open('live', [lane('missing')], bad);
  await Promise.resolve();
  const b = session.open('live', [lane('available')], good);
  sockets[0].onclose?.();
  await Promise.resolve();
  expect(media.mock.calls[1][1].lanes).toEqual([]);
  receive(1, { type: 'accepted', request: 1 });
  await Promise.resolve();
  receive(1, { type: 'rejected', request: 2, error: { code: 'not_found', message: 'Camera missing' } });
  await Promise.resolve();
  receive(1, { type: 'rejected', request: 3, error: { code: 'not_found', message: 'Camera missing' } });
  await Promise.resolve();
  expect(JSON.parse(sockets[1].send.mock.lastCall?.[0])).toMatchObject({ request: 4, lanes: [{ camera_id: 'available' }] });
  receive(1, { type: 'accepted', request: 4 });
  expect(bad.reply.mock.lastCall?.[0]).toMatchObject({ type: 'rejected', request: 1 });
  expect(good.reply).toHaveBeenCalledWith({ type: 'accepted', request: 1 }, expect.any(Number));
  expect(good.disconnected).not.toHaveBeenCalled();
  a.close(); b.close();
});

it('probes a closed connection and signals revocation once across both purposes', async () => {
  const { session, media, callbacks, sockets, info, signedOut } = fixture();
  const a = callbacks();
  const b = callbacks();
  session.open('live', [lane('a')], a);
  session.open('archive', [], b);
  await Promise.resolve();
  expect(media.mock.calls.map(([connection]) => connection.instance)).toEqual([session.instance, session.instance]);
  sockets[0].onclose?.();
  sockets[1].onclose?.();
  await vi.waitFor(() => expect(a.disconnected).toHaveBeenCalledWith('Session ended.', expect.any(Number)));
  expect(b.disconnected).toHaveBeenCalledWith('Session ended.', expect.any(Number));
  expect(info).toHaveBeenCalledOnce();
  expect(signedOut).toHaveBeenCalledOnce();
});

it('tells a view whose change is refused how many lanes the refused set held, across every view', async () => {
  const { session, callbacks, receive, sockets } = fixture();
  const views = [callbacks(), callbacks(), callbacks()];
  const a = session.open('live', [lane('a')], views[0]);
  const b = session.open('live', [lane('b')], views[1]);
  await Promise.resolve();
  receive(0, { type: 'accepted', request: 1 });
  await Promise.resolve();
  receive(0, { type: 'accepted', request: 2 });
  const c = session.open('live', [lane('c')], views[2]);
  await Promise.resolve();
  expect(JSON.parse(sockets[0].send.mock.lastCall?.[0]).lanes).toHaveLength(3);
  receive(0, { type: 'rejected', request: 3, error: { code: 'invalid_value', message: 'invalid value' } });
  expect(views[2].reply.mock.lastCall).toEqual([{ type: 'rejected', request: 1, error: { code: 'invalid_value', message: 'invalid value' } }, expect.any(Number), 3]);
  a.close(); b.close(); c.close();
});

// The owner's grid of eight filled one camera at a time, a round trip each (2026-12-29).
describe('the cameras of a grid', () => {
  const sent = (socket: { send: ReturnType<typeof vi.fn> }) => socket.send.mock.calls.map(([text]) => JSON.parse(text));
  const cameras = (request: { lanes: Lane[] }) => request.lanes.map((item) => item.camera_id);
  const refusal = (request: number, code: string): MediaReply => ({ type: 'rejected', request, error: { code, message: `Refused: ${code}` } });

  /** A camera running on an open socket, and three more wanted at once. */
  async function running() {
    const f = fixture();
    const views = new Map(['a', 'b', 'c', 'd'].map((id) => [id, f.callbacks()]));
    const open = (id: string) => f.session.open('live', [lane(id)], views.get(id)!);
    const channels = [open('a')];
    await Promise.resolve();
    f.receive(0, { type: 'accepted', request: 1 });
    channels.push(open('b'), open('c'), open('d'));
    await Promise.resolve();
    return { ...f, views, channels };
  }

  it('are all asked for in one subscribe', async () => {
    const { sockets, receive, views } = await running();
    expect(sent(sockets[0]).map(cameras)).toEqual([['a', 'b', 'c', 'd']]);
    receive(0, { type: 'accepted', request: 2 });
    for (const view of views.values()) expect(view.reply.mock.calls.map(([reply]) => reply)).toEqual([{ type: 'accepted', request: 1 }]);
  });

  it('refused together, are asked for one at a time: only the one refused goes without, and later ones are asked for together again', async () => {
    const { session, sockets, receive, views, callbacks } = await running();
    receive(0, refusal(2, 'forbidden'));
    await Promise.resolve();
    // Nobody is told yet, and the camera that was running stays as it was.
    for (const id of ['b', 'c', 'd']) expect(views.get(id)!.reply).not.toHaveBeenCalled();
    receive(0, { type: 'accepted', request: 3 });
    await Promise.resolve();
    receive(0, refusal(4, 'forbidden'));
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 5 });
    await Promise.resolve();
    expect(sent(sockets[0]).slice(1).map(cameras)).toEqual([['a', 'b'], ['a', 'b', 'c'], ['a', 'b', 'd']]);
    expect(views.get('c')!.reply.mock.calls.map(([reply]) => reply)).toEqual([refusal(1, 'forbidden')]);
    for (const id of ['a', 'b', 'd']) {
      expect(views.get(id)!.reply.mock.calls.map(([reply]) => reply)).toEqual([{ type: 'accepted', request: 1 }]);
      expect(views.get(id)!.disconnected).not.toHaveBeenCalled();
    }
    session.open('live', [lane('e')], callbacks());
    session.open('live', [lane('f')], callbacks());
    await Promise.resolve();
    expect(cameras(sent(sockets[0]).at(-1))).toEqual(['a', 'b', 'd', 'e', 'f']);
  });

  it('held back by the rate limit, are each told so and not asked for at once', async () => {
    const { sockets, receive, views } = await running();
    receive(0, refusal(2, 'rate_limited'));
    await Promise.resolve();
    expect(sent(sockets[0])).toHaveLength(1);
    for (const id of ['b', 'c', 'd']) expect(views.get(id)!.reply.mock.calls.map(([reply]) => reply)).toEqual([refusal(1, 'rate_limited')]);
    expect(views.get('a')!.reply).toHaveBeenCalledOnce();
  });
});

it('counts the lanes the server accepted and has not closed, by purpose, stream and kind', async () => {
  const { session, callbacks, receive } = fixture();
  expect(session.census()).toEqual([]);
  const recorded: Lane = { ...lane('a'), stream: 'sub', source: { kind: 'recorded', range: { start_us: 0, end_us: 10 } } };
  const live = session.open('live', [lane('a')], callbacks());
  const archive = session.open('archive', [recorded], callbacks());
  await Promise.resolve();
  expect(session.census()).toEqual([]);
  receive(0, { type: 'accepted', request: 1 });
  expect(session.census()).toEqual([{ purpose: 'live', camera: 'a', stream: 'main', kind: 'live' }]);
  receive(1, { type: 'accepted', request: 1 });
  expect(session.census()).toEqual([
    { purpose: 'live', camera: 'a', stream: 'main', kind: 'live' },
    { purpose: 'archive', camera: 'a', stream: 'sub', kind: 'recorded' },
  ]);
  receive(1, { type: 'closed', lane: 1, reason: 'idle' });
  expect(session.census()).toEqual([{ purpose: 'live', camera: 'a', stream: 'main', kind: 'live' }]);
  archive.close();
  live.close(true);
  expect(session.census()).toEqual([]);
});

// Too many windows: a socket the server closes with 4429 (the credential's cap of instances) is not tried again
// with the ordinary backoff. The window waits, saying so, until another window of this browser says it let a slot go
// (then within a second, spread), or 15 s pass (spread by a fifth); it stops waiting once a socket is accepted.
describe('too many windows', () => {
  class FakeChannel {
    static all: FakeChannel[] = [];
    onmessage: ((event: MessageEvent) => void) | null = null;
    posted: unknown[] = [];
    constructor(readonly name: string) { FakeChannel.all.push(this); }
    postMessage(data: unknown) {
      this.posted.push(data);
      for (const other of FakeChannel.all) if (other !== this && other.name === this.name) other.onmessage?.({ data } as MessageEvent);
    }
    close() {}
  }
  const refuse = (socket: { onclose?: (event?: unknown) => void }) => socket.onclose?.({ code: 4429, reason: 'media_instances_per_credential' });
  /** The notice a window of credential `p1` gives when it lets its slot go. */
  const FREED = { type: 'freed', principal: 'p1' };

  it('waits for a slot without asking again, then asks once when another window frees one, and is accepted', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const { session, media, callbacks, sockets, receive, info } = fixture();
    const view = callbacks();
    session.open('live', [lane('a')], view);
    await Promise.resolve();
    expect(media).toHaveBeenCalledTimes(1);
    refuse(sockets[0]);
    await Promise.resolve();
    expect(session.waitingForSlot).toBe(true);
    // The view is not told the media went away (it would try again by itself), and /info is not asked.
    expect(view.disconnected).not.toHaveBeenCalled();
    expect(info).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(11_000);
    expect(media).toHaveBeenCalledTimes(1);
    // Another window of this browser lets its slot go.
    new FakeChannel('sw-media-slots').postMessage(FREED);
    await vi.advanceTimersByTimeAsync(250);
    expect(media).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(700);
    expect(media).toHaveBeenCalledTimes(2);
    expect(media.mock.calls[1][1].lanes).toMatchObject([{ camera_id: 'a' }]);
    expect(session.waitingForSlot).toBe(true);
    receive(1, { type: 'accepted', request: 1 });
    expect(session.waitingForSlot).toBe(false);
    expect(view.reply.mock.lastCall?.[0]).toMatchObject({ type: 'accepted' });
  });

  it('refused again it waits again; with no window heard it asks after 12 to 18 s, once', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const { session, media, callbacks, sockets } = fixture();
    session.open('live', [lane('a')], callbacks());
    await Promise.resolve();
    refuse(sockets[0]);
    await vi.advanceTimersByTimeAsync(11_900);
    expect(media).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(6_200);
    expect(media).toHaveBeenCalledTimes(2);
    refuse(sockets[1]);
    await vi.advanceTimersByTimeAsync(11_900);
    expect(media).toHaveBeenCalledTimes(2);
    expect(session.waitingForSlot).toBe(true);
  });

  it('a new screen in a waiting window keeps waiting: its views ask nothing until a slot is heard freed, and it says it waits again', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const { session, media, callbacks, sockets } = fixture();
    const grid = session.open('live', [lane('a'), lane('b')], callbacks());
    await Promise.resolve();
    refuse(sockets[0]);
    await vi.advanceTimersByTimeAsync(2_000);
    // The grid goes and the camera view comes: with nothing to stream for a moment the window waits for nothing.
    grid.close();
    expect(session.waitingForSlot).toBe(false);
    const camera = session.open('live', [lane('a')], callbacks());
    await vi.advanceTimersByTimeAsync(5_000);
    expect(media).toHaveBeenCalledTimes(1);
    expect(session.waitingForSlot).toBe(true);
    new FakeChannel('sw-media-slots').postMessage(FREED);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(media).toHaveBeenCalledTimes(2);
    expect(media.mock.calls[1][1].lanes).toMatchObject([{ camera_id: 'a' }]);
    camera.close();
  });

  it('a window that lets its slot go says so to the others; one that only waited, or whose last view closed, does not', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const listener = new FakeChannel('sw-media-slots');
    const heard: unknown[] = [];
    listener.onmessage = ({ data }) => heard.push(data);
    const { session, callbacks, sockets, receive } = fixture();
    const a = session.open('live', [lane('a')], callbacks());
    await Promise.resolve();
    refuse(sockets[0]);
    a.close();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.waitingForSlot).toBe(false);
    expect(heard).toEqual([]);
    const b = session.open('live', [lane('b')], callbacks());
    await vi.advanceTimersByTimeAsync(18_100);
    receive(1, { type: 'accepted', request: 1 });
    b.close(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(heard).toEqual([FREED]);
  });

  // The page names this credential when the window closes, so the worker says it while it holds a socket.
  it('says the credential its media was admitted with while a socket is open, and none before or after', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const { session, callbacks, receive } = fixture('p7');
    const view = session.open('live', [lane('a')], callbacks());
    await Promise.resolve();
    expect(session.admittedPrincipal()).toBeNull();
    receive(0, { type: 'accepted', request: 1 });
    await vi.advanceTimersByTimeAsync(0);
    expect(session.admittedPrincipal()).toBe('p7');
    view.close(true);
    expect(session.admittedPrincipal()).toBeNull();
  });

  // A hidden window showing live and recorded pictures gives its slot back only once both go.
  it('a window holding live and recorded sockets frees its slot once both have closed, not when only one has', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const listener = new FakeChannel('sw-media-slots');
    const heard: unknown[] = [];
    listener.onmessage = ({ data }) => heard.push(data);
    const { session, callbacks, receive } = fixture();
    const recorded: Lane = { ...lane('a'), source: { kind: 'recorded', range: { start_us: 0, end_us: 10 } } };
    const live = session.open('live', [lane('a')], callbacks());
    const archive = session.open('archive', [recorded], callbacks());
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    receive(1, { type: 'accepted', request: 1 });
    live.close(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(heard).toEqual([]);
    archive.close(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(heard).toEqual([FREED]);
  });

  // Notices are scoped to the credential admitted, and only ever bring the next ask earlier.
  async function waiting(principal = 'p1') {
    const f = fixture(principal);
    f.session.open('live', [lane('a')], f.callbacks());
    await Promise.resolve();
    refuse(f.sockets[0]);
    await Promise.resolve();
    return f;
  }

  it('repeated notices never put the next ask later than the first one set', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    vi.spyOn(Math, 'random').mockReturnValue(1);
    const { media } = await waiting();
    const other = new FakeChannel('sw-media-slots');
    await vi.advanceTimersByTimeAsync(2_000);
    other.postMessage(FREED);
    await vi.advanceTimersByTimeAsync(500);
    other.postMessage(FREED);
    await vi.advanceTimersByTimeAsync(350);
    expect(media).toHaveBeenCalledTimes(1);
    // 900 ms after the first notice, as it set: the second did not move it.
    await vi.advanceTimersByTimeAsync(100);
    expect(media).toHaveBeenCalledTimes(2);
  });

  // Deadlines on the monotonic clock, so the wall clock going back cannot make a notice look sooner.
  it('a notice after the wall clock went back never makes the next ask later than it was due', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date', 'performance'] });
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    vi.spyOn(Math, 'random').mockReturnValue(1);
    const { media } = await waiting();
    // Due 18 s after the refusal; 100 ms before then the wall clock is set back a minute, and a notice comes.
    await vi.advanceTimersByTimeAsync(17_900);
    vi.setSystemTime(Date.now() - 60_000);
    new FakeChannel('sw-media-slots').postMessage(FREED);
    await vi.advanceTimersByTimeAsync(150);
    expect(media).toHaveBeenCalledTimes(2);
  });

  it('a notice of another credential, or anything that is not a notice, changes nothing: the 18 s bound stands', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    vi.spyOn(Math, 'random').mockReturnValue(1);
    const { media } = await waiting();
    const other = new FakeChannel('sw-media-slots');
    await vi.advanceTimersByTimeAsync(1_000);
    for (const data of [{ type: 'freed', principal: 'p2' }, 'freed', { type: 'taken', principal: 'p1' }, { type: 'freed' }, null, 42]) {
      other.postMessage(data);
    }
    await vi.advanceTimersByTimeAsync(16_900);
    expect(media).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(200);
    expect(media).toHaveBeenCalledTimes(2);
  });

  it('several waiting windows of the credential each ask after one notice, at their own spread delays', async () => {
    vi.useFakeTimers();
    FakeChannel.all = [];
    vi.stubGlobal('BroadcastChannel', FakeChannel);
    const random = vi.spyOn(Math, 'random').mockReturnValue(1);
    const first = await waiting();
    const second = await waiting();
    const stranger = await waiting('p2');
    await vi.advanceTimersByTimeAsync(1_000);
    // The first window to hear it draws the shortest delay, the second the longest.
    random.mockReturnValueOnce(0);
    new FakeChannel('sw-media-slots').postMessage(FREED);
    await vi.advanceTimersByTimeAsync(350);
    expect([first.media, second.media, stranger.media].map((media) => media.mock.calls.length)).toEqual([2, 1, 1]);
    await vi.advanceTimersByTimeAsync(600);
    expect([first.media, second.media, stranger.media].map((media) => media.mock.calls.length)).toEqual([2, 2, 1]);
  });
});

// Every clip opened a socket of its own, over a second on a server a long way off (2026-12-27).
describe('the socket for recordings, between clips', () => {
  const recorded = (camera: string): Lane => ({ ...lane(camera), source: { kind: 'recorded', range: { start_us: 0, end_us: 10 } } });
  const sent = (socket: { send: ReturnType<typeof vi.fn> }) => socket.send.mock.calls.map(([text]) => JSON.parse(text));

  it('is kept for the next one, and closed 20 s after the last', async () => {
    vi.useFakeTimers();
    const { session, media, callbacks, receive, sockets } = fixture();
    const first = session.open('archive', [recorded('a')], callbacks());
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    first.close();
    await Promise.resolve();
    expect(sent(sockets[0])).toMatchObject([{ type: 'subscribe', request: 2, lanes: [] }]);
    receive(0, { type: 'accepted', request: 2 });
    await vi.advanceTimersByTimeAsync(19_000);
    const second = session.open('archive', [recorded('b')], callbacks());
    await Promise.resolve();
    expect(sent(sockets[0])[1]).toMatchObject({ type: 'subscribe', lanes: [{ camera_id: 'b' }] });
    receive(0, { type: 'accepted', request: 3 });
    // In use, it isn't closed.
    await vi.advanceTimersByTimeAsync(30_000);
    const socket = sockets[0] as unknown as { close: ReturnType<typeof vi.fn> };
    expect(socket.close).not.toHaveBeenCalled();
    second.close();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(socket.close).toHaveBeenCalledOnce();
    expect(media).toHaveBeenCalledOnce();
  });

  it('is opened before there is a clip where one may be picked, and not again once it has gone unused', async () => {
    vi.useFakeTimers();
    const { session, media, callbacks, receive, sockets } = fixture();
    session.warm();
    await Promise.resolve();
    expect(media.mock.calls.map(([connection, first]) => [connection.purpose, first.lanes])).toEqual([['archive', []]]);
    // Picked while it is still opening: it goes on this socket.
    session.open('archive', [recorded('a')], callbacks());
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    await Promise.resolve();
    expect(sent(sockets[0])).toMatchObject([{ type: 'subscribe', lanes: [{ camera_id: 'a' }] }]);
    const other = fixture();
    other.session.warm();
    await Promise.resolve();
    other.receive(0, { type: 'accepted', request: 1 });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(other.media).toHaveBeenCalledOnce();
  });

  it('opened ahead and refused for too many windows, waits for nothing', async () => {
    const { session, sockets } = fixture();
    session.warm();
    await Promise.resolve();
    (sockets[0].onclose as unknown as (event: unknown) => void)({ code: 4429, reason: 'media_instances_per_credential' });
    expect(session.waitingForSlot).toBe(false);
  });

  it('takes the first credit of a play not answered yet', async () => {
    const { session, callbacks, receive, sockets } = fixture();
    const view = session.open('archive', [recorded('a')], callbacks());
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    const play = view.playback(1, { op: 'play', at_us: 1, rate_quarters: 4 })!;
    expect(view.playback(1, { op: 'credit', for_request: play, pictures: 32 })).not.toBeNull();
    expect(sent(sockets[0])[1]).toMatchObject({ request: 3, action: { op: 'credit', for_request: 2, pictures: 32 } });
    expect(view.playback(1, { op: 'credit', for_request: play + 5, pictures: 1 })).toBeNull();
    view.close();
  });
});

// Going between the grid and a camera's page opened a socket each time, half a second on a server a long way off (2026-12-29).
describe('the socket for live video, between the grid and a camera’s page', () => {
  const sent = (socket: { send: ReturnType<typeof vi.fn> }) => socket.send.mock.calls.map(([text]) => JSON.parse(text)).filter(({ type }) => type === 'subscribe');
  const closed = (socket: unknown) => (socket as { close: ReturnType<typeof vi.fn> }).close.mock.calls;

  /** A camera's page that has just closed on an open socket, whose lanes the server has taken off. */
  async function left() {
    vi.useFakeTimers();
    const f = fixture();
    const page = f.session.open('live', [lane('a')], f.callbacks());
    await Promise.resolve();
    f.receive(0, { type: 'accepted', request: 1 });
    page.close();
    await Promise.resolve();
    expect(sent(f.sockets[0])).toMatchObject([{ request: 2, lanes: [] }]);
    f.receive(0, { type: 'accepted', request: 2 });
    return f;
  }

  it('is used again by the grid, whose cameras are asked for together though they come one after another', async () => {
    const { session, media, callbacks, receive, sockets } = await left();
    await vi.advanceTimersByTimeAsync(19_000);
    const grid = [];
    for (const id of ['a', 'b', 'c']) {
      grid.push(session.open('live', [lane(id)], callbacks()));
      await vi.advanceTimersByTimeAsync(3);
    }
    await vi.advanceTimersByTimeAsync(20);
    expect(sent(sockets[0]).slice(1).map(({ lanes }) => lanes.map((item: Lane) => item.camera_id))).toEqual([['a', 'b', 'c']]);
    receive(0, { type: 'accepted', request: 3 });
    // In use, it isn't closed.
    await vi.advanceTimersByTimeAsync(30_000);
    expect(closed(sockets[0])).toEqual([]);
    expect(media).toHaveBeenCalledOnce();
    for (const view of grid) view.close(true);
  });

  it('is closed 20 s after the last view, giving the window’s slot back', async () => {
    const { session, sockets } = await left();
    await vi.advanceTimersByTimeAsync(19_900);
    expect(closed(sockets[0])).toEqual([]);
    expect(session.linkOpen()).toBe(true);
    await vi.advanceTimersByTimeAsync(100);
    expect(closed(sockets[0])).toEqual([[1000]]);
    expect(session.linkOpen()).toBe(false);
  });

  it('is closed at once when the session ends', async () => {
    const { session, sockets, signedOut } = await left();
    await session.checkSession();
    expect(signedOut).toHaveBeenCalledOnce();
    expect(closed(sockets[0])).toEqual([[1000]]);
  });
});

describe('sound', () => {
  const sent = (socket: { send: ReturnType<typeof vi.fn> }) => JSON.parse(socket.send.mock.lastCall?.[0]) as { request: number; lanes: Lane[] };

  it('is never asked for with a picture, only on a lane the server has, for one lane at a time', async () => {
    const { session, media, callbacks, receive, sockets } = fixture();
    const a = session.open('live', [lane('a')], callbacks());
    a.listen(1);
    await Promise.resolve();
    expect(media.mock.calls[0][1].lanes).toEqual([lane('a')]);
    receive(0, { type: 'accepted', request: 1 });
    await Promise.resolve();
    expect(sent(sockets[0])).toMatchObject({ request: 2, lanes: [{ camera_id: 'a', sound: true }] });
    receive(0, { type: 'accepted', request: 2 });

    // Another view comes: the picture's change carries the sound as it is, then the ear moves.
    const b = session.open('live', [lane('b')], callbacks());
    b.listen(1);
    await Promise.resolve();
    expect(sent(sockets[0]).lanes.map((item) => item.sound)).toEqual([true, undefined]);
    receive(0, { type: 'accepted', request: 3 });
    await Promise.resolve();
    expect(sent(sockets[0]).lanes.map((item) => item.sound)).toEqual([undefined, true]);
    receive(0, { type: 'accepted', request: 4 });
    b.listen(null);
    await Promise.resolve();
    expect(sent(sockets[0]).lanes.map((item) => item.sound)).toEqual([undefined, undefined]);
    a.close(); b.close();
  });

  it('of a recording is asked for before the view hears of its lane, ahead of the play it sends then', async () => {
    const { session, callbacks, receive, sockets } = fixture();
    const view = callbacks();
    const a = session.open('archive', [lane('a')], view);
    a.listen(1);
    view.reply.mockImplementation((reply: { type: string }) => { if (reply.type === 'accepted') a.playback(1, { op: 'play', at_us: 0, rate_quarters: 4 }); });
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    const orders = () => sockets[0].send.mock.calls.map(([text]: string[]) => JSON.parse(text) as { type: string; lanes?: Lane[] });
    expect(orders().map(({ type, lanes }) => [type, lanes?.[0].sound])).toEqual([['subscribe', true], ['playback', undefined]]);
    // Refused, the recording plays on without it.
    receive(0, { type: 'rejected', request: 2, error: { code: 'forbidden', message: 'No' } });
    expect(view.disconnected).not.toHaveBeenCalled();
    a.close();
  });

  it('refused, leaves the picture as it was, says so once and is not asked for again', async () => {
    const { session, callbacks, receive, sockets } = fixture();
    const view = { ...callbacks(), refusedSound: vi.fn() };
    const a = session.open('live', [lane('a')], view);
    await Promise.resolve();
    receive(0, { type: 'accepted', request: 1 });
    a.listen(1);
    await Promise.resolve();
    receive(0, { type: 'rejected', request: 2, error: { code: 'forbidden', message: 'No' } });
    await Promise.resolve();
    expect(view.refusedSound.mock.calls).toEqual([['forbidden']]);
    expect(view.reply).toHaveBeenCalledOnce();
    expect(view.disconnected).not.toHaveBeenCalled();
    expect(sockets[0].send).toHaveBeenCalledOnce();
    expect(session.census()).toHaveLength(1);
    a.close();
  });
});
