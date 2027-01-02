import { asCrop } from './crop';
import { afterEach, describe, expect, it, vi } from 'vitest';
import server from '../../crates/sw-api/fixtures/info.json';
import type { MediaCommand, MediaConnection, MediaReply, Subscriptions } from '../src/lib/sw/api';
import { ArchiveEngine, keptStills } from '../src/lib/sw/archive-engine';
import { PAINT_LOG } from '../src/lib/sw/paint-log';
import type { Control } from '../src/lib/sw/control';
import { DECODED_LANE_BYTES, liveDecodedPool } from '../src/lib/sw/live-scheduler';
import { MediaSession } from '../src/lib/sw/media';
import type { PictureView, TilePlace } from '../src/lib/sw/decoder';
import { Overlays } from '../src/lib/sw/overlays';
import { DEFAULT_BOX_SETTINGS, setBoxSettings } from '../src/lib/sw/box-settings';
import type { TrackOp } from '../src/lib/sw/wire';
import { cameraTextConfig, setTextSettings } from '../src/lib/sw/text-overlay-format';
import { boxDrawing } from './box-canvas';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function fixture(options: { follow?: boolean; capabilities?: string[] } = {}) {
  let animate: FrameRequestCallback | undefined;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { animate = callback; return 1; });
  vi.stubGlobal('cancelAnimationFrame', () => {});
  vi.stubGlobal('WebSocket', { OPEN: 1 });
  const replies: { onmessage?: (event: MessageEvent) => void } = {};
  const commands: MediaCommand[] = [];
  const close = vi.fn();
  let initial: Subscriptions | undefined;
  const api = {
    media: (_connection: MediaConnection, query: Subscriptions) => {
      initial = query;
      return Object.assign(replies, {
        readyState: 1, close,
        send: (data: string) => commands.push(JSON.parse(data) as MediaCommand),
      }) as unknown as WebSocket;
    },
  } satisfies Pick<Control, 'media'>;
  const drawImage = vi.fn();
  const canvas = { width: 320, height: 180, getContext: () => ({ canvas, drawImage, fillRect() {} }) } as unknown as OffscreenCanvas;
  const archive = new ArchiveEngine({
    ...server, limits: { ...server.limits, playback_max_duration_us: 10 },
    capabilities: options.capabilities ?? server.capabilities,
  }, 'camera', 'sub', { start_us: 0, end_us: 30 }, ['avc'], canvas, undefined, undefined, new MediaSession(api as unknown as Control), true, options.follow);

  function receive(reply: MediaReply) { replies.onmessage?.({ data: JSON.stringify(reply) } as MessageEvent); }
  await Promise.resolve();
  receive({ type: 'accepted', request: 1 });
  return { archive, commands, close, receive, initial, canvas, drawImage, frame: () => animate?.(performance.now()) };
}

it('opens bounded intervals and crosses them on the same socket behind the Accepted barrier', async () => {
  vi.useFakeTimers();
  const { archive, commands, close, receive, initial } = await fixture();
  expect(initial?.lanes[0].source).toEqual({ kind: 'recorded', range: { start_us: 0, end_us: 10 } });
  archive.seek(15);
  await Promise.resolve();
  expect(commands).toHaveLength(1);
  expect(commands[0]).toMatchObject({
    type: 'subscribe', request: 2, lanes: [{ lane: 2, source: { range: { start_us: 10, end_us: 20 } } }],
  });
  receive({ type: 'rejected', request: 2, error: { code: 'unavailable', message: 'Temporary read failure' } });
  expect(archive.status.phase).toBe('paused');
  expect(close).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(500);
  expect(commands[1]).toMatchObject({ type: 'subscribe', request: 3 });
  receive({ type: 'accepted', request: 3 });
  expect(commands[2]).toEqual({ type: 'playback', request: 4, lane: 2, action: { op: 'seek', at_us: 15 } });
  archive.close();
});

it('follows recording only on the binding that reaches the end of the range, and only when the server offers it', async () => {
  const { archive, commands, receive, initial } = await fixture({ follow: true });
  expect(initial?.lanes[0].source).toEqual({ kind: 'recorded', range: { start_us: 0, end_us: 10 } });
  archive.seek(25);
  await Promise.resolve();
  expect(commands[0]).toMatchObject({
    type: 'subscribe', lanes: [{ lane: 2, source: { kind: 'recorded', range: { start_us: 20, end_us: 30 }, follow: true } }],
  });
  receive({ type: 'accepted', request: 2 });
  archive.seek(5);
  await Promise.resolve();
  expect(commands.at(-1)).toMatchObject({ type: 'subscribe' });
  expect((commands.at(-1) as Extract<MediaCommand, { type: 'subscribe' }>).lanes[0].source).toEqual({ kind: 'recorded', range: { start_us: 0, end_us: 10 } });
  archive.close();

});

it('asks for no animation frames while the tab is hidden', async () => {
  const { archive } = await fixture();
  const request = vi.fn(() => 7), cancel = vi.fn();
  vi.stubGlobal('requestAnimationFrame', request);
  vi.stubGlobal('cancelAnimationFrame', cancel);
  archive.setVisible(false);
  expect(cancel).toHaveBeenCalledOnce();
  expect(request).not.toHaveBeenCalled();
  archive.setVisible(true);
  expect(request).toHaveBeenCalledOnce();
  archive.close();
  expect(cancel).toHaveBeenLastCalledWith(7);
});

it('redraws the last recorded bitmap when a paused canvas resizes', async () => {
  const { archive, canvas, drawImage, commands } = await fixture();
  const save = vi.fn();
  const saved = { width: 0, height: 0, getContext: () => ({ canvas: saved, drawImage: save }) };
  vi.stubGlobal('OffscreenCanvas', class { constructor() { return saved; } });
  archive.state.presented({ ptsUs: 2, sequence: 1 }, true);
  archive.resize({ width: 640, height: 360 });
  expect(save).toHaveBeenCalledWith(canvas, 0, 0);
  expect(drawImage).toHaveBeenCalledWith(saved, 0, 0, 640, 360);
  expect(canvas.width).toBe(640);
  expect(archive.status.phase).toBe('paused');
  expect(commands).toEqual([]);
  archive.close();
});

it('continues active play at the next interval once the ended lane drains', async () => {
  const { archive, commands, receive, frame } = await fixture();
  archive.play();
  expect(commands[0]).toMatchObject({ type: 'playback', request: 2, lane: 1, action: { op: 'play', at_us: 0 } });
  receive({ type: 'positioned', request: 2, lane: 1, precision: 'exact', preroll_pictures: 0, sequence: 1, target_us: 0 });
  receive({ type: 'closed', lane: 1, reason: 'ended' });
  await Promise.resolve();
  frame();
  await Promise.resolve();
  expect(commands[1]).toMatchObject({
    type: 'subscribe', request: 3, lanes: [{ lane: 2, source: { range: { start_us: 10, end_us: 20 } } }],
  });
  receive({ type: 'accepted', request: 3 });
  expect(commands[2]).toMatchObject({ type: 'playback', request: 4, lane: 2, action: { op: 'play', at_us: 10 } });
  archive.close();
});

it('retains continuation while held and resumes across the binding after release', async () => {
  const { archive, commands, receive, frame } = await fixture();
  archive.play();
  receive({ type: 'positioned', request: 2, lane: 1, precision: 'exact', preroll_pictures: 0, sequence: 1, target_us: 0 });
  archive.state.presented({ ptsUs: 0, sequence: 1 }, false);
  archive.shortPause();
  receive({ type: 'closed', lane: 1, reason: 'ended' });
  await Promise.resolve();
  frame();
  expect(commands).toHaveLength(1);
  archive.play();
  frame();
  await Promise.resolve();
  expect(commands[1]).toMatchObject({ type: 'subscribe', lanes: [{ lane: 2 }] });
  archive.close();
});

it('starts fast play in the next binding at the exclusive edge', async () => {
  const { archive, commands, receive } = await fixture();
  archive.state.status.displayed = { ptsUs: 9, sequence: 12 };
  archive.play(32);
  await Promise.resolve();
  expect(commands[0]).toMatchObject({ type: 'subscribe', request: 2 });
  receive({ type: 'accepted', request: 2 });
  expect(commands[1]).toMatchObject({ type: 'playback', lane: 2, action: { op: 'play', at_us: 10, rate_quarters: 32 } });
  archive.close();
});

it('rebinds sparse key-only playback after idle without replaying the displayed key', async () => {
  const { archive, commands, receive, frame } = await fixture();
  archive.play(32);
  receive({ type: 'positioned', request: 2, lane: 1, precision: 'nearest_key', preroll_pictures: 0, sequence: 1, target_us: 2 });
  archive.state.status.displayed = { ptsUs: 2, sequence: 1 };
  receive({ type: 'closed', lane: 1, reason: 'idle' });
  await Promise.resolve();
  frame();
  await Promise.resolve();
  expect(commands[1]).toMatchObject({ type: 'subscribe', request: 3 });
  receive({ type: 'accepted', request: 3 });
  expect(commands[2]).toMatchObject({ type: 'playback', lane: 2, action: { op: 'play', at_us: 3, rate_quarters: 32 } });
  archive.close();
});


