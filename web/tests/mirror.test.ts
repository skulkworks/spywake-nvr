import { expect, it, vi } from 'vitest';
import snapshot from '../../crates/sw-api/fixtures/snapshot.json';
import event from '../../crates/sw-api/fixtures/event.json';
import reset from '../../crates/sw-api/fixtures/reset.json';
import { Mirror, MirrorData, resources, type MirrorState } from '../src/lib/sw/mirror';
import { ReconnectBackoff } from '../src/lib/sw/retry';

function mirror() {
  const data = new MirrorData();
  data.replace({ generation: snapshot.generation, after: snapshot.revision }, snapshot.items);
  return data;
}

it('commits a non-adjacent transaction and its cursor together', () => {
  const data = mirror();
  const previous = data.state;
  expect(data.apply(event)).toBe('applied');
  expect(data.state.cursor?.after).toBe(44);
  expect(resources(data.state, 'catalog')[0].resource.data.name).toBe('Side gate');
  expect(data.apply(event)).toBe('duplicate');
  expect(previous.cursor?.after).toBe(41);
});

it('keeps unknown kinds and applies ordered removal', () => {
  const data = mirror();
  const extra = { ...snapshot.items[0], resource: { kind: 'future', data: [true] } };
  const transaction = { ...event, changes: [{ op: 'upsert', entry: extra }] };
  expect(data.apply(transaction)).toBe('applied');
  expect(data.state.kinds.get('future')?.get(extra.id)).toEqual(extra);
  expect(data.apply({ ...transaction, previous: 44, revision: 45, changes: [{ op: 'remove', kind: 'future', id: extra.id }] })).toBe('applied');
  expect(data.state.kinds.has('future')).toBe(false);
});

it('passes on what one event upserted and removed again, for that event only', () => {
  const data = mirror();
  const final = { ...snapshot.items[0], id: '6d2b0c7e-0000-4000-8000-000000000001', resource: { kind: 'future', data: [1] } };
  const kept = { ...final, id: '6d2b0c7e-0000-4000-8000-000000000002' };
  expect(data.apply({ ...event, changes: [
    { op: 'upsert', entry: final }, { op: 'upsert', entry: kept }, { op: 'remove', kind: 'future', id: final.id },
  ] })).toBe('applied');
  expect(data.state.passed).toEqual([final]);
  expect([...data.state.kinds.get('future')!.keys()]).toEqual([kept.id]);
  // A removal of what an earlier event upserted passes nothing on, and the next event clears what was passed.
  expect(data.apply({ ...event, previous: 44, revision: 45, changes: [{ op: 'remove', kind: 'future', id: kept.id }] })).toBe('applied');
  expect(data.state.passed).toBeUndefined();
  expect(data.state.kinds.has('future')).toBe(false);
});

it.each([reset, { ...event, previous: 0 }, { ...event, generation: '00000000-0000-4000-8000-000000000000' },
  { ...event, changes: [{ op: 'upsert', entry: { ...snapshot.items[0], resource: { kind: 'health', data: {} } } }] },
])('discards the protected cut when reset or an invalid known transaction arrives', (incoming) => {
  const data = mirror();
  expect(data.apply(incoming)).toBe('reset');
  expect(data.state).toMatchObject({ cursor: null, resets: 1, discards: 1 });
  expect(data.state.kinds.size).toBe(0);
});

it('counts a reset that keeps its entries to resume from as no discard', () => {
  const data = mirror();
  data.reset('cursor_expired');
  expect(data.state).toMatchObject({ resets: 1, discards: 0 });
  data.reset('permissions_changed');
  expect(data.state).toMatchObject({ resets: 2, discards: 1 });
});

it.each(['cursor_expired', 'cursor_ahead', 'slow_reader'])('keeps the previous snapshot visible while recovering from %s', (reason) => {
  const data = mirror();
  const old = data.state.kinds;
  expect(data.apply({ type: 'reset', reason })).toBe('reset');
  expect(data.state.cursor).toBeNull();
  expect(data.state.kinds).toBe(old);
  data.replace({ generation: snapshot.generation, after: 44 }, []);
  expect(data.state.kinds.size).toBe(0);
});

