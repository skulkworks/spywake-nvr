import { afterEach, expect, it, vi } from 'vitest';
import info from '../../crates/sw-api/fixtures/info.json';
import type { Control } from '../src/lib/sw/control';
import { HIT_WAIT_MS, LiveClient, type LiveChange, type LivePhase, type LiveStats } from '../src/lib/sw/live';
import { resetPageMedia } from '../src/lib/sw/media-proxy';

afterEach(() => { resetPageMedia(); vi.unstubAllGlobals(); });

/** A page with a stand-in media worker; `reply` delivers a message from it as the worker would. */
function page() {
  const origin = 'https://127.0.0.1';
  const workers: { onmessage?: (event: MessageEvent) => void; posted: { type: string; id?: number }[] }[] = [];
  vi.stubGlobal('Worker', class {
    posted: { type: string; id?: number }[] = [];
    onmessage?: (event: MessageEvent) => void;
    constructor() { workers.push(this); }
    postMessage(message: { type: string; id?: number }) { this.posted.push(message); }
    terminate() {}
  });
  vi.stubGlobal('window', Object.assign(new EventTarget(), { devicePixelRatio: 1, matchMedia: () => new EventTarget() }));
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const canvas = () => ({
    getBoundingClientRect: () => ({ width: 320, height: 180 }), transferControlToOffscreen: () => ({ width: 0, height: 0 }),
  }) as unknown as HTMLCanvasElement;
  const open = (targets: number) => {
    const client = new LiveClient({ origin } as Control, info, Array.from({ length: targets }, (_, index) => ({ cameraId: `cam-${index}`, canvas: canvas() })));
    const id = workers[0].posted.findLast((message) => message.type === 'live')!.id!;
    const reply = (firsts: (number | null)[]) => workers[0].onmessage?.({
      data: { type: 'views', reports: [{ type: 'live', id, stats: firsts.map((firstMs) => ({ firstMs }) as LiveStats) }] },
    } as MessageEvent);
    return { client, reply };
  };
  return { open, workers };
}

it('tells each target’s first picture once, as the worker first reports it drawn', () => {
  const { client, reply } = page().open(2);
  const changes: LiveChange[] = [];
  client.onChange((change) => changes.push(change));
  reply([null, null]);
  expect(changes).toEqual([]);
  reply([null, 80]);
  expect(changes).toEqual([{ kind: 'first-picture', index: 1 }]);
  reply([null, 80]);
  reply([120, 80]);
  reply([120, 80]);
  expect(changes).toEqual([{ kind: 'first-picture', index: 1 }, { kind: 'first-picture', index: 0 }]);
  expect(client.stats().map((stats) => stats.firstMs)).toEqual([120, 80]);
  client.close();
});

it('is given its last picture after it closes, once, and none when the worker is stopped first', () => {
  const { open, workers } = page();
  const { client } = open(1);
  const last = vi.fn();
  client.close(last);
  const { id, ...closing } = workers[0].posted.at(-1)!;
  expect(closing).toEqual({ type: 'close', last: true });
  const answer = { data: { type: 'last-picture', id, picture: { atMs: 5 } } } as MessageEvent;
  workers[0].onmessage?.(answer);
  workers[0].onmessage?.(answer);
  expect(last.mock.calls).toEqual([[{ atMs: 5 }]]);
  const late = vi.fn();
  open(1).client.close(late);
  const next = workers[0].posted.at(-1)!.id;
  resetPageMedia();
  workers[0].onmessage?.({ data: { type: 'last-picture', id: next, picture: { atMs: 6 } } } as MessageEvent);
  expect(late).not.toHaveBeenCalled();
});

it('takes the reports of every view from one message, each to its own view', () => {
  const { open, workers } = page();
  const views = [open(1), open(1), open(1)].map(({ client }) => client);
  const ids = workers[0].posted.filter((message) => message.type === 'live').map(({ id }) => id!);
  views[1].close();
  workers[0].onmessage?.({ data: { type: 'views', reports: ids.map((id, index) => ({ type: 'live', id, stats: [{ firstMs: index } as LiveStats] })) } } as MessageEvent);
  expect(views.map((view) => view.stats().map(({ firstMs }) => firstMs))).toEqual([[0], [], [2]]);
  for (const view of views) view.close();
});

it('tells a listener added after a first picture about it at once, and nothing after it stops or the view closes', () => {
  const { client, reply } = page().open(1);
  reply([40]);
  const late: LiveChange[] = [];
  const stop = client.onChange((change) => late.push(change));
  expect(late).toEqual([{ kind: 'first-picture', index: 0 }]);
  stop();
  const other: LiveChange[] = [];
  client.onChange((change) => other.push(change));
  client.close();
  reply([40]);
  expect(late).toHaveLength(1);
  expect(other).toEqual([{ kind: 'first-picture', index: 0 }]);
});