function playingArchive(holdTimestamp?: number, beforeOutput?: (timestamp: number) => void, coverage?: { start_us: number; end_us: number }[], frameMiB = 24,
  cadence: { pictureUs?: number; periodUs?: number; reordered?: boolean } = {}, flushing?: () => Promise<void>, capabilities = server.capabilities, place?: TilePlace) {
  const { pictureUs = 50_000, periodUs = 0 } = cadence;
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  let animate: FrameRequestCallback | undefined;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { animate = callback; return 1; });
  vi.stubGlobal('cancelAnimationFrame', () => {});
  vi.stubGlobal('EncodedVideoChunk', class { constructor(chunk: EncodedVideoChunkInit) { Object.assign(this, chunk); } });
  const frames = new Map<number, { close: ReturnType<typeof vi.fn>; timestamp: number }>();
  const bytesPerFrame = frameMiB * 1024 * 1024;
  let retained = 0;
  let peak = 0;
  vi.stubGlobal('VideoDecoder', class {
    static async isConfigSupported() { return { supported: true }; }
    state: CodecState = 'unconfigured';
    decodeQueueSize = 0;
    constructor(private readonly init: VideoDecoderInit) {}
    configure() { this.state = 'configured'; }
    private later?: () => void;
    decode({ timestamp }: EncodedVideoChunkInit) {
      let delivered = false;
      const frame = { timestamp, close: vi.fn(() => {
        if (delivered) retained -= bytesPerFrame;
      }), allocationSize: () => bytesPerFrame, displayWidth: 3840, displayHeight: 2160 };
      frames.set(timestamp, frame);
      this.decodeQueueSize++;
      const output = () => {
        this.decodeQueueSize--;
        if (this.state === 'configured' && timestamp !== holdTimestamp) {
          beforeOutput?.(timestamp);
          delivered = true;
          retained += bytesPerFrame;
          peak = Math.max(peak, retained);
          this.init.output(frame as unknown as VideoFrame);
        } else frame.close();
      };
      if (cadence.reordered && timestamp === 100_000) this.later = output;
      else queueMicrotask(() => {
        output();
        if (timestamp === 50_000) this.later?.();
      });
    }
    async flush() { await flushing?.(); }
    close() { this.state = 'closed'; }
  });
  let request = 1;
  let listener!: Parameters<MediaSession['open']>[2];
  const close = vi.fn();
  const subscribe = vi.fn(() => ++request);
  const playback = vi.fn((_lane: number, _action: Extract<MediaCommand, { type: 'playback' }>['action']) => ++request);
  const open = vi.fn((_purpose, _lanes, next: typeof listener) => {
    listener = next;
    return { subscribe, playback, close, listen };
  });
  const listen = vi.fn();
  const session = { ended: false, open } as unknown as MediaSession;
  const drawImage = vi.fn();
  const strokeRect = vi.fn();
  const fillText = vi.fn();
  const canvas = { width: 320, height: 180, getContext: () => ({
    canvas, drawImage, ...boxDrawing(strokeRect), fillText, save() {}, restore() {}, scale() {},
  }) } as unknown as OffscreenCanvas;
  const archive = new ArchiveEngine({
    ...server, limits: { ...server.limits, playback_max_duration_us: 1_000_000 }, capabilities,
  }, 'camera', 'sub', { start_us: 0, end_us: 3_000_000 }, ['avc'], canvas, 20, coverage, session, true, false, place !== undefined, place, place !== undefined);
  const reply = (message: MediaReply) => listener.reply(message, performance.now() * 1_000);
  const frame = (ms = 0) => { vi.advanceTimersByTime(ms); animate?.(performance.now()); };
  const live = liveDecodedPool.lane();
  const loadLive = (pictureMiB: number) => { live.pictureSize(pictureMiB * 1024 * 1024); live.show(true); };
  const finish = () => { archive.close(); live.show(false); };
  const position = (request: number, first: number, epoch: number) => {
    reply({ type: 'positioned', request, lane: 1, precision: 'exact', preroll_pictures: 0, sequence: first, target_us: (first - 1) * pictureUs });
    frame();
    reply({ type: 'accepted', request: request + 1 });
    listener.record({ lane: 1, epoch, payload: { kind: 'timing', periodUs, delayUs: 0 } }, 0);
  };
  const pictures = async (first: number, last: number, epoch = 1) => {
    for (let sequence = first; sequence <= last; sequence++) {
      const ptsUs = cadence.reordered && (sequence === 2 || sequence === 3) ? (4 - sequence) * pictureUs : (sequence - 1) * pictureUs;
      const key = sequence === first;
      listener.record({ lane: 1, epoch, payload: {
        kind: 'picture', ptsUs, dtsUs: ptsUs, ageUs: 0, arrivalUs: ptsUs, captureUs: null, sequence, key, reset: key,
        still: false, liveEdge: false, codec: 'avc', width: 3840, height: 2160,
        config: key ? Uint8Array.from(Buffer.from('01640033ffe1000b27640033ac56803c0043e401000428ee3cb0fdf8f800', 'hex')) : new Uint8Array(), data: Uint8Array.of(0, 0, 0, 1, 0x65),
      } }, 0);
    }
    for (let i = 0; i < 5; i++) await Promise.resolve();
  };
  const timing = (epoch: number) => listener.record({ lane: 1, epoch, payload: { kind: 'timing', periodUs: 0, delayUs: 0 } }, 0);
  /** A Tracks record of one sample of the track 'box' at `x`; with `still`, operation 6 after it (analysis.still). */
  const tracks = async (epoch: number, sampleUs: number, x = .25, still = false) => {
    const box = { classCode: 1, confidence: 1, x, y: .25, width: .5, height: .5 };
    const entries: TrackOp[] = [{ op: 'measured', id: 'box', box }, ...(still ? [{ op: 'still', id: 'box' } as const] : [])];
    listener.record({ lane: 1, epoch, payload: { kind: 'tracks', sampleUs, entries } }, 0);
    for (let i = 0; i < 5; i++) await Promise.resolve();
  };
  reply({ type: 'accepted', request: 1 });
  archive.play();
  position(2, 1, 1);
  /** One block of G.711 at 8 kHz from `ptsUs`, 50 ms of it. */
  const sound = (ptsUs: number, reset = false, epoch = 1) => listener.record({ lane: 1, epoch, payload: {
    kind: 'sound', end: false, sequence: 1, ptsUs, durationUs: 50_000, reset, codec: 'ulaw', channels: 1, rate: 8_000, config: new Uint8Array(), data: new Uint8Array(400),
  } }, 0);
  return { archive, frame, reply, position, pictures, timing, tracks, sound, listen, refuse: (code: string) => listener.refusedSound?.(code), playback, subscribe, open, close, drawImage, strokeRect, fillText, frames, loadLive, finish, canvas,
    peakBytes: () => peak, startMeasuringPeak: () => { peak = retained; } };
}

/** The whole of the canvas at its size showing the part `view` of the picture. */
function zoom({ archive, canvas: { width, height } }: Pick<ReturnType<typeof playingArchive>, 'archive' | 'canvas'>, view: PictureView | null, marks = false) {
  archive.place({ size: { width, height }, view, picture: { width: Math.round(width / (view?.w ?? 1)), height: Math.round(height / (view?.h ?? 1)) }, marks }, 1);
}

it('binds archive cadence to each picture in presentation order when input PTS are reordered', async () => {
  const f = playingArchive(undefined, undefined, undefined, 1, { reordered: true });
  const config = cameraTextConfig('Camera', [{ enabled: true, template: 'FPS {fps}', anchor: 'top_left', margin_pct: 0 }]);
  setTextSettings({ show: true, cameras: { camera: { config, recording: [] } } });
  try {
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 100_000]);
    expect(f.fillText.mock.calls.map(([text]) => text)).toEqual(['FPS ', 'FPS 20', 'FPS 20']);
  } finally {
    setTextSettings({ show: false, cameras: {} });
    f.finish();
  }
});

it.each([226, 214])('plays through an asynchronous archive refill with a %i MiB live picture', async (liveMiB) => {
  const f = playingArchive();
  try {
    await f.pictures(1, 5);
    f.frame();
    f.loadLive(liveMiB);
    const kept = liveMiB === 226 ? 2 : 3;
    expect(f.close).not.toHaveBeenCalled();
    expect(f.frames.get(200_000)?.close).toHaveBeenCalledOnce();
    if (kept === 2) expect(f.frames.get(150_000)?.close).toHaveBeenCalledOnce();
    expect(f.frames.get(50_000)?.close).not.toHaveBeenCalled();
    // The recorder can finish sending already credited pictures from the old epoch.
    await f.pictures(6, 6);
    for (let i = 0; i < kept; i++) f.frame(50);
    expect(f.playback).toHaveBeenLastCalledWith(1,
      { op: 'play', at_us: kept * 50_000, exact_start: true, sequence: kept + 1, rate_quarters: 4 });
    expect(f.open).toHaveBeenCalledOnce();
    f.startMeasuringPeak();
    f.position(f.playback.mock.results.at(-1)!.value, kept + 1, 2);
    await f.pictures(kept + 1, 15, 2);
    f.frame();
    for (let i = kept + 2; i < 15; i++) {
      await Promise.resolve();
      f.frame(50);
    }
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual(Array.from({ length: 15 }, (_, i) => i * 50_000));
    expect(f.playback.mock.calls.filter(([, action]) => action.op === 'play')).toHaveLength(2);
    expect(f.archive.status.phase).toBe('playing');
    if (liveMiB === 214) expect(f.peakBytes()).toBeLessThanOrEqual(DECODED_LANE_BYTES);
  } finally { f.finish(); }
});