it('retries a cursor reset with a snapshot, and a dropped socket from its cursor without signing out', async () => {
  vi.useFakeTimers();
  try {
    const sockets: { onmessage?: (event: MessageEvent) => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: true, value: snapshot })
        .mockResolvedValueOnce({ ok: true, value: { ...snapshot, items: [], revision: 45 } }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const signedOut = vi.fn();
    const mirror = new Mirror(client, publish, signedOut, () => 0.5);
    mirror.start();
    await Promise.resolve();
    sockets[0].onmessage?.({ data: JSON.stringify({ type: 'reset', reason: 'cursor_expired' }) } as MessageEvent);
    expect(sockets[0].close).toHaveBeenCalledWith(1000);
    expect(publish.mock.lastCall?.[0].kinds.size).toBeGreaterThan(0);
    await vi.advanceTimersByTimeAsync(250);
    expect(client.events.mock.calls).toHaveLength(2);
    expect(publish.mock.lastCall?.[0].kinds.size).toBe(0);
    // A dropped socket asks no /info of the mirror's own and signs nobody out: a lost sign-in is found by the
    // session's one outage check. The mirror tries again from its cursor.
    sockets[1].onclose?.();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(client.info).not.toHaveBeenCalled();
    expect(signedOut).not.toHaveBeenCalled();
    expect(client.events.mock.calls.length).toBeGreaterThan(2);
  } finally {
    vi.useRealTimers();
  }
});

it('closes its event socket with a normal closure code when stopped', async () => {
  const close = vi.fn();
  const client = {
    snapshot: vi.fn().mockResolvedValue({ ok: true, value: snapshot }),
    events: vi.fn(() => ({ close }) as unknown as WebSocket),
    info: vi.fn(),
  };
  const publish = vi.fn();
  const mirror = new Mirror(client, publish, vi.fn());
  mirror.start();
  await vi.waitFor(() => expect(client.events).toHaveBeenCalledOnce());
  mirror.stop();
  expect(close.mock.calls).toEqual([[1000]]);
  expect(publish.mock.lastCall?.[0]).toMatchObject({ cursor: null, phase: 'signed-out' });
});