it('tells when neither of a target’s streams can be played, once per change, before any picture, and to a listener added later', () => {
  const media = page();
  const { client } = media.open(1);
  const id = media.workers[0].posted.findLast((message) => message.type === 'live')!.id!;
  const streams = [
    { stream: 'main', codec: 'hevc', width: 3840, height: 2160, cause: 'browser' },
    { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'decoder' },
  ] as const;
  const send = (note: LiveStats['note']) => media.workers[0].onmessage?.({
    data: { type: 'views', reports: [{ type: 'live', id, stats: [{ firstMs: null, note } as LiveStats] }] },
  } as MessageEvent);
  const changes: LiveChange[] = [];
  client.onChange((change) => changes.push(change));
  send(null);
  send({ kind: 'unplayable', streams });
  send({ kind: 'unplayable', streams: [...streams] });
  expect(changes).toEqual([{ kind: 'unplayable', index: 0, streams }]);
  const late: LiveChange[] = [];
  client.onChange((change) => late.push(change));
  expect(late).toEqual([{ kind: 'unplayable', index: 0, streams }]);
  send(null);
  expect(changes).toEqual([{ kind: 'unplayable', index: 0, streams }, { kind: 'unplayable', index: 0, streams: null }]);
  client.close();
});

it('asks the worker to start a target’s view over, as often as asked, and nothing once the view is closed', () => {
  const media = page();
  const { client } = media.open(2);
  const posted = media.workers[0].posted;
  const id = posted.findLast((message) => message.type === 'live')!.id;
  const from = posted.length;
  client.retry(1);
  client.retry(1);
  expect(posted.slice(from)).toEqual([{ type: 'retry', id, index: 1 }, { type: 'retry', id, index: 1 }]);
  client.close();
  const closed = posted.length;
  client.retry(1);
  expect(posted.length).toBe(closed);
});

it('exports the phase a view\'s stats give beside the stats, for a screen to import from one place', () => {
  // Held by the type check: every phase is a LivePhase, and LiveStats['phase'] is one.
  const phases: LivePhase[] = ['starting', 'live', 'waiting', 'stopped', 'paused'];
  const phase: LiveStats['phase'] = phases[1];
  expect(phases).toContain(phase);
});

it('tells a press the worker answered from one it never answered: a timeout or a closed view is unanswered, not a miss', async () => {
  vi.useFakeTimers();
  try {
    const { open, workers } = page();
    const { client } = open(1);
    const posted = () => workers[0].posted.filter((message) => message.type === 'hit') as unknown as { id: number; request: number; at: number | null; against: unknown }[];
    const answer = (value: unknown) => {
      const last = posted().at(-1)!;
      workers[0].onmessage?.({ data: { type: 'hit', id: last.id, request: last.request, value } } as MessageEvent);
    };
    // Answered: the worker's word, a miss or a box, and the release's time goes with the question.
    const missed = client.hit(0, 0.5, 0.5, false, 1_234);
    expect(posted().at(-1)!.at).toBe(1_234);
    expect(posted().at(-1)!.against).toEqual({ width: 320, height: 180, view: null });
    answer({ kind: 'miss' });
    expect(await missed).toEqual({ kind: 'miss' });
    const boxed = client.hit(0, 0.5, 0.5, false, 1_240);
    answer({ kind: 'box', hit: { identity: 'a', trackId: 'a', ptsUs: 9 } });
    expect(await boxed).toEqual({ kind: 'box', hit: { identity: 'a', trackId: 'a', ptsUs: 9 } });
    // No answer within HIT_WAIT_MS: unanswered.
    const slow = client.hit(0, 0.5, 0.5, false, 1_250);
    vi.advanceTimersByTime(HIT_WAIT_MS);
    expect(await slow).toEqual({ kind: 'unanswered' });
    // The view closes with a press out, or a press comes after: unanswered.
    const closing = client.hit(0, 0.5, 0.5, false, 1_260);
    client.close();
    expect(await closing).toEqual({ kind: 'unanswered' });
    expect(await client.hit(0, 0.5, 0.5, false, 1_270)).toEqual({ kind: 'unanswered' });
  } finally {
    vi.useRealTimers();
  }
});

it('watches no canvas’s size for a grid tile, which says its own', () => {
  const media = page();
  const observers = vi.fn();
  vi.stubGlobal('ResizeObserver', class { constructor() { observers(); } observe() {} disconnect() {} });
  media.open(1).client.close();
  expect(observers).toHaveBeenCalledOnce();
  const size = { width: 320, height: 180 };
  const listening = vi.spyOn(window, 'addEventListener');
  const canvas = { transferControlToOffscreen: () => ({ width: 0, height: 0 }) } as unknown as HTMLCanvasElement;
  const tile = new LiveClient({ origin: 'https://127.0.0.1' } as Control, info, [{ cameraId: 'cam', canvas, tile: true, place: { size, view: null, picture: size } }]);
  expect(observers).toHaveBeenCalledOnce();
  expect(listening.mock.calls.filter(([type]) => type === 'resize')).toEqual([]);
  tile.close();
});