it('keeps the last painted archive picture and cancels a queued binding retry when two pictures no longer fit', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 5);
    f.frame();
    const timersBeforeSeek = vi.getTimerCount();
    f.archive.seek(2_000_000);
    f.reply({ type: 'rejected', request: f.subscribe.mock.results.at(-1)!.value, error: { code: 'unavailable', message: 'Temporary read failure' } });
    expect(vi.getTimerCount()).toBe(timersBeforeSeek + 1);
    f.loadLive(250);
    expect(f.close).toHaveBeenCalledOnce();
    expect(f.archive.status).toMatchObject({ phase: 'closed', displayed: { ptsUs: 0, sequence: 1 } });
    expect(f.drawImage).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(500);
    expect(f.open).toHaveBeenCalledOnce();
    expect(f.subscribe).toHaveBeenCalledOnce();
    expect([...f.frames.values()].every(({ close }) => close.mock.calls.length === 1)).toBe(true);
  } finally { f.finish(); }
});


it('keeps a held archive playing position when the decoder retains a picture for five seconds', async () => {
  const f = playingArchive(50_000);
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame(5_000);
    expect(f.archive.status).toMatchObject({ phase: 'held', displayed: { sequence: 1, ptsUs: 0 }, error: '' });
    expect(f.close).not.toHaveBeenCalled();
  } finally { f.finish(); }
});


it.each([true, false])('waits for the live reservation to be released (released: %s)', async (releasesSpace) => {
  const f = playingArchive(undefined, (timestamp) => { if (timestamp === 0) f.loadLive(250); });
  try {
    await f.pictures(1, 3);
    expect(f.drawImage).not.toHaveBeenCalled();
    expect(f.close).not.toHaveBeenCalled();
    expect([...f.frames.values()].every(({ close }) => close.mock.calls.length === 0)).toBe(true);
    if (releasesSpace) {
      f.frame(50);
      f.loadLive(202);
      f.frame();
      f.frame(50);
      f.frame(50);
      expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 100_000]);
      expect(f.close).not.toHaveBeenCalled();
    } else {
      f.frame(999);
      expect(f.close).not.toHaveBeenCalled();
      f.frame(1);
      expect(f.close).toHaveBeenCalledOnce();
      expect(f.archive.status).toMatchObject({ phase: 'closed', error: 'The shared decoded picture budget is full.' });
    }
    // The picture on screen keeps its frame until the next replaces it or the view closes.
    const onScreen = releasesSpace ? f.frames.get(100_000) : undefined;
    expect([...f.frames.values()].every((frame) => frame.close.mock.calls.length === (frame === onScreen ? 0 : 1))).toBe(true);
    f.finish();
    expect([...f.frames.values()].every(({ close }) => close.mock.calls.length === 1)).toBe(true);
  } finally { f.finish(); }
});

it('draws the picture on screen again at once in a zoom’s view, with its boxes placed through it, and the next pictures in it', async () => {
  const f = playingArchive();
  try {
    await f.tracks(1, 0);
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame();
    const painted = f.drawImage.mock.calls.length;
    const view = { x: 0.25, y: 0.25, w: 0.5, h: 0.5 };
    zoom(f, view);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    const shown = f.drawImage.mock.calls.at(-1)!;
    expect(asCrop(shown, 320, 180).slice(1)).toEqual([960, 540, 1920, 1080, 0, 0, 320, 180]);
    // The box from 0.25, 0.25, half the picture each way, fills the canvas exactly in this view.
    expect(f.strokeRect).toHaveBeenLastCalledWith(0, 0, 320, 180);
    f.archive.play();
    f.frame(50);
    expect(asCrop(f.drawImage.mock.calls.at(-1)!, 320, 180).slice(1)).toEqual([960, 540, 1920, 1080, 0, 0, 320, 180]);
    zoom(f, null);
    expect(f.drawImage.mock.calls.at(-1)!.slice(1)).toEqual([0, 0, 320, 180]);
  } finally { f.finish(); }
});

it('marks at the edges what Fill cuts off, and not what a zoom does, as a live view does', async () => {
  const f = playingArchive();
  try {
    await f.tracks(1, 0);
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame();
    f.archive.resize({ width: 1280, height: 720 });
    const painted = f.drawImage.mock.calls.length;
    // The box covers 0.25 to 0.75 of the picture, wholly above the part in view: a mark on that edge says so where Fill cut
    // it off, not where a zoom did.
    zoom(f, { x: 0, y: 0.8, w: 1, h: 0.2 }, true);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    expect(f.archive.probe()?.boxes[0].notch).toMatchObject({ edge: 'top' });
    zoom(f, { x: 0, y: 0.8, w: 1, h: 0.2 });
    expect(f.archive.probe()?.boxes[0].notch).toBeNull();
  } finally { f.finish(); }
});

it('takes a grid tile’s part and size together, says which it has drawn, marks what the crop leaves out and follows the grid’s boxes choice', async () => {
  const place = (width: number, height: number, view: PictureView | null): TilePlace => ({ view, size: { width, height, ratio: 1, css: { width, height } },
    picture: { width: Math.round(width / (view?.w ?? 1)), height: Math.round(height / (view?.h ?? 1)) } });
  const f = playingArchive(undefined, undefined, undefined, undefined, undefined, undefined, undefined, place(1280, 720, null));
  const ratio = vi.spyOn(Overlays.prototype, 'at');
  try {
    f.archive.place(place(1280, 720, null), 1);
    await f.tracks(1, 0);
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame();
    const painted = f.drawImage.mock.calls.length;
    // The box covers 0.25 to 0.75 of the picture, wholly above the strip shown.
    f.archive.place(place(1280, 144, { x: 0, y: 0.8, w: 1, h: 0.2 }), 2);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    expect([f.canvas.width, f.canvas.height]).toEqual([1280, 144]);
    // Said a frame later, once the page can have the drawing.
    expect(f.archive.status.placed).toBe(1);
    f.frame();
    expect(f.drawImage.mock.lastCall!.slice(1).map((value: number) => Math.round(value) || 0)).toEqual([0, -576, 1280, 720]);
    expect(f.archive.status.placed).toBe(2);
    expect(f.archive.probe()?.boxes[0].notch).toMatchObject({ edge: 'top' });
    // What is not moving goes by the picture's own proportions.
    expect(ratio.mock.lastCall![1]).toBeCloseTo(9 / 16, 3);
    f.archive.place(place(1280, 720, null), 3);
    expect(f.archive.probe()?.boxes).toHaveLength(1);
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, style: { ...DEFAULT_BOX_SETTINGS.style, tiles: 'never' } });
    f.archive.boxesChanged();
    expect(f.archive.probe()?.boxes).toEqual([]);
  } finally {
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.finish();
  }
});

it('says a grid tile’s place is drawn only where the picture was, at once, hidden or not', async () => {
  const place = (width: number, height: number, view: PictureView | null): TilePlace => ({ view, size: { width, height, ratio: 1, css: { width, height } },
    picture: { width: Math.round(width / (view?.w ?? 1)), height: Math.round(height / (view?.h ?? 1)) } });
  const copied = vi.fn();
  const held = { width: 0, height: 0, getContext: () => ({ canvas: held, drawImage: copied }) };
  vi.stubGlobal('OffscreenCanvas', class { constructor(width: number, height: number) { return Object.assign(held, { width, height }); } });
  const f = playingArchive(undefined, undefined, undefined, undefined, undefined, undefined, undefined, place(1280, 720, null));
  try {
    f.archive.place(place(640, 360, null), 1);
    expect(f.archive.status).toMatchObject({ displayed: null });
    expect(f.archive.status.placed).toBeUndefined();
    await f.pictures(1, 2);
    f.frame();
    expect(f.archive.status).toMatchObject({ displayed: { sequence: 1 } });
    expect(f.archive.status.placed).toBeUndefined();
    f.archive.shortPause();
    // The tab is hidden before the frame that would say it: it is said all the same.
    f.archive.setVisible(false);
    expect(f.archive.status.placed).toBe(1);
    f.archive.place(place(320, 360, { x: 0.25, y: 0, w: 0.5, h: 1 }), 2);
    expect(f.archive.status.placed).toBe(2);
    // A tile of no size: the canvas and its part stay together as they were.
    const painted = f.drawImage.mock.calls.length;
    f.archive.place(place(0, 0, null), 3);
    expect([f.canvas.width, f.canvas.height, f.archive.status.placed, f.drawImage.mock.calls.length]).toEqual([320, 360, 2, painted]);
    // Its frame taken back, the picture can't be drawn wider: only what the canvas held is moved.
    f.loadLive(250);
    f.archive.place(place(320, 360, { x: 0.25, y: 0, w: 0.5, h: 1 }), 4);
    expect(f.archive.status).toMatchObject({ placed: 4 });
    f.archive.place(place(640, 360, null), 5);
    expect(f.archive.status).toMatchObject({ placed: 4, scaled: 5 });
    // Each further part comes from what the canvas held then, not from what is left of it on the canvas.
    const copies = copied.mock.calls.length;
    f.archive.place(place(640, 360, { x: 0.4, y: 0.4, w: 0.2, h: 0.2 }), 6);
    f.archive.place(place(640, 360, { x: 0.25, y: 0, w: 0.5, h: 1 }), 7);
    expect(copied).toHaveBeenCalledTimes(copies);
    expect(f.drawImage.mock.lastCall).toEqual([held, 0, 0, 640, 360]);
  } finally { f.finish(); }
});

