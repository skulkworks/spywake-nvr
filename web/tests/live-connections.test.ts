import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Lane, MediaConnection, MediaReply, Subscriptions } from '../src/lib/sw/api';
import type { Control } from '../src/lib/sw/control';
import { CONNECTIONS_KEY, LiveSpread, setConnections } from '../src/lib/sw/live-spread';
import { MediaSession } from '../src/lib/sw/media';
import type { WireRecord } from '../src/lib/sw/wire';

// One lost packet held up all nine cameras on the one connection for seconds (2026-12-29). The apps' rule and tests:
// LiveConnections.swift and LiveConnectionsTests.swift.
const nine = ['1', '2', '3', '4', '5', '6', '7', '8', '9'];
const each = (cameras: string[], bits: number): [string, number][] => cameras.map((camera) => [camera, bits]);
const spread = (set?: number, several = true) => Object.assign(new LiveSpread(set), { several });
/** How many cameras each connection has. */
function counts({ places }: LiveSpread) {
  const result: Record<number, number> = {};
  for (const number of places.values()) result[number] = (result[number] ?? 0) + 1;
  return result;
}

describe('the spread of cameras over connections', () => {
  it('is one connection for each 3 Mb/s, at most three, by bytes with the largest first', () => {
    const grid = spread();
    grid.place(new Map(each(nine, 1_100_000)));
    expect(counts(grid)).toEqual({ 1: 3, 2: 3, 3: 3 });
    const uneven = spread();
    uneven.place(new Map([...each(nine.slice(0, 6), 300_000), ['large', 3_000_000]]));
    expect(uneven.places.get('large')).toBe(1);
    expect(counts(uneven)).toEqual({ 1: 1, 2: 6 });
    const few = spread();
    few.place(new Map(each(nine.slice(0, 6), 300_000)));
    expect(counts(few)).toEqual({ 1: 6 });
    const alone = spread();
    alone.place(new Map([['open', 8_000_000]]));
    expect(counts(alone)).toEqual({ 1: 1 });
  });

  // A second model's review, 2026-12-29: cameras looked at one after another all kept their place on the first.
  it('forgets a camera nothing shows any more', () => {
    const made = spread();
    for (const camera of nine) {
      made.keep(new Set([camera]));
      made.place(new Map([[camera, 1_100_000]]));
    }
    expect(counts(made)).toEqual({ 1: 1 });
    made.keep(new Set(nine));
    made.place(new Map(each(nine, 1_100_000)));
    expect(counts(made)).toEqual({ 1: 3, 2: 3, 3: 3 });
  });

  // A grid that opened with its small streams stayed on one connection when main was tried again (review, 2026-12-30).
  it('is made anew for a grid that goes back to its main streams, and left alone where that gains little', () => {
    const grid = spread(), main = new Map(each(nine, 1_200_000)), small = new Map(each(nine, 300_000));
    grid.place(small);
    expect(counts(grid)).toEqual({ 1: 9 });
    grid.respread(main);
    expect(counts(grid)).toEqual({ 1: 3, 2: 3, 3: 3 });
    const places = [...grid.places];
    grid.respread(small);
    grid.respread(main);
    expect([...grid.places].sort()).toEqual(places.sort());
    // On two of three, while some of them still have both their streams.
    const two = spread();
    nine.forEach((camera, index) => two.places.set(camera, index < 5 ? 1 : 2));
    two.respread(new Map([...each(nine.slice(0, 5), 1_280_000), ...each(nine.slice(5), 1_790_000)]));
    expect(Object.keys(counts(two))).toEqual(['1', '2', '3']);
  });

  it('takes an open connection before it opens one, and never more than there are cameras', () => {
    const large = spread();
    large.place(new Map([['large', 8_000_000]]), new Set(), new Set([2]));
    expect([...large.places]).toEqual([['large', 2]]);
    const two = spread();
    two.place(new Map(each(['a', 'b'], 8_000_000)), new Set(), new Set([2, 3]));
    expect([...two.places.values()]).toEqual([2, 3]);
  });

  it('follows the number set on this device, and never opens a second one on an older server', () => {
    const set = (value: string | null) => setConnections(() => ({ getItem: (key) => key === CONNECTIONS_KEY ? value : null }));
    expect(['1', '3', '4', '0', '5', '1.5', 'x', '', null].map(set)).toEqual([1, 3, 4, ...Array(6).fill(undefined)]);
    expect(setConnections(() => { throw new Error('No storage'); })).toBeUndefined();
    const counted = (set: number, several = true) => {
      const made = spread(set, several);
      made.place(new Map(each(nine, 100_000)));
      return counts(made);
    };
    expect(counted(1)).toEqual({ 1: 9 });
    expect(counted(3)).toEqual({ 1: 3, 2: 3, 3: 3 });
    expect(counted(3, false)).toEqual({ 1: 9 });
  });
});