it('says when it tries again while it waits, and Retry Now tries at once', async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    vi.setSystemTime(1_000_000);
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => ({ close: vi.fn() }) as unknown as WebSocket),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client, publish, vi.fn());
    mirror.retryNow();
    expect(client.snapshot).not.toHaveBeenCalled();
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    const waiting = publish.mock.lastCall?.[0];
    expect(waiting.phase).toBe('retrying');
    // "Can't reach the server": the first try again is 1 s away, exactly, so the banner can count it down.
    expect(waiting.retryAt).toBe(1_000_000 + 1_000);
    mirror.retryNow();
    await vi.advanceTimersByTimeAsync(0);
    expect(client.snapshot).toHaveBeenCalledTimes(2);
    expect(client.events).toHaveBeenCalledOnce();
    expect(publish.mock.lastCall?.[0]).toMatchObject({ phase: 'connecting', retryAt: undefined });
    // The timer it replaced does not connect a second time.
    await vi.advanceTimersByTimeAsync(1_000);
    expect(client.snapshot).toHaveBeenCalledTimes(2);
    mirror.stop();
  } finally {
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it('says the socket is down as soon as it closes, with when it tries again', async () => {
  const sockets: { onopen?: () => void; onclose?: () => void; close: () => void }[] = [];
  const client = {
    snapshot: vi.fn().mockResolvedValue({ ok: true, value: snapshot }),
    events: vi.fn(() => {
      const socket = { close: vi.fn() };
      sockets.push(socket);
      return socket as unknown as WebSocket;
    }),
    info: vi.fn(),
  };
  const publish = vi.fn();
  const mirror = new Mirror(client as never, publish, vi.fn());
  mirror.start();
  await vi.waitFor(() => expect(sockets).toHaveLength(1));
  sockets[0].onopen?.();
  expect(publish.mock.lastCall?.[0].phase).toBe('connected');
  sockets[0].onclose?.();
  expect(publish.mock.lastCall?.[0]).toMatchObject({ phase: 'retrying', lost: true });
  expect(publish.mock.lastCall?.[0].retryAt).toBeGreaterThan(0);
  expect(client.info).not.toHaveBeenCalled();
  mirror.stop();
});

it('Retry Now after the socket drops leaves one live event socket when the scheduled try comes due', async () => {
  vi.useFakeTimers();
  try {
    const sockets: { onopen?: () => void; onclose?: () => void; close: () => void; closed: boolean }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { closed: false, close: vi.fn(() => { socket.closed = true; }) };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.5);
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0].onopen?.();
    sockets[0].onclose?.();
    sockets[0].closed = true;
    mirror.retryNow();
    await vi.advanceTimersByTimeAsync(0);
    expect(sockets).toHaveLength(2);
    sockets[1].onopen?.();
    expect(publish.mock.lastCall?.[0].phase).toBe('connected');
    // The try the drop scheduled comes due: it opens nothing more.
    await vi.advanceTimersByTimeAsync(20_000);
    expect(sockets.filter((socket) => !socket.closed)).toHaveLength(1);
    expect(sockets).toHaveLength(2);
    expect(publish.mock.lastCall?.[0].phase).toBe('connected');
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('a server that stays out of reach is tried again after 1, 2, 4 and 8 s, then every 15 s', async () => {
  vi.useFakeTimers();
  // The middle of each wait's spread.
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    vi.setSystemTime(1_000_000);
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
      events: vi.fn(() => ({ close: vi.fn() }) as unknown as WebSocket),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client, publish, vi.fn());
    mirror.start();
    const waits: number[] = [];
    for (let attempt = 0; attempt < 7; attempt++) {
      await vi.advanceTimersByTimeAsync(0);
      const state = publish.mock.lastCall?.[0];
      expect(state.phase).toBe('retrying');
      waits.push(state.retryAt - Date.now());
      await vi.advanceTimersByTimeAsync(state.retryAt - Date.now());
    }
    expect(waits).toEqual([1_000, 2_000, 4_000, 8_000, 15_000, 15_000, 15_000]);
    mirror.stop();
  } finally {
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it('the schedule starts again once the socket has been connected for a while', async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    vi.setSystemTime(1_000_000);
    const sockets: { onopen?: () => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValueOnce({ ok: false, kind: 'api', status: 503, code: 'unavailable', error: { code: 'unavailable', message: 'busy' } })
        .mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn());
    mirror.start();
    await vi.advanceTimersByTimeAsync(1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(sockets).toHaveLength(1);
    sockets[0].onopen?.();
    await vi.advanceTimersByTimeAsync(6_000);
    sockets[0].onclose?.();
    await vi.advanceTimersByTimeAsync(0);
    const state = publish.mock.lastCall?.[0];
    expect(state.phase).toBe('retrying');
    expect(state.retryAt - Date.now()).toBe(1_000);
    mirror.stop();
  } finally {
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it('a reset from the server waits as a reset, not as a lost link', async () => {
  vi.useFakeTimers();
  try {
    const sockets: { onopen?: () => void; onmessage?: (event: MessageEvent) => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn());
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0].onopen?.();
    sockets[0].onmessage?.({ data: JSON.stringify({ type: 'reset', reason: 'cursor_expired' }) } as MessageEvent);
    expect(publish.mock.lastCall?.[0]).toMatchObject({ phase: 'retrying', lost: false });
    await vi.advanceTimersByTimeAsync(300);
    sockets[1].onopen?.();
    // A close is a lost link.
    sockets[1].onclose?.();
    expect(publish.mock.lastCall?.[0]).toMatchObject({ phase: 'retrying', lost: true });
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('a closed socket is tried again on the schedule at once, with no /info of the mirror’s own (the session’s one check decides)', async () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const sockets: { onopen?: () => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn(() => new Promise(() => {})),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.5);
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0].onopen?.();
    sockets[0].onclose?.();
    expect(publish.mock.lastCall?.[0]).toMatchObject({ phase: 'retrying', lost: true });
    expect(publish.mock.lastCall?.[0].retryAt - Date.now()).toBe(1_000);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(sockets).toHaveLength(2);
    expect(client.info).not.toHaveBeenCalled();
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('each wait is spread by up to a fifth either way, so tabs that lose the server together do not retry together', () => {
  const at = (random: number) => {
    const schedule = new ReconnectBackoff(() => random);
    return [0, 1, 2, 3, 4, 5].map(() => schedule.delay());
  };
  expect(at(0)).toEqual([800, 1_600, 3_200, 6_400, 12_000, 12_000]);
  expect(at(0.5)).toEqual([1_000, 2_000, 4_000, 8_000, 15_000, 15_000]);
  expect(at(1)).toEqual([1_200, 2_400, 4_800, 9_600, 18_000, 18_000]);
});

it('the countdown is to the moment the try is made, spread or not', async () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
      events: vi.fn(),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.9);
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    const retryAt = publish.mock.lastCall?.[0].retryAt;
    expect(retryAt - Date.now()).toBe(1_160);
    await vi.advanceTimersByTimeAsync(retryAt - Date.now() - 1);
    expect(client.snapshot).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(client.snapshot).toHaveBeenCalledTimes(2);
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('one event and a close does not start the schedule again; only 5 s open does', async () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const sockets: { onopen?: () => void; onmessage?: (event: MessageEvent) => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.5);
    mirror.start();
    await vi.advanceTimersByTimeAsync(1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(sockets).toHaveLength(1);
    sockets[0].onopen?.();
    sockets[0].onmessage?.({ data: JSON.stringify(event) } as MessageEvent);
    expect(publish.mock.lastCall?.[0].phase).toBe('connected');
    sockets[0].onclose?.();
    await vi.advanceTimersByTimeAsync(0);
    const state = publish.mock.lastCall?.[0];
    expect(state.phase).toBe('retrying');
    expect(state.retryAt - Date.now()).toBe(4_000);
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it.each([[4_999, 4_000], [5_000, 1_000]])('open %i ms, then closed: the next wait is %i ms (the schedule starts again from 5 s open)', async (open, wait) => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const sockets: { onopen?: () => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValueOnce({ ok: false, kind: 'network', message: 'down' })
        .mockResolvedValue({ ok: true, value: snapshot }),
      events: vi.fn(() => {
        const socket = { close: vi.fn() };
        sockets.push(socket);
        return socket as unknown as WebSocket;
      }),
      info: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.5);
    mirror.start();
    // Two failures: the next wait would be 4 s.
    await vi.advanceTimersByTimeAsync(1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    sockets[0].onopen?.();
    await vi.advanceTimersByTimeAsync(open);
    sockets[0].onclose?.();
    await vi.advanceTimersByTimeAsync(0);
    const state = publish.mock.lastCall?.[0];
    expect(state.phase).toBe('retrying');
    expect(state.retryAt - Date.now()).toBe(wait);
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('a new sign-in (a stop, then a start) gets a fresh schedule', async () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const client = {
      snapshot: vi.fn().mockResolvedValue({ ok: false, kind: 'network', message: 'down' }),
      events: vi.fn(),
      info: vi.fn(),
    };
    const publish = vi.fn();
    const mirror = new Mirror(client as never, publish, vi.fn(), () => 0.5);
    mirror.start();
    await vi.advanceTimersByTimeAsync(1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(publish.mock.lastCall?.[0].retryAt - Date.now()).toBe(4_000);
    mirror.stop();
    mirror.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(publish.mock.lastCall?.[0].retryAt - Date.now()).toBe(1_000);
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('shows how things are now after a night asleep, not each car of the night in turn (seen on an iPhone, 28 December 2026)', async () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1_000_000);
    const car = { ...snapshot.items[0], id: '6d2b0c7e-0000-4000-8000-000000000001', resource: { kind: 'future', data: [1] } };
    const here = { ...car, id: '6d2b0c7e-0000-4000-8000-000000000002' };
    const night = [
      { ...event, previous: 41, revision: 42, changes: [{ op: 'upsert', entry: car }] },
      { ...event, previous: 42, revision: 43, changes: [{ op: 'remove', kind: 'future', id: car.id }] },
      { ...event, previous: 43, revision: 44, changes: [{ op: 'upsert', entry: here }] },
    ];
    const sockets: { onmessage?: (event: MessageEvent) => void; onopen?: () => void; onclose?: () => void; close: () => void }[] = [];
    const client = {
      snapshot: vi.fn().mockResolvedValueOnce({ ok: true, value: snapshot })
        .mockResolvedValue({ ok: true, value: { ...snapshot, revision: 44, items: [...snapshot.items, here] } }),
      // The server sends what followed the cursor it is given.
      events: vi.fn((cursor: { after: number; generation: string }) => {
        const socket: (typeof sockets)[number] = { close: vi.fn() };
        sockets.push(socket);
        setTimeout(() => {
          socket.onopen?.();
          for (const message of night) if (message.generation === cursor.generation && message.previous >= cursor.after && sockets.length > 1) socket.onmessage?.({ data: JSON.stringify(message) } as MessageEvent);
        }, 1);
        return socket as unknown as WebSocket;
      }),
    };
    const states: MirrorState[] = [];
    const mirror = new Mirror(client as never, (state) => states.push(state), vi.fn(), () => 0.5);
    mirror.start();
    await vi.advanceTimersByTimeAsync(10);
    // The laptop sleeps, and finds its socket closed as it wakes.
    vi.setSystemTime(1_000_000 + 8 * 3_600_000);
    const asleep = states.length;
    sockets[0].onclose?.();
    await vi.advanceTimersByTimeAsync(1_100);
    const seen = states.slice(asleep).map((state) => [...state.kinds.get('future')?.keys() ?? []]);
    expect(seen.flat()).not.toContain(car.id);
    expect(seen.at(-1)).toEqual([here.id]);
    // It counts as a reset, so events, grants and coverage are read again, and the entries stay meanwhile.
    expect(states.slice(asleep).some((state) => state.cursor === null)).toBe(true);
    expect(states.at(-1)).toMatchObject({ resets: 1, discards: 0 });

    // A connection lost for a moment goes on where it was, also after the 46 s without an event that a quiet night has.
    await vi.advanceTimersByTimeAsync(46_000);
    sockets[1].onclose?.();
    await vi.advanceTimersByTimeAsync(1_100);
    expect(client.events.mock.lastCall?.[0]).toMatchObject({ after: 44 });
    expect(client.snapshot).toHaveBeenCalledTimes(2);

    // The permissions changed during the next night: what was held counts as thrown away, with no empty state between.
    const generation = '00000000-0000-4000-8000-000000000009';
    client.snapshot.mockResolvedValue({ ok: true, value: { ...snapshot, generation, revision: 3 } });
    await vi.advanceTimersByTimeAsync(5_000);
    vi.setSystemTime(Date.now() + 8 * 3_600_000);
    const second = states.length;
    sockets.at(-1)?.onclose?.();
    await vi.advanceTimersByTimeAsync(1_100);
    expect(states.at(-1)).toMatchObject({ cursor: { generation, after: 3 }, resets: 3, discards: 1 });
    expect(states.slice(second).every((state) => state.kinds.size > 0)).toBe(true);
    mirror.stop();
  } finally {
    vi.useRealTimers();
  }
});