it('keeps the canvas of a still that stays on screen for two seconds after its lane, one for each camera, and no other', async () => {
  const still = async (picture = true) => {
    const f = playingArchive();
    if (picture) { await f.pictures(1, 2); f.frame(); }
    return f;
  };
  const without = await still(false);
  without.archive.close(true);
  expect(keptStills()).toBe(0);
  const given = await still();
  given.archive.close();
  expect(keptStills()).toBe(0);
  const first = await still(), second = await still();
  first.archive.close(true);
  // Sent to the page again while it is kept.
  const drawn = first.drawImage.mock.calls.length;
  vi.advanceTimersByTime(1_500);
  expect(first.drawImage).toHaveBeenCalledTimes(drawn + 2);
  second.archive.close(true);
  expect(keptStills()).toBe(1);
  vi.advanceTimersByTime(1_000);
  expect(keptStills()).toBe(1);
  vi.advanceTimersByTime(1_000);
  expect(keptStills()).toBe(0);
});

it('draws a held picture again from its frame when the canvas changes size, its boxes placed and drawn afresh', async () => {
  const f = playingArchive();
  try {
    await f.tracks(1, 0);
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame();
    zoom(f, { x: 0.25, y: 0.25, w: 0.5, h: 0.5 });
    const painted = f.drawImage.mock.calls.length;
    vi.stubGlobal('OffscreenCanvas', class { constructor() { throw new Error('the old bitmap is not scaled'); } });
    f.archive.resize({ width: 640, height: 360 });
    // The kept frame, through the same view, into the new size; the box drawn again at the new size, at the tier of the
    // picture's drawn width (2× of 640 px is 1280 px: large, 2.5 px).
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    const [frame, ...rect] = asCrop(f.drawImage.mock.calls.at(-1)!, 640, 360);
    expect(frame.timestamp).toBe(0);
    expect(rect).toEqual([960, 540, 1920, 1080, 0, 0, 640, 360]);
    expect(f.strokeRect).toHaveBeenLastCalledWith(0, 0, 640, 360);
    const places = (f.archive as unknown as { places: { canvas: number[]; line: number }[] }).places;
    expect(places).toEqual([expect.objectContaining({ canvas: [0, 0, 640, 360], line: 2.5 })]);
    expect(f.archive.status.phase).toBe('held');
  } finally { f.finish(); }
});

it('keeps only the frame on screen, and paints a still picture again when its boxes arrive after it', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0]);
    expect(f.frames.get(0)?.close).not.toHaveBeenCalled();
    f.frame(50);
    expect(f.frames.get(0)?.close).toHaveBeenCalledOnce();
    expect(f.frames.get(50_000)?.close).not.toHaveBeenCalled();
    // Playing, a late record waits for the next picture: nothing is painted again.
    await f.tracks(1, 50_000);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(2);
    expect(f.archive.status.repaints).toBe(0);
    // Held, the same picture is painted again with its boxes, once.
    f.archive.shortPause();
    f.frame();
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 50_000]);
    expect(f.strokeRect).toHaveBeenCalledOnce();
    expect(f.archive.status).toMatchObject({ phase: 'held', repaints: 1 });

    // A sought picture: painted at once, then again when its boxes come after it.
    f.archive.seek(500_000);
    const seek = f.playback.mock.results.at(-1)!.value as number;
    expect(f.playback).toHaveBeenLastCalledWith(1, { op: 'seek', at_us: 500_000 });
    f.position(seek, 11, 2);
    // Positioned, the picture on screen keeps its frame until the sought one replaces it.
    expect(f.frames.get(50_000)?.close).not.toHaveBeenCalled();
    await f.pictures(11, 11, 2);
    f.frame();
    expect(f.frames.get(50_000)?.close).toHaveBeenCalledOnce();
    expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000, sequence: 11 }, repaints: 1 });
    expect(f.drawImage.mock.calls.at(-1)?.[0].timestamp).toBe(500_000);
    const painted = f.drawImage.mock.calls.length;
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted);
    await f.tracks(2, 500_000);
    f.frame(50);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    expect(f.drawImage.mock.calls.at(-1)?.[0].timestamp).toBe(500_000);
    expect(f.strokeRect).toHaveBeenCalledTimes(2);
    expect(f.archive.status.repaints).toBe(2);
    expect(f.frames.get(500_000)?.close).not.toHaveBeenCalled();
    f.finish();
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
  } finally { f.finish(); }
});

it('paints a held picture again only when a late record changes what it draws', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    f.archive.shortPause();
    f.frame();
    expect(f.archive.status).toMatchObject({ phase: 'held', boxes: 0, repaints: 0 });
    // Boxes switched off: a late record changes nothing drawn, so the picture is not painted again.
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
    f.archive.boxesChanged();
    const painted = f.drawImage.mock.calls.length;
    await f.tracks(1, 50_000);
    f.frame(50);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted);
    expect(f.archive.status).toMatchObject({ boxes: 0, repaints: 0 });
    // Switched on again, the next late record changes the picture: painted again once, with its box.
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.archive.boxesChanged();
    expect(f.archive.status.boxes).toBe(1);
    await f.tracks(1, 50_000, .5);
    f.frame(50);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 2);
    expect(f.archive.status).toMatchObject({ boxes: 1, repaints: 1 });
  } finally {
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.finish();
  }
});

it('does not paint a held picture again for a late box the owner keeps hidden (still objects hidden)', async () => {
  const f = playingArchive(undefined, undefined, undefined, 24, {}, undefined, [...server.capabilities, 'analysis.v1']);
  try {
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, style: { ...DEFAULT_BOX_SETTINGS.style, still: 'hidden' } });
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    f.archive.shortPause();
    f.frame();
    expect(f.archive.status).toMatchObject({ phase: 'held', boxes: 0, repaints: 0 });
    const painted = f.drawImage.mock.calls.length;
    // A still box for the held picture, after it: hidden, so nothing on the picture changes.
    await f.tracks(1, 50_000, .25, true);
    f.frame(50);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted);
    expect(f.archive.status).toMatchObject({ boxes: 0, repaints: 0 });
    // A moving one is drawn: painted again once.
    await f.tracks(1, 50_000, .5);
    f.frame(50);
    f.frame(50);
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    expect(f.archive.status).toMatchObject({ boxes: 1, repaints: 1 });
  } finally {
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.finish();
  }
});

it('paints a held picture again once when a box on it was still fading in, at full strength', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    f.frame();
    // A box that comes in at the second picture: playing, its fade-in starts there and it is not drawn yet.
    await f.tracks(1, 50_000);
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    expect(f.strokeRect).not.toHaveBeenCalled();
    f.archive.shortPause();
    f.frame();
    f.frame(50);
    expect(f.archive.status.phase).toBe('held');
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 50_000]);
    expect(f.strokeRect).toHaveBeenCalledOnce();
    expect(f.archive.status.repaints).toBe(1);
  } finally { f.finish(); }
});

it('paints a picture again on pausing when a box on it was still fading in, and not otherwise', async () => {
  // A box there from the first picture: nothing fades, so a pause paints nothing again.
  const steady = playingArchive();
  try {
    await steady.pictures(1, 3);
    await steady.tracks(1, 0);
    steady.frame();
    steady.frame(50);
    expect(steady.strokeRect).toHaveBeenCalledTimes(2);
    steady.archive.pause(false);
    steady.reply({ type: 'accepted', request: steady.playback.mock.results.at(-1)!.value as number });
    expect(steady.archive.status.phase).toBe('paused');
    steady.frame();
    steady.frame(50);
    expect(steady.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    expect(steady.archive.status.repaints).toBe(0);
  } finally { steady.finish(); }

  // A box that comes in at the second picture: playing, it starts its fade-in there and is not drawn yet.
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    f.frame();
    await f.tracks(1, 50_000);
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    expect(f.strokeRect).not.toHaveBeenCalled();
    // Paused there, the same picture is painted again once, with the box at full strength.
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    expect(f.archive.status.phase).toBe('paused');
    f.frame();
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 50_000]);
    expect(f.strokeRect).toHaveBeenCalledOnce();
    expect(f.archive.status.repaints).toBe(1);
  } finally { f.finish(); }
});

it('takes in the paused epoch’s boxes that come after the pause’s reply, and paints the paused picture again with them', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    // Paused near now: the pictures went out before their samples were stored.
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', error: '', repaints: 0, boxes: 0 });
    expect(f.strokeRect).not.toHaveBeenCalled();
    // The server sends them once the store has them: the paused picture is painted again with its box, once.
    await f.tracks(1, 50_000);
    f.frame(50);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', error: '', repaints: 1, boxes: 1 });
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 50_000]);
    expect(f.strokeRect).toHaveBeenCalledOnce();
    // A record of another epoch is still a broken lane.
    await f.tracks(2, 50_000);
    expect(f.archive.status.error).toBe('Archive record arrived before its epoch timing.');
  } finally { f.finish(); }
});

