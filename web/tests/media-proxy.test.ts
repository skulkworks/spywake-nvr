import { afterEach, expect, it, vi } from 'vitest';
import info from '../../crates/sw-api/fixtures/info.json';
import { ArchiveClient } from '../src/lib/sw/archive';
import type { Control } from '../src/lib/sw/control';
import { HIT_WAIT_MS, LiveClient } from '../src/lib/sw/live';
import { displayedSize, mediaCensus, mediaLinkOpen, observeDisplayedSize, pageMedia, resetPageMedia, watchMediaLink } from '../src/lib/sw/media-proxy';

afterEach(() => vi.unstubAllGlobals());

it('updates device pixels on a DPR-only change and rearms the media query', () => {
  const queries: EventTarget[] = [];
  const win = Object.assign(new EventTarget(), {
    devicePixelRatio: 1,
    matchMedia: vi.fn(() => {
      const query = new EventTarget();
      queries.push(query);
      return query;
    }),
  });
  vi.stubGlobal('window', win);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const canvas = { getBoundingClientRect: () => ({ width: 380, height: 213 }) } as HTMLCanvasElement;
  const report = vi.fn();
  const stop = observeDisplayedSize([canvas], report);
  win.devicePixelRatio = 2;
  queries[0].dispatchEvent(new Event('change'));
  expect(win.matchMedia.mock.calls).toEqual([['(resolution: 1dppx)'], ['(resolution: 2dppx)']]);
  expect(report).toHaveBeenCalledWith(0, { width: 760, height: 426, ratio: 2, css: { width: 380, height: 213 } });
  stop();
  queries[1].dispatchEvent(new Event('change'));
  expect(report).toHaveBeenCalledOnce();
  expect(displayedSize({ getBoundingClientRect: () => ({ width: 0, height: 0 }) } as HTMLCanvasElement)).toEqual({ width: 0, height: 0 });
});

it('relays sign-out to both public clients on the shared, same-origin worker', async () => {
  const origin = 'https://127.0.0.1';
  const client = { origin } as Control;
  const workers: { onmessage?: (event: MessageEvent) => void }[] = [];
  vi.stubGlobal('Worker', class {
    constructor() { workers.push(this); }
    onmessage?: (event: MessageEvent) => void;
    postMessage() {}
    terminate() {}
  });
  vi.stubGlobal('window', Object.assign(new EventTarget(), { devicePixelRatio: 1, matchMedia: () => new EventTarget() }));
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: true }));
  vi.stubGlobal('location', { origin });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const canvas = { getBoundingClientRect: () => ({ width: 1, height: 1 }), transferControlToOffscreen: () => ({}) } as unknown as HTMLCanvasElement;
  const liveSignedOut = vi.fn();
  const archiveSignedOut = vi.fn();
  const live = new LiveClient(client, info, [], undefined, undefined, liveSignedOut);
  const archive = new ArchiveClient(client, info, 'a', 'sub', { start_us: 0, end_us: 1 }, canvas, undefined, undefined, archiveSignedOut);
  expect(() => pageMedia('https://192.0.2.10')).toThrow();
  expect(workers).toHaveLength(1);
  workers[0].onmessage?.({ data: { type: 'signed-out' } } as MessageEvent);
  await Promise.resolve();
  expect(liveSignedOut).toHaveBeenCalledOnce();
  expect(archiveSignedOut).toHaveBeenCalledOnce();
  live.close(); archive.close(); resetPageMedia();
});