type Socket = { number: number; closed: boolean; asked: string[][]; answer(): void; refuse(): void; fail(): void; play(from: number, to: number): void };

const KEY_EVERY = 8;
/** Picture `at` of a camera's stream as the server sends it, or the start of an epoch (`at` null). */
function record(lane: number, at: number | null, sequence: number, reset: boolean) {
  const config = reset ? 1 : 0, view = new DataView(new ArrayBuffer(at === null ? 20 : 71 + config));
  view.setUint32(0, view.byteLength - 4);
  view.setUint8(5, at === null ? 1 : 2);
  view.setUint16(6, lane);
  view.setUint32(8, 1);
  if (at === null) return view.buffer;
  view.setBigUint64(12, BigInt(sequence));
  for (const offset of [20, 28, 36]) view.setBigInt64(offset, BigInt(at));
  view.setUint8(60, (at % KEY_EVERY === 0 ? 1 : 0) | (reset ? 2 : 0) | 8);
  view.setUint8(61, 1);
  view.setUint16(62, 16);
  view.setUint16(64, 16);
  view.setUint32(66, config);
  return view.buffer;
}

function fixture(status = 200) {
  const sockets: Socket[] = [];
  const upgrades: MediaConnection[] = [];
  const media = (connection: MediaConnection, initial: Subscriptions) => {
    upgrades.push(connection);
    const names = (lanes: Lane[]) => lanes.map((item) => item.camera_id + (item.stream === 'sub' ? ' sub' : '') + (item.sound ? ' heard' : ''));
    let request: number | undefined = initial.request, wanted = initial.lanes;
    /** The lanes it sends, with the next picture of each and its number. */
    const lanes = new Map<number, { at: number; sequence: number }>();
    const raw = {
      readyState: 1,
      onopen: null as (() => void) | null, onmessage: null as ((event: { data: string | ArrayBuffer }) => void) | null, onclose: null as ((event: { code: number }) => void) | null,
      send: (text: string) => {
        const command = JSON.parse(text) as { type: string; id: number; client_us: number; request: number; lanes: Lane[] };
        const { id, client_us } = command;
        if (command.type === 'clock') queueMicrotask(() => raw.onmessage?.({ data: JSON.stringify({ type: 'clock', id, client_us, server_rx_us: client_us, server_tx_us: client_us }) }));
        if (command.type !== 'subscribe') return;
        request = command.request;
        wanted = command.lanes;
        socket.asked.push(names(command.lanes));
      },
      close: () => { socket.closed = true; },
    };
    const end = (code: number) => { socket.closed = true; raw.readyState = 3; raw.onclose?.({ code }); };
    let opened = false;
    const socket: Socket = {
      number: connection.connection ?? 1, closed: false, asked: initial.lanes.length ? [names(initial.lanes)] : [],
      answer: () => {
        if (request === undefined || socket.closed) return;
        if (!opened) raw.onopen?.();
        opened = true;
        const reply: MediaReply = { type: 'accepted', request };
        request = undefined;
        for (const number of lanes.keys()) if (!wanted.some(({ lane }) => lane === number)) lanes.delete(number);
        for (const { lane } of wanted) if (!lanes.has(lane)) lanes.set(lane, { at: -1, sequence: 40 * socket.number });
        raw.onmessage?.({ data: JSON.stringify(reply) });
      },
      // A lane begins with the newest key picture.
      play: (from, to) => {
        for (const [number, next] of lanes) {
          const reset = next.at < 0;
          if (reset) {
            next.at = from - from % KEY_EVERY;
            raw.onmessage?.({ data: record(number, null, 0, false) });
          }
          for (; next.at < to && !socket.closed; next.at++) raw.onmessage?.({ data: record(number, next.at, next.sequence++, reset && next.at === from - from % KEY_EVERY) });
        }
      },
      refuse: () => end(4429), fail: () => end(1006),
    };
    sockets.push(socket);
    return raw as unknown as WebSocket;
  };
  const session = new MediaSession({
    media, info: async () => status === 200 ? { ok: true } : { ok: false, kind: 'api', status },
    session: async () => ({ ok: true, value: { principal_id: 'p1' } }),
  } as unknown as Control);
  const views = new Map<string, { view: ReturnType<MediaSession['open']>; disconnected: ReturnType<typeof vi.fn>; records: WireRecord[] }>();
  const lane = (camera_id: string, stream: Lane['stream'] = 'main'): Lane =>
    ({ lane: 1, camera_id, stream, codecs: ['avc'], source: { kind: 'live' }, tracks: false });
  const open = (cameras: string[], several = true) => {
    for (const camera of cameras) {
      const disconnected = vi.fn(), records: WireRecord[] = [];
      views.set(camera, { disconnected, records, view: session.open('live', [lane(camera)], { reply: vi.fn(), record: (record) => records.push(record), disconnected, expected: () => 1_100_000 }, several) });
    }
  };
  let playing = 3;
  /** The page and the server go on for `rounds` of 20 ms, each with a picture of every camera. */
  const settle = async (rounds = 5) => {
    for (let round = 0; round < rounds; round++) {
      await vi.advanceTimersByTimeAsync(20);
      for (const socket of sockets) socket.answer();
      playing++;
      // The first connection runs late, as one that carries everything does.
      for (const socket of sockets) if (!socket.closed) socket.play(playing, playing + (socket.number === 1 ? 0 : 2));
    }
  };
  /** Until every camera is on its own connection. */
  const spreadOut = () => settle(400);
  const places = () => Object.fromEntries([...views].map(([camera, { view }]) => [camera, view.connection]));
  const live = () => sockets.filter((socket) => !socket.closed);
  const close = (atOnce = false) => { for (const { view } of views.values()) view.close(atOnce); views.clear(); };
  return { sockets, upgrades, session, views, lane, open, settle, spreadOut, places, live, close };
}