it('tells the boxes of Tracks records that arrive after the pause’s Accepted from ones that came before it', async () => {
  // The box's record comes before the reply: nothing arrived after it, so nothing is credited to it.
  const early = playingArchive();
  try {
    await early.pictures(1, 3);
    early.frame();
    early.frame(50);
    early.archive.pause(false);
    await early.tracks(1, 50_000);
    early.reply({ type: 'accepted', request: early.playback.mock.results.at(-1)!.value as number });
    early.frame(50);
    early.frame(50);
    expect(early.archive.status).toMatchObject({ phase: 'paused', boxes: 1, afterPause: null });
    // A record after the reply: the picture already had its box before it.
    await early.tracks(1, 100_000);
    expect(early.archive.status.afterPause).toEqual({ records: 1, boxesBefore: 1 });
  } finally { early.finish(); }

  // The box's record comes after the reply: the picture had no box before it, and is painted again with it.
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', boxes: 0, repaints: 0, afterPause: null });
    await f.tracks(1, 50_000);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', boxes: 1, repaints: 1, afterPause: { records: 1, boxesBefore: 0 } });
    // A positioning barrier starts afresh.
    f.archive.seek(500_000);
    f.position(f.playback.mock.results.at(-1)!.value as number, 11, 2);
    expect(f.archive.status.afterPause).toBeNull();
  } finally { f.finish(); }
});

it('paints a paused picture’s late boxes for the picture on screen, not for a later one the server had sent', async () => {
  const f = playingArchive();
  try {
    // Five pictures sent, two shown: the server's last picture is 200 ms, the screen's 50 ms.
    await f.pictures(1, 5);
    await f.tracks(1, 0, .1);
    f.frame();
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    f.frame(50);
    const before = f.strokeRect.mock.calls.length;
    // Samples at the server's later pictures follow the reply: the box on the 50 ms picture is the one between its
    // samples either side (as when that picture is played later), drawn on that picture.
    await f.tracks(1, 100_000, .2);
    await f.tracks(1, 200_000, .4);
    f.frame(50);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', error: '', displayed: { ptsUs: 50_000 }, boxes: 1 });
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 50_000]);
    expect(f.strokeRect.mock.calls.length).toBeGreaterThan(before);
    const [x] = f.strokeRect.mock.calls.at(-1)!;
    // At 50 ms, halfway from .1 at 0 to .2 at 100 ms: .15 of the 320-pixel width, not .2 (100 ms) or .4 (200 ms).
    expect(x).toBeGreaterThan(.15 * 320 - 4);
    expect(x).toBeLessThan(.15 * 320 + 4);
  } finally { f.finish(); }
});

it('keeps the epoch the server sends through a pause that comes while the decoder drains for it', async () => {
  let release: (() => void) | undefined;
  let gate: Promise<void> | undefined;
  const f = playingArchive(undefined, undefined, undefined, 24, {}, () => gate ?? Promise.resolve());
  try {
    await f.pictures(1, 3);
    f.frame();
    f.frame(50);
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000]);
    // A format change: epoch 2 starts, and the old decoder takes its time to drain before it.
    gate = new Promise((resolve) => { release = resolve; });
    f.timing(2);
    await f.pictures(4, 4, 2);
    // Paused while it drains: the server has sent a picture of epoch 2, so its Tracks records after the reply are
    // epoch 2's.
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    release!();
    for (let i = 0; i < 5; i++) await Promise.resolve();
    await f.tracks(2, 150_000);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', error: '', displayed: { ptsUs: 50_000 } });
    // The picture on screen is epoch 1's: those boxes are not its own.
    expect(f.archive.status.repaints).toBe(0);
    // A record of the epoch before is still a broken lane.
    await f.tracks(1, 50_000);
    expect(f.archive.status.error).toBe('Archive record arrived before its epoch timing.');
  } finally { f.finish(); }
});

it('counts the picture on screen in its decoded budget, so the shared pool takes its frame back while paused', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.seek(500_000);
    const seek = f.playback.mock.results.at(-1)!.value as number;
    f.position(seek, 11, 2);
    await f.pictures(11, 11, 2);
    f.frame();
    expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000 } });
    expect(f.frames.get(500_000)?.close).not.toHaveBeenCalled();
    // Live views claim nearly all of the pool: the paused view's one frame is given back.
    f.loadLive(250);
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
    expect(f.archive.status.phase).toBe('paused');
  } finally { f.finish(); }
});

it('draws the paused picture alone before the pool takes its frame, so boxes turned off leave none', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    await f.tracks(1, 0);
    f.frame();
    f.archive.shortPause();
    f.frame();
    expect(f.archive.status).toMatchObject({ phase: 'held', boxes: 1 });
    const painted = f.drawImage.mock.calls.length;
    const stroked = f.strokeRect.mock.calls.length;
    // Live views claim nearly all of the pool: the held picture's frame goes back, its picture drawn alone first.
    f.loadLive(250);
    expect(f.frames.get(0)?.close).toHaveBeenCalledOnce();
    expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
    expect(f.strokeRect).toHaveBeenCalledTimes(stroked);
    // Boxes off: nothing on the canvas still shows one.
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
    f.archive.boxesChanged();
    expect(f.archive.status.boxes).toBe(0);
    expect(f.drawImage.mock.invocationCallOrder.at(-1)!).toBeGreaterThan(f.strokeRect.mock.invocationCallOrder.at(-1)!);
  } finally {
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.finish();
  }
});

it('keeps the frame on screen after a lane that ended has drained, so a zoom draws it again, and lets it go on closing', async () => {
  // Nothing recorded after the first binding: the lane's end is the end of play.
  const f = playingArchive(undefined, undefined, [{ start_us: 0, end_us: 150_000 }]);
  try {
    await f.pictures(1, 3);
    f.frame();
    // A box that comes in at the last picture: playing, its fade-in starts there and it is not drawn.
    await f.tracks(1, 100_000);
    f.reply({ type: 'closed', lane: 1, reason: 'ended' });
    for (let i = 0; i < 5; i++) await Promise.resolve();
    f.frame(50);
    f.frame(50);
    expect(f.strokeRect).not.toHaveBeenCalled();
    f.frame(50);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'closed', error: 'ended' });
    // Drained: the last picture is painted once more with its box at full strength, and its frame is kept.
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 100_000, 100_000]);
    expect(f.strokeRect).toHaveBeenCalledOnce();
    expect(f.frames.get(100_000)?.close).not.toHaveBeenCalled();
    // A zoom draws it again through the view, with its box.
    zoom(f, { x: 0.5, y: 0.5, w: 0.5, h: 0.5 });
    expect(asCrop(f.drawImage.mock.calls.at(-1)!, 320, 180)).toEqual([f.frames.get(100_000), 1920, 1080, 1920, 1080, 0, 0, 320, 180]);
    expect(f.strokeRect).toHaveBeenCalledTimes(2);
    f.finish();
    expect([...f.frames.values()].every(({ close }) => close.mock.calls.length === 1)).toBe(true);
  } finally { f.finish(); }
});

it('takes the frame on screen back when keeping it would block its replacement, so a seek with 80 MiB pictures completes', async () => {
  // 80 MiB pictures in the 128 MiB lane: the one on screen and the next do not both fit.
  const f = playingArchive(undefined, undefined, undefined, 80);
  try {
    await f.pictures(1, 1);
    f.frame();
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    f.frame();
    const onScreen = f.drawImage.mock.calls.at(-1)![0];
    f.archive.seek(500_000);
    const seek = f.playback.mock.results.at(-1)!.value as number;
    f.position(seek, 11, 2);
    await f.pictures(11, 11, 2);
    f.frame(50);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000 } });
    expect(onScreen.close).toHaveBeenCalledOnce();
    expect(f.drawImage.mock.calls.at(-1)![0]).toBe(f.frames.get(500_000));
  } finally { f.finish(); }
});

it('paints each picture before making room for the next, so playing 80 MiB pictures never draws a closed frame', async () => {
  // 80 MiB pictures in the 128 MiB lane: admitting the next picture takes the one on screen back, after it is painted.
  const f = playingArchive(undefined, undefined, undefined, 80);
  const closedWhenDrawn: number[] = [];
  f.drawImage.mockImplementation((frame: { timestamp: number; close?: { mock: { calls: unknown[] } } }) => {
    if (frame.close?.mock.calls.length) closedWhenDrawn.push(frame.timestamp);
  });
  try {
    await f.pictures(1, 6);
    for (let i = 0; i < 12; i++) {
      f.frame(50);
      for (let j = 0; j < 5; j++) await Promise.resolve();
    }
    expect(f.drawImage.mock.calls.map(([frame]) => frame.timestamp)).toEqual([0, 50_000, 100_000, 150_000, 200_000, 250_000]);
    expect(closedWhenDrawn).toEqual([]);
  } finally { f.finish(); }
});