it('tells an archive client’s status listeners each report until it closes, and passes the follow option to the worker', () => {
  const origin = 'https://127.0.0.1';
  const client = { origin } as Control;
  const workers: { onmessage?: (event: MessageEvent) => void; sent: unknown[] }[] = [];
  vi.stubGlobal('Worker', class {
    sent: unknown[] = [];
    constructor() { workers.push(this); }
    onmessage?: (event: MessageEvent) => void;
    postMessage(message: unknown) { this.sent.push(message); }
    terminate() {}
  });
  vi.stubGlobal('window', Object.assign(new EventTarget(), { devicePixelRatio: 1, matchMedia: () => new EventTarget() }));
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const canvas = { getBoundingClientRect: () => ({ width: 1, height: 1 }), transferControlToOffscreen: () => ({}) } as unknown as HTMLCanvasElement;
  const archive = new ArchiveClient(client, info, 'a', 'main', { start_us: 0, end_us: 1 }, canvas, undefined, undefined, undefined, { follow: true });
  const opened = workers[0].sent.find((message) => (message as { type: string }).type === 'archive') as { id: number; follow?: boolean };
  expect(opened.follow).toBe(true);
  const heard = vi.fn();
  const stop = archive.onStatus(heard);
  const status = { ...archive.status, phase: 'paused', displayed: { ptsUs: 5, sequence: 2 } };
  workers[0].onmessage?.({ data: { type: 'views', reports: [{ type: 'archive', id: opened.id, status }] } } as MessageEvent);
  expect(heard).toHaveBeenCalledWith(status);
  expect(archive.status).toBe(status);
  workers[0].onmessage?.({ data: { type: 'error', id: opened.id, detail: 'Broken' } } as MessageEvent);
  expect(heard).toHaveBeenLastCalledWith(expect.objectContaining({ phase: 'closed', error: 'Broken' }));
  stop();
  workers[0].onmessage?.({ data: { type: 'views', reports: [{ type: 'archive', id: opened.id, status }] } } as MessageEvent);
  expect(heard).toHaveBeenCalledTimes(2);
  archive.close(); resetPageMedia();
});

it('keeps the worker’s last census for the page, and has none without a worker', () => {
  const origin = 'https://127.0.0.1';
  const workers: { onmessage?: (event: MessageEvent) => void }[] = [];
  vi.stubGlobal('Worker', class {
    constructor() { workers.push(this); }
    onmessage?: (event: MessageEvent) => void;
    postMessage() {}
    terminate() {}
  });
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  expect(mediaCensus()).toBeNull();
  pageMedia(origin);
  expect(mediaCensus()).toEqual({ lanes: [], decoders: 0 });
  const census = { lanes: [{ purpose: 'archive', camera: 'a', stream: 'main', kind: 'recorded' }], decoders: 1 };
  workers[0].onmessage?.({ data: { type: 'census', census } } as MessageEvent);
  expect(mediaCensus()).toEqual(census);
  resetPageMedia();
  expect(mediaCensus()).toBeNull();
});

it('leaves a press unanswered, not missed, when the recorded lane closes with it out or the worker is too slow', async () => {
  vi.useFakeTimers();
  try {
    const origin = 'https://127.0.0.1';
    const workers: { onmessage?: (event: MessageEvent) => void; sent: { type: string; id?: number; request?: number; at?: number | null }[] }[] = [];
    vi.stubGlobal('Worker', class {
      sent: unknown[] = [];
      constructor() { workers.push(this as never); }
      onmessage?: (event: MessageEvent) => void;
      postMessage(message: unknown) { this.sent.push(message); }
      terminate() {}
    });
    vi.stubGlobal('window', Object.assign(new EventTarget(), { devicePixelRatio: 1, matchMedia: () => new EventTarget() }));
    vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
    vi.stubGlobal('location', { origin });
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    const canvas = { getBoundingClientRect: () => ({ width: 320, height: 180 }), transferControlToOffscreen: () => ({}) } as unknown as HTMLCanvasElement;
    const archive = new ArchiveClient({ origin } as Control, info, 'a', 'main', { start_us: 0, end_us: 1 }, canvas);
    const last = () => workers[0].sent.filter((message) => message.type === 'hit').at(-1)!;
    const missed = archive.hit(0.5, 0.5, false, 77);
    expect(last().at).toBe(77);
    workers[0].onmessage?.({ data: { type: 'hit', id: last().id, request: last().request, value: { kind: 'miss' } } } as MessageEvent);
    expect(await missed).toEqual({ kind: 'miss' });
    const slow = archive.hit(0.5, 0.5, false, 78);
    vi.advanceTimersByTime(HIT_WAIT_MS);
    expect(await slow).toEqual({ kind: 'unanswered' });
    // Go live: the recorded lane closes with a press out.
    const pending = archive.hit(0.5, 0.5, false, 79);
    archive.close();
    expect(await pending).toEqual({ kind: 'unanswered' });
    expect(await archive.hit(0.5, 0.5, false, 80)).toEqual({ kind: 'unanswered' });
  } finally {
    vi.useRealTimers();
    resetPageMedia();
  }
});