describe('the live connections of a tab', () => {
  let notices: unknown[];
  beforeEach(() => {
    vi.useFakeTimers();
    notices = [];
    vi.stubGlobal('WebSocket', { OPEN: 1 });
    vi.stubGlobal('BroadcastChannel', class { postMessage(notice: unknown) { notices.push(notice); } });
  });
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

  async function grid() {
    const f = fixture();
    f.open(nine);
    await f.spreadOut();
    return f;
  }
  const three = (places: Record<string, number | null>) => [1, 2, 3].map((number) => Object.values(places).filter((place) => place === number).length);

  // Browsers open one socket at a time to a server: over 140 ms the last camera of nine came 0.8 s later (2026-12-29).
  it('begin with one, which every camera starts on, and become three under one instance once the pictures have had time to come', async () => {
    const f = fixture();
    f.open(nine);
    await f.settle();
    expect(f.places()).toEqual(Object.fromEntries(nine.map((camera) => [camera, 1])));
    expect(f.sockets.map(({ asked }) => asked)).toEqual([[nine]]);
    await f.spreadOut();
    expect(three(f.places())).toEqual([3, 3, 3]);
    expect(f.upgrades).toEqual([undefined, 2, 3].map((connection) => ({ instance: f.session.instance, purpose: 'live', ...(connection && { connection }) })));
    // Each camera is on one of them only.
    expect(f.sockets.flatMap(({ asked }) => asked.at(-1)!).sort()).toEqual(nine);
    const alone = fixture();
    alone.open(['1']);
    await alone.spreadOut();
    expect(alone.sockets.map(({ asked }) => asked)).toEqual([[['1']]]);
  });

  it('take over a playing camera unseen: every picture once and in order, in one epoch, with no start in between', async () => {
    const { views } = await grid();
    for (const [camera, { records }] of views) {
      const pictures = records.flatMap(({ payload }) => payload.kind === 'picture' ? [payload] : []);
      expect(pictures.length, camera).toBeGreaterThan(300);
      pictures.forEach(({ ptsUs, sequence, reset }, index) => {
        expect([ptsUs, sequence, reset], camera).toEqual([pictures[0].ptsUs + index, pictures[0].sequence + index, index === 0]);
      });
      expect(new Set(records.map(({ epoch }) => epoch)).size, camera).toBe(1);
      expect(records.filter(({ payload }) => payload.kind === 'timing'), camera).toHaveLength(1);
    }
  });

  it('are three again for a grid that opened with its small streams and goes back to main', async () => {
    const f = fixture();
    const bits = ({ stream }: Lane) => stream === 'main' ? 1_100_000 : 300_000;
    for (const camera of nine) {
      const disconnected = vi.fn(), records: WireRecord[] = [];
      f.views.set(camera, { disconnected, records, view: f.session.open('live', [f.lane(camera, 'sub')], { reply: vi.fn(), record: (record) => records.push(record), disconnected, expected: bits }, true) });
    }
    await f.spreadOut();
    expect(three(f.places())).toEqual([9, 0, 0]);
    expect(f.session.live.isSpread).toBe(true);
    for (const { view } of f.views.values()) view.subscribe([{ ...f.lane('', 'main'), camera_id: view.camera!, lane: 2 }]);
    expect(f.session.live.isSpread).toBe(false);
    f.session.live.respread();
    await f.spreadOut();
    expect(three(f.places())).toEqual([3, 3, 3]);
    expect(f.session.live.isSpread).toBe(true);
    f.close();
  });

  it('leave a camera where it is through a change of stream and scrolling, and stay open for its page and the grid after it', async () => {
    const { sockets, views, lane, open, settle, spreadOut, places, close } = await grid();
    const before = places();
    const asked = sockets.map((socket) => socket.asked.length), of = before['1']! - 1;
    for (const lanes of [[lane('1', 'sub')], [], [lane('1')]]) {
      views.get('1')!.view.subscribe(lanes);
      await spreadOut();
    }
    expect(places()).toEqual(before);
    expect(sockets.map((socket, index) => socket.asked.length - asked[index])).toEqual([0, 1, 2].map((index) => index === of ? 3 : 0));
    // Several looked at one after another, then all again: spread at once, on the connections that are open.
    for (const camera of ['5', '1', 'new']) {
      close();
      open([camera]);
      await settle();
    }
    close();
    open(nine);
    await settle();
    expect(three(places())).toEqual([3, 3, 3]);
    expect(sockets).toHaveLength(3);
  });

  it('fail one at a time: the others play on, and its cameras go on there until it is open again', async () => {
    const { sockets, session, views, open, settle, spreadOut, places, live } = await grid();
    const before = places(), lost = nine.filter((camera) => before[camera] === 2), kept = nine.filter((camera) => before[camera] !== 2);
    const stayed = () => { for (const camera of kept) expect(places()[camera], camera).toBe(before[camera]); };
    await spreadOut();
    sockets[1].fail();
    await settle();
    expect([...views].filter(([, { disconnected }]) => disconnected.mock.calls.length).map(([camera]) => camera)).toEqual(lost);
    expect(session.linkOpen()).toBe(true);
    expect(notices).toEqual([]);
    // Each view opens again after its own wait, as the live engine does.
    for (const camera of lost) { open([camera]); await settle(); }
    expect(Object.values(places())).not.toContain(2);
    await spreadOut();
    expect(places()).toEqual(before);
    expect(live().map(({ number }) => number)).toEqual([1, 3, 2]);

    // It fails again before it has played for long: its cameras stay on the others, and it is left alone.
    sockets[3].fail();
    await settle();
    open(lost);
    await spreadOut();
    expect(live().map(({ number }) => number)).toEqual([1, 3]);
    stayed();
    expect(three(places()).sort()).toEqual([0, 4, 5]);
  });

  it('leave a camera alone that closes or changes while it goes over', async () => {
    const f = fixture();
    f.open(nine);
    while (f.sockets.length < 2) await f.settle(1);
    const second = f.sockets[1], { play } = second;
    // Its pictures are a while on the way, so the first camera to go over is caught at it.
    second.play = () => {};
    while (!second.asked.length) await f.settle(1);
    const [camera] = second.asked[0];
    const { view, records } = f.views.get(camera)!;
    expect(view.connection).toBe(1);
    view.subscribe([f.lane(camera, 'sub')]);
    second.play = play;
    const change = records.length;
    await f.settle();
    expect(records.length).toBeGreaterThan(change);
    await f.spreadOut();
    expect(three(f.places())).toEqual([3, 3, 3]);
    expect(f.sockets.flatMap(({ asked }) => asked.at(-1)!).sort()).toEqual(nine.map((each) => each === camera ? `${each} sub` : each));
  });

  it('are one on an older server, whose upgrade names no connection', async () => {
    const f = fixture();
    f.open(nine, false);
    await f.settle();
    expect(f.upgrades).toEqual([{ instance: f.session.instance, purpose: 'live' }]);
    expect(f.sockets[0].asked).toEqual([nine]);
  });

  it('all close in a hidden tab, and only then is the window’s slot said to be free; sign-out closes all too', async () => {
    const hidden = await grid();
    const last = hidden.views.get('9')!.view;
    hidden.views.delete('9');
    hidden.close(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(hidden.live().map(({ number }) => number)).toEqual([last.connection]);
    expect(notices).toEqual([]);
    last.close(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(hidden.live()).toEqual([]);
    expect(notices).toEqual([{ type: 'freed', principal: 'p1' }]);

    const ended = fixture(401);
    ended.open(nine);
    await ended.spreadOut();
    expect(ended.live()).toHaveLength(3);
    // One more is still waiting for its connection.
    ended.open(['late']);
    await ended.session.checkSession();
    expect(ended.live()).toEqual([]);
    for (const { disconnected } of ended.views.values()) expect(disconnected.mock.calls).toEqual([['Session ended.']]);
  });

  it('ask for the window’s slot once, though many cameras wait for it, and become three when it has one', async () => {
    const f = fixture();
    f.open(nine);
    await vi.advanceTimersByTimeAsync(100);
    f.sockets[0].refuse();
    await vi.advanceTimersByTimeAsync(11_000);
    expect([f.session.waitingForSlot, f.sockets.length]).toEqual([true, 1]);
    await vi.advanceTimersByTimeAsync(7_000);
    expect(f.sockets).toHaveLength(2);
    await f.spreadOut();
    expect(f.session.waitingForSlot).toBe(false);
    expect(f.live().map(({ number }) => number)).toEqual([1, 2, 3]);
    expect(notices).toEqual([]);
  });

  it('send the sound of one camera at a time, whichever they are on', async () => {
    const { sockets, views, places, settle } = await grid();
    const other = nine.find((camera) => places()[camera] !== places()['1'])!;
    for (const camera of ['1', other]) {
      views.get(camera)!.view.listen(1);
      await settle();
      expect(sockets.flatMap(({ asked }) => asked.at(-1)!).filter((name) => name.endsWith('heard'))).toEqual([`${camera} heard`]);
    }
  });
});