it('takes in the seed that comes while a seek waits for its picture, when the seek lands on the key itself', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.pause(false);
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
    f.frame();
    // A seek that lands on a key: the picture asked for is the epoch's first, with no pictures before it to decode.
    f.archive.seek(500_000);
    const seek = f.playback.mock.results.at(-1)!.value as number;
    f.position(seek, 11, 2);
    // The seed follows the key picture, and arrives while the lane waits for the decoder to give that picture back.
    const picture = f.pictures(11, 11, 2);
    const seed = f.tracks(2, 400_000);
    await picture;
    await seed;
    for (let i = 0; i < 5; i++) await Promise.resolve();
    f.frame(50);
    f.frame(50);
    expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000 }, boxes: 1 });
  } finally { f.finish(); }
});

it('lets the frame go when its picture is put away (the scrub card after its drag), and keeps none through the idle close', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.scrub(500_000);
    const scrub = f.playback.mock.results.at(-1)!.value as number;
    f.position(scrub, 11, 2);
    await f.pictures(11, 11, 2);
    f.frame();
    expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 500_000 } });
    expect(f.frames.get(500_000)?.close).not.toHaveBeenCalled();
    // The card's drag ended: its canvas is hidden and its picture is never drawn again.
    f.archive.putAway();
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
    const drawn = f.drawImage.mock.calls.length;
    f.archive.boxesChanged();
    f.reply({ type: 'closed', lane: 1, reason: 'idle' });
    f.frame(50);
    f.frame(50);
    expect(f.drawImage.mock.calls.length).toBe(drawn);
    f.finish();
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
  } finally { f.finish(); }
});

it('keeps no frame of a picture that arrives after it was put away (the card stopped waiting), until the next scrub', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.scrub(500_000);
    const scrub = f.playback.mock.results.at(-1)!.value as number;
    // The drag ends, and the card stops waiting for the answer, before the picture comes.
    f.archive.putAway();
    f.position(scrub, 11, 2);
    await f.pictures(11, 11, 2);
    f.frame();
    f.frame(50);
    expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 500_000 } });
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
    // The next drag's scrub: its picture is kept while it is on show.
    f.archive.scrub(750_000);
    const next = f.playback.mock.results.at(-1)!.value as number;
    f.position(next, 16, 3);
    await f.pictures(16, 16, 3);
    f.frame();
    f.frame(50);
    expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 750_000 } });
    expect(f.frames.get(750_000)?.close).not.toHaveBeenCalled();
  } finally { f.finish(); }
});

it('keeps no frame of an ended drag’s picture that arrives after the next drag’s scrub was asked for, and keeps the next one’s', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 2);
    f.frame();
    f.archive.scrub(500_000);
    const scrub = f.playback.mock.results.at(-1)!.value as number;
    // The drag ends and the card stops waiting; the server has positioned the scrub but its picture has not come.
    f.archive.putAway();
    f.position(scrub, 11, 2);
    // The next drag asks while that scrub is still positioning: its scrub waits behind it.
    const sent = f.playback.mock.calls.length;
    f.archive.scrub(750_000);
    expect(f.playback.mock.calls).toHaveLength(sent);
    await f.pictures(11, 11, 2);
    f.frame();
    expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 500_000 } });
    expect(f.frames.get(500_000)?.close).toHaveBeenCalledOnce();
    // Then the next drag's scrub goes, and its picture is kept while it is on show.
    expect(f.playback.mock.calls).toHaveLength(sent + 1);
    expect(f.playback.mock.calls.at(-1)![1]).toMatchObject({ op: 'scrub', at_us: 750_000 });
    const next = f.playback.mock.results.at(-1)!.value as number;
    f.position(next, 16, 3);
    await f.pictures(16, 16, 3);
    f.frame();
    f.frame(50);
    expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 750_000 } });
    expect(f.frames.get(750_000)?.close).not.toHaveBeenCalled();
  } finally { f.finish(); }
});

it('keeps the paused picture’s frame through the server’s idle close and a hidden tab, so a zoom draws it again', async () => {
  for (const leave of ['idle', 'hidden'] as const) {
    const f = playingArchive();
    try {
      await f.pictures(1, 2);
      f.frame();
      f.archive.seek(500_000);
      const seek = f.playback.mock.results.at(-1)!.value as number;
      f.position(seek, 11, 2);
      await f.pictures(11, 11, 2);
      f.frame();
      expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000 } });
      if (leave === 'idle') f.reply({ type: 'closed', lane: 1, reason: 'idle' });
      else f.archive.setVisible(false);
      f.frame(50);
      expect(f.frames.get(500_000)?.close, leave).not.toHaveBeenCalled();
      zoom(f, { x: 0, y: 0, w: 0.5, h: 0.5 });
      expect(asCrop(f.drawImage.mock.calls.at(-1)!, 320, 180), leave).toEqual([f.frames.get(500_000), 0, 0, 1920, 1080, 0, 0, 320, 180]);
    } finally { f.finish(); }
  }
});

// A hidden tab gives up its recorded playback's socket after 20 s, as it does its live one, so another
// window can take its slot; shown again, it opens the recording again and goes on from the same picture, paused if it
// was paused (the path a lane closed after a long pause takes).
describe('a hidden tab’s recorded playback', () => {
  it('keeps its socket for 20 s, then lets it go; shown, it opens again paused on the same picture, and plays exactly from it', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 2);
      f.frame();
      f.archive.seek(500_000);
      const seek = f.playback.mock.results.at(-1)!.value as number;
      f.position(seek, 11, 2);
      await f.pictures(11, 11, 2);
      f.frame();
      expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000, sequence: 11 } });
      f.archive.setVisible(false);
      expect(f.archive.status).toMatchObject({ asked: 500_000, displayed: { ptsUs: 500_000, sequence: 11 } });
      f.frame(19_900);
      expect(f.close).not.toHaveBeenCalled();
      f.frame(200);
      expect(f.close).toHaveBeenCalledOnce();
      const asked = f.playback.mock.calls.length;
      f.archive.setVisible(true);
      expect(f.open).toHaveBeenCalledTimes(2);
      f.reply({ type: 'accepted', request: 1 });
      f.frame(50);
      // Paused as it was: nothing is played, and the same picture is on screen.
      expect(f.playback.mock.calls).toHaveLength(asked);
      expect(f.archive.status.displayed).toMatchObject({ ptsUs: 500_000, sequence: 11 });
      expect(f.frames.get(500_000)?.close).not.toHaveBeenCalled();
      f.archive.play();
      expect(f.playback.mock.calls.at(-1)![1]).toMatchObject({ op: 'play', at_us: 500_000, exact_start: true, sequence: 11 });
    } finally { f.finish(); }
  });

  it('playing when hidden, it lets the socket go after 20 s and plays on from the picture on screen when shown', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 4);
      f.frame();
      f.frame(50);
      const shown = f.archive.status.displayed!;
      expect(f.archive.status.phase).toBe('playing');
      f.archive.setVisible(false);
      f.frame(20_100);
      expect(f.close).toHaveBeenCalledOnce();
      f.archive.setVisible(true);
      expect(f.open).toHaveBeenCalledTimes(2);
      f.reply({ type: 'accepted', request: 1 });
      expect(f.playback.mock.calls.at(-1)![1]).toMatchObject({ op: 'play', at_us: shown.ptsUs, exact_start: true, sequence: shown.sequence });
    } finally { f.finish(); }
  });

  // Hidden again while the reopened socket waits for admission, the wish to play or stay paused holds.
  it('playing, hidden twice with admission held back between: still plays on from the picture on screen once admitted', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 4);
      f.frame();
      f.frame(50);
      const shown = f.archive.status.displayed!;
      f.archive.setVisible(false);
      f.frame(20_100);
      f.archive.setVisible(true);
      expect(f.open).toHaveBeenCalledTimes(2);
      // Another window has the slot: no answer yet. Hidden again, and again for 20 s.
      f.archive.setVisible(false);
      f.frame(20_100);
      expect(f.close).toHaveBeenCalledTimes(2);
      const asked = f.playback.mock.calls.length;
      f.archive.setVisible(true);
      expect(f.open).toHaveBeenCalledTimes(3);
      f.reply({ type: 'accepted', request: 1 });
      expect(f.playback.mock.calls.length).toBeGreaterThan(asked);
      expect(f.playback.mock.calls.at(-1)![1]).toMatchObject({ op: 'play', at_us: shown.ptsUs, exact_start: true, sequence: shown.sequence });
    } finally { f.finish(); }
  });

  it('playing, hidden again briefly while admission is held back: still plays once admitted', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 4);
      f.frame();
      f.frame(50);
      const shown = f.archive.status.displayed!;
      f.archive.setVisible(false);
      f.frame(20_100);
      f.archive.setVisible(true);
      f.archive.setVisible(false);
      f.frame(5_000);
      f.archive.setVisible(true);
      f.reply({ type: 'accepted', request: 1 });
      expect(f.playback.mock.calls.at(-1)![1]).toMatchObject({ op: 'play', at_us: shown.ptsUs, exact_start: true, sequence: shown.sequence });
    } finally { f.finish(); }
  });

  it('paused, hidden twice with admission held back between: still paused on the same picture once admitted', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 2);
      f.frame();
      f.archive.seek(500_000);
      const seek = f.playback.mock.results.at(-1)!.value as number;
      f.position(seek, 11, 2);
      await f.pictures(11, 11, 2);
      f.frame();
      expect(f.archive.status).toMatchObject({ phase: 'paused', displayed: { ptsUs: 500_000, sequence: 11 } });
      f.archive.setVisible(false);
      f.frame(20_100);
      f.archive.setVisible(true);
      f.archive.setVisible(false);
      f.frame(20_100);
      const asked = f.playback.mock.calls.length;
      f.archive.setVisible(true);
      f.reply({ type: 'accepted', request: 1 });
      f.frame(50);
      expect(f.playback.mock.calls).toHaveLength(asked);
      expect(f.archive.status.displayed).toMatchObject({ ptsUs: 500_000, sequence: 11 });
      expect(f.archive.status.phase).not.toBe('playing');
    } finally { f.finish(); }
  });

  it('shown again within 20 s, it keeps its socket and goes on as before', async () => {
    const f = playingArchive();
    try {
      await f.pictures(1, 2);
      f.frame();
      f.archive.setVisible(false);
      f.frame(15_000);
      f.archive.setVisible(true);
      f.frame(10_000);
      expect(f.close).not.toHaveBeenCalled();
      expect(f.open).toHaveBeenCalledTimes(1);
    } finally { f.finish(); }
  });
});