it('tells its watchers each time the media socket opens or closes, and when the worker goes', () => {
  const origin = 'https://127.0.0.1';
  const workers: { onmessage?: (event: MessageEvent) => void }[] = [];
  vi.stubGlobal('Worker', class {
    constructor() { workers.push(this); }
    onmessage?: (event: MessageEvent) => void;
    postMessage() {}
    terminate() {}
  });
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  const seen: boolean[] = [];
  const stop = watchMediaLink(() => seen.push(mediaLinkOpen()));
  pageMedia(origin);
  const reply = (open: boolean) => workers[0].onmessage?.({ data: { type: 'media-link', open } } as MessageEvent);
  reply(true);
  reply(true);
  reply(false);
  reply(true);
  resetPageMedia();
  expect(seen).toEqual([true, false, true, false]);
  stop();
  pageMedia(origin);
  workers[1].onmessage?.({ data: { type: 'media-link', open: true } } as MessageEvent);
  expect(seen).toHaveLength(4);
  resetPageMedia();
});

// A window closing, or its worker reset, names the credential its media was admitted with, as the
// waiting windows require; it says nothing when it does not know one, or held no socket.
it('a window that lets its media go names the credential it was admitted with, on reset and on pagehide', () => {
  const origin = 'https://127.0.0.1';
  const workers: { onmessage?: (event: MessageEvent) => void }[] = [];
  vi.stubGlobal('Worker', class {
    constructor() { workers.push(this); }
    onmessage?: (event: MessageEvent) => void;
    postMessage() {}
    terminate() {}
  });
  const win = Object.assign(new EventTarget(), { devicePixelRatio: 1 });
  vi.stubGlobal('window', win);
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  const posted: unknown[] = [];
  vi.stubGlobal('BroadcastChannel', class { postMessage(data: unknown) { posted.push(data); } close() {} });
  const link = (worker: number, open: boolean, principal: string | null) =>
    workers[worker].onmessage?.({ data: { type: 'media-link', open, principal } } as MessageEvent);

  pageMedia(origin);
  link(0, true, 'p1');
  resetPageMedia();
  expect(posted).toEqual([{ type: 'freed', principal: 'p1' }]);

  pageMedia(origin);
  link(1, true, 'p2');
  win.dispatchEvent(new Event('pagehide'));
  expect(posted).toEqual([{ type: 'freed', principal: 'p1' }, { type: 'freed', principal: 'p2' }]);
  resetPageMedia();
  posted.length = 0;

  // Not known: nothing is said. Held nothing: nothing either.
  pageMedia(origin);
  link(2, true, null);
  win.dispatchEvent(new Event('pagehide'));
  resetPageMedia();
  pageMedia(origin);
  link(3, true, 'p1');
  link(3, false, null);
  resetPageMedia();
  win.dispatchEvent(new Event('pagehide'));
  expect(posted).toEqual([]);
  expect(posted.every((data) => data !== 'freed')).toBe(true);
});

it('sends a lane its canvas’s place once for each change, from the one it was opened with, and measures no canvas', () => {
  const origin = 'https://127.0.0.1';
  const sent: { type: string; serial?: number }[] = [];
  const observed = vi.fn();
  vi.stubGlobal('Worker', class { postMessage(message: { type: string }) { sent.push(message); } terminate() {} });
  vi.stubGlobal('window', Object.assign(new EventTarget(), { devicePixelRatio: 1, matchMedia: () => new EventTarget() }));
  vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal('location', { origin });
  vi.stubGlobal('ResizeObserver', class { observe() { observed(); } disconnect() {} });
  const canvas = { transferControlToOffscreen: () => ({}) } as unknown as HTMLCanvasElement;
  const place = (width: number) => ({ size: { width, height: 180 }, view: null, picture: { width, height: 180 } });
  const archive = new ArchiveClient({ origin } as Control, info, 'a', 'main', { start_us: 0, end_us: 1 }, canvas, undefined, undefined, undefined, { place: place(320) });
  expect([archive.place(place(320)), archive.place(place(400)), archive.place(place(400)), archive.place(place(320))]).toEqual([0, 1, 1, 2]);
  expect(sent.filter(({ type }) => type === 'place').map(({ serial }) => serial)).toEqual([1, 2]);
  expect(observed).not.toHaveBeenCalled();
  archive.close(); resetPageMedia();
});