it('keeps the picture on screen through a seek, a step or play until its replacement is drawn, so a zoom draws it again', async () => {
  for (const action of ['seek', 'step', 'play'] as const) {
    const f = playingArchive();
    try {
      await f.tracks(1, 0);
      await f.pictures(1, 2);
      f.frame();
      f.archive.pause(false);
      f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
      f.frame();
      expect(f.archive.status.phase, action).toBe('paused');
      const onScreen = f.drawImage.mock.calls.at(-1)![0];
      const asked = f.playback.mock.calls.length;
      if (action === 'seek') f.archive.seek(500_000);
      else if (action === 'step') f.archive.step('forward');
      else f.archive.play();
      expect(f.playback.mock.calls.length, action).toBe(asked + 1);
      const request = f.playback.mock.results.at(-1)!.value as number;
      // Positioned, and the next picture not yet here: the old one is still on screen and keeps its frame.
      f.position(request, 11, 2);
      f.frame(50);
      expect(onScreen.close, action).not.toHaveBeenCalled();
      zoom(f, { x: 0.5, y: 0, w: 0.5, h: 0.5 });
      expect(asCrop(f.drawImage.mock.calls.at(-1)!, 320, 180), action).toEqual([onScreen, 1920, 0, 1920, 1080, 0, 0, 320, 180]);
      expect(f.strokeRect, action).toHaveBeenCalled();
      // Its replacement drawn, it goes.
      await f.pictures(11, 11, 2);
      f.frame(50);
      f.frame(50);
      expect(onScreen.close, action).toHaveBeenCalledOnce();
    } finally { f.finish(); }
  }
  // A seek into another binding reopens the recording on a new lane: the picture on screen stays through it too.
  const f = playingArchive();
  try {
    await f.tracks(1, 0);
    await f.pictures(1, 2);
    f.frame();
    f.archive.shortPause();
    f.frame();
    const onScreen = f.drawImage.mock.calls.at(-1)![0];
    f.archive.seek(2_500_000);
    expect(f.subscribe).toHaveBeenCalled();
    f.reply({ type: 'accepted', request: f.subscribe.mock.results.at(-1)!.value as number });
    f.frame(50);
    expect(onScreen.close).not.toHaveBeenCalled();
    zoom(f, { x: 0.5, y: 0, w: 0.5, h: 0.5 });
    expect(asCrop(f.drawImage.mock.calls.at(-1)!, 320, 180)).toEqual([onScreen, 1920, 0, 1920, 1080, 0, 0, 320, 180]);
  } finally { f.finish(); }
});

it('reports the boxes drawn on the picture on screen, from its first paint and from a repaint', async () => {
  const f = playingArchive();
  try {
    await f.pictures(1, 3);
    await f.tracks(1, 0);
    f.frame();
    expect(f.archive.status.boxes).toBe(1);
    // On the next picture too, and on the same picture held.
    f.frame(50);
    expect(f.archive.status.boxes).toBe(1);
    f.archive.shortPause();
    f.frame();
    expect(f.archive.status.boxes).toBe(1);
  } finally { f.finish(); }

  const g = playingArchive();
  try {
    await g.pictures(1, 3);
    g.frame();
    await g.tracks(1, 50_000);
    g.frame(50);
    expect(g.archive.status.boxes).toBe(0);
    g.archive.shortPause();
    g.frame();
    expect(g.archive.status).toMatchObject({ phase: 'held', repaints: 1, boxes: 1 });
  } finally { g.finish(); }
});

describe('reading one sample interval ahead for boxes, at the stream’s own cadence', () => {
  type Playing = ReturnType<typeof playingArchive>;
  const credits = (f: Playing) => f.playback.mock.calls.flatMap(([, action], index) =>
    action.op === 'credit' ? [{ pictures: action.pictures, request: f.playback.mock.results[index].value as number }] : []);
  const credited = (f: Playing) => credits(f).reduce((sum, { pictures }) => sum + pictures, 0);
  /** The server takes the last credit asked for. */
  const ackCredit = (f: Playing) => f.reply({ type: 'accepted', request: credits(f).at(-1)!.request });
  /** Pictures credited past the one on screen: what the server may send ahead of it. */
  const ahead = (f: Playing) => credited(f) - f.drawImage.mock.calls.length;
  afterEach(() => setBoxSettings(DEFAULT_BOX_SETTINGS));

  // 40 pictures a second, a sample every second: one interval of pictures and the one after it is 41 pictures, where a
  // 20-a-second guess would make it 21. With boxes off the credit is the ordinary window.
  it.each([
    { boxes: true, expected: 41 },
    { boxes: false, expected: 17 },
  ])('by the first presentation after a seek, with boxes $boxes', async ({ boxes, expected }) => {
    if (!boxes) setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
    const f = playingArchive(undefined, undefined, undefined, 1, { pictureUs: 25_000, periodUs: 1_000_000 });
    try {
      // The first credit went before the play's Timing: the ordinary window. The server has taken it.
      expect(credited(f)).toBe(17);
      ackCredit(f);
      await f.pictures(1, 4);
      // Timing and the stream's cadence known: the top-up to the window for boxes has gone when the first picture is
      // painted, not after it.
      let atPaint: number | undefined;
      f.drawImage.mockImplementationOnce(() => { atPaint = credited(f); });
      f.frame();
      expect(f.drawImage).toHaveBeenCalledTimes(1);
      expect(atPaint).toBeGreaterThanOrEqual(expected);
      expect(atPaint).toBeLessThanOrEqual(expected + 1);
    } finally { f.finish(); }
  });

  it.each([
    { boxes: true, expected: 41 },
    { boxes: false, expected: 17 },
  ])('in steady playback, with boxes $boxes, and follows boxes turned on or off', async ({ boxes, expected }) => {
    if (!boxes) setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
    const f = playingArchive(undefined, undefined, undefined, 1, { pictureUs: 25_000, periodUs: 1_000_000 });
    try {
      let sequence = 1;
      for (let n = 0; n < 40; n++) {
        await f.pictures(sequence, sequence);
        sequence++;
        if (credits(f).length) ackCredit(f);
        f.frame(25);
      }
      expect(ahead(f)).toBeGreaterThanOrEqual(expected - 1);
      expect(ahead(f)).toBeLessThanOrEqual(expected + 1);
      // Turned the other way, the next grant follows.
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: !boxes });
      f.archive.boxesChanged();
      const other = boxes ? 17 : 41;
      for (let n = 0; n < 50; n++) {
        await f.pictures(sequence, sequence);
        sequence++;
        ackCredit(f);
        f.frame(25);
      }
      expect(ahead(f)).toBeGreaterThanOrEqual(other - 1);
      expect(ahead(f)).toBeLessThanOrEqual(other + 1);
    } finally { f.finish(); }
  });
});

describe('the paint log records what the canvas got', () => {
  /** A held picture at 0 with the track 'box' on it, and the log emptied. */
  async function held() {
    const f = playingArchive();
    await f.pictures(1, 3);
    await f.tracks(1, 0);
    f.frame();
    f.archive.shortPause();
    f.frame();
    expect(f.archive.status).toMatchObject({ phase: 'held', boxes: 1, displayed: { ptsUs: 0 } });
    PAINT_LOG.takePaints(f.archive);
    return f;
  }

  it('logs the picture painted alone when the pool takes its frame back', async () => {
    const f = await held();
    try {
      f.loadLive(250);
      expect(f.frames.get(0)?.close).toHaveBeenCalledOnce();
      expect(PAINT_LOG.takePaints(f.archive).paints).toEqual([{ ptsUs: 0, boxes: [] }]);
    } finally { f.finish(); }
  });

  it('logs no box for one a zoom leaves wholly off the canvas', async () => {
    const f = await held();
    try {
      zoom(f, { x: 0.8, y: 0.8, w: 0.2, h: 0.2 });
      expect(PAINT_LOG.takePaints(f.archive).paints).toEqual([{ ptsUs: 0, boxes: [] }]);
      zoom(f, null);
      expect(PAINT_LOG.takePaints(f.archive).paints).toEqual([{ ptsUs: 0, boxes: [{ id: 'box', faint: false }] }]);
    } finally { f.finish(); }
  });

  it('logs a box the events player dims as faint', async () => {
    const f = await held();
    try {
      f.archive.setEventTracks(['another']);
      expect(PAINT_LOG.takePaints(f.archive).paints).toEqual([{ ptsUs: 0, boxes: [{ id: 'box', faint: true }] }]);
    } finally { f.finish(); }
  });
});

describe('recorded parked cars from operation 6, still (parked replay)', () => {
  const STILL = [...server.capabilities, 'analysis.v1'];

  it('asks for operation 6 on its recorded lanes only with analysis', async () => {
    for (const [extra, still] of [[['analysis.v1'], true], [[], undefined]] as const) {
      const f = await fixture({ capabilities: [...server.capabilities, ...extra] });
      expect(f.initial?.lanes[0].still, extra.join()).toBe(still);
      f.archive.seek(15);
      await Promise.resolve();
      expect(f.commands[0], extra.join()).toMatchObject({ type: 'subscribe', lanes: [{ lane: 2 }] });
      expect((f.commands[0] as Extract<MediaCommand, { type: 'subscribe' }>).lanes[0].still, extra.join()).toBe(still);
      f.archive.close();
    }
  });

  it.each(['seek', 'scrub', 'step', 'play'] as const)('draws a parked car faint on the first picture a %s paints, from the seed’s operation 6', async (action) => {
    const f = playingArchive(undefined, undefined, undefined, 24, {}, undefined, STILL);
    try {
      await f.tracks(1, 0);
      await f.pictures(1, 2);
      f.frame();
      expect(f.archive.status).toMatchObject({ boxes: 1, faint: 0 });
      f.archive.pause(false);
      f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
      f.frame();
      const repaints = f.archive.status.repaints;
      if (action === 'seek') f.archive.seek(900_000);
      else if (action === 'scrub') f.archive.scrub(900_000);
      else if (action === 'step') f.archive.step('forward');
      else f.archive.play();
      f.position(f.playback.mock.results.at(-1)!.value as number, 19, 2);
      // The key picture, then the seed the server sends after it: the car's last stored sample, marked still, 0.9 s back
      // (further back than a moving box is drawn).
      const picture = f.pictures(19, 19, 2);
      const seed = f.tracks(2, 0, .25, true);
      await picture;
      await seed;
      f.frame(50);
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 900_000 }, boxes: 1, faint: 1, repaints });
    } finally { f.finish(); }
  });

  it.each(['seek', 'scrub', 'step'] as const)('paints a %s’s picture again exactly once with the faint box when the seed comes after it', async (action) => {
    // Pictures never wait for the store's read; a held picture whose boxes come late is painted
    // again once with them.
    const f = playingArchive(undefined, undefined, undefined, 24, {}, undefined, STILL);
    try {
      await f.pictures(1, 2);
      f.frame();
      f.archive.pause(false);
      f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value as number });
      f.frame();
      if (action === 'seek') f.archive.seek(900_000);
      else if (action === 'scrub') f.archive.scrub(900_000);
      else f.archive.step('forward');
      f.position(f.playback.mock.results.at(-1)!.value as number, 19, 2);
      await f.pictures(19, 19, 2);
      f.frame(50);
      const repaints = f.archive.status.repaints;
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 900_000 }, boxes: 0, faint: 0 });
      await f.tracks(2, 0, .25, true);
      f.frame(50);
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 900_000 }, boxes: 1, faint: 1, repaints: repaints + 1 });
      f.frame(50);
      f.frame(50);
      expect(f.archive.status).toMatchObject({ boxes: 1, faint: 1, repaints: repaints + 1 });
    } finally { f.finish(); }
  });

  it.each([true, false])('playing, a late record changes the box from the next picture painted on (still: %s)', async (still) => {
    const f = playingArchive(undefined, undefined, undefined, 24, {}, undefined, STILL);
    try {
      await f.pictures(1, 4);
      f.frame();
      f.frame(50);
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 50_000 }, boxes: 0 });
      // The record for the first picture comes after the second was painted: nothing is painted again while playing.
      await f.tracks(1, 0, .25, still);
      f.frame();
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 50_000 }, boxes: 0, repaints: 0 });
      f.frame(50);
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 100_000 }, boxes: 1, faint: still ? 1 : 0, repaints: 0 });
      f.frame(50);
      expect(f.archive.status).toMatchObject({ displayed: { ptsUs: 150_000 }, boxes: 1, faint: still ? 1 : 0, repaints: 0 });
    } finally { f.finish(); }
  });

  it('draws the same seed bright without operation 6, and a moving car never faint', async () => {
    const f = playingArchive(undefined, undefined, undefined, 24, {}, undefined, [...server.capabilities, 'analysis.v1']);
    try {
      await f.tracks(1, 0);
      await f.tracks(1, 50_000, .3);
      await f.pictures(1, 2);
      f.frame();
      expect(f.archive.status).toMatchObject({ boxes: 1, faint: 0 });
    } finally { f.finish(); }
  });
});

it('near where a clip stops, a seek that play follows is for the picture alone: a play could start past the end and show nothing', async () => {
  const { archive, commands } = await fixture();
  archive.stopAt = 8;
  archive.seek(5, 4);
  expect(commands.map((command) => (command as { action: unknown }).action)).toEqual([{ op: 'seek', at_us: 5 }]);
  archive.close();
  const other = await fixture();
  other.archive.stopAt = 5_000_000;
  other.archive.seek(5, 4);
  expect(other.commands[0]).toMatchObject({ action: { op: 'play', at_us: 5 } });
  other.archive.close();
});

describe('the sound of a recording', () => {
  type Sent = { type: string; lagUs?: number | null; recorded?: boolean; pcm?: { startUs: number; follows: boolean } };
  /** The archive, heard: what its feed sent to the speaker. */
  function heard() {
    const f = playingArchive(undefined, undefined, undefined, 1);
    const sent: Sent[] = [];
    const port = { postMessage: (message: Sent) => { sent.push(message); }, close: vi.fn() } as unknown as MessagePort;
    const fault = vi.fn();
    f.archive.hear(port, 0, fault);
    return { ...f, sent, port, fault, blocks: () => sent.flatMap(({ pcm }) => (pcm ? [pcm.startUs] : [])), lag: () => sent.filter(({ type }) => type === 'lag').at(-1)?.lagUs };
  }

  it('is asked for only while it is heard, and goes with the clock its pictures are shown by', async () => {
    const f = heard();
    expect(f.listen.mock.calls).toEqual([[1]]);
    f.sound(0, true);
    f.sound(50_000);
    await f.pictures(1, 4);
    f.frame();
    const nowUs = Math.round((performance.timeOrigin + performance.now()) * 1000);
    expect(f.blocks()).toEqual([0, 50_000]);
    expect(f.sent.find(({ type }) => type === 'lag')).toMatchObject({ recorded: true });
    expect(Math.abs(f.lag()! + nowUs)).toBeLessThan(1_000);
    // The picture a moment on: the same clock, so nothing new is said.
    const said = f.sent.length;
    f.frame(50);
    expect(f.sent).toHaveLength(said);
    f.archive.hear(null, 0, vi.fn());
    expect(f.listen).toHaveBeenLastCalledWith(null);
    expect(f.sent.at(-1)).toEqual({ type: 'clear' });
    f.finish();
  });

  it('is silent from the moment of a pause or a hold, and another speed plays none', async () => {
    const f = heard();
    f.sound(0, true);
    await f.pictures(1, 4);
    f.frame();
    expect(f.lag()).not.toBeNull();
    f.archive.shortPause();
    f.frame();
    expect(f.lag()).toBeNull();
    f.archive.play();
    f.frame(50);
    expect(f.lag()).not.toBeNull();
    f.archive.pause();
    f.frame();
    expect(f.lag()).toBeNull();
    f.reply({ type: 'accepted', request: f.playback.mock.results.at(-1)!.value });
    f.archive.play(8);
    f.position(f.playback.mock.results.at(-1)!.value, 2, 2);
    await f.pictures(2, 6, 2);
    f.frame();
    expect(f.archive.status.phase).toBe('playing');
    expect(f.lag()).toBeNull();
    f.finish();
  });

  it('lets go of everything at a jump, and waits with what is far ahead', async () => {
    const f = heard();
    f.sound(0, true);
    f.sound(1_900_000);
    f.sound(2_500_000);
    await f.pictures(1, 4);
    f.frame();
    expect(f.blocks()).toEqual([0, 1_900_000]);
    f.archive.seek(900_000);
    f.frame();
    expect(f.lag()).toBeNull();
    f.position(f.playback.mock.results.at(-1)!.value, 19, 2);
    expect(f.sent.at(-1)).toEqual({ type: 'clear' });
    f.frame(5_000);
    expect(f.blocks()).toEqual([0, 1_900_000]);
    f.finish();
  });

  it('stops alone when the server refuses it, and the picture plays on', async () => {
    const f = heard();
    await f.pictures(1, 4);
    f.frame();
    f.refuse('forbidden');
    expect(f.fault.mock.calls).toEqual([[{ code: 'forbidden' }]]);
    f.frame(50);
    expect(f.archive.status.displayed?.ptsUs).toBe(50_000);
    expect(f.close).not.toHaveBeenCalled();
    f.finish();
  });
});
