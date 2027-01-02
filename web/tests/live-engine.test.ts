import { readFileSync } from 'node:fs';
import { asCrop } from './crop';
import { afterEach, describe, expect, it, vi } from 'vitest';
import info from '../../crates/sw-api/fixtures/info.json';
import type { Lane, MediaReply, Profile, StreamHealth } from '../src/lib/sw/api';
import { monotonicUs } from '../src/lib/sw/clock';
import { LIVE_BYTES_MAX, LIVE_QUEUE_MAX } from '../src/lib/sw/decoder';
import { DEFAULT_BOX_SETTINGS, setBoxSettings } from '../src/lib/sw/box-settings';
import { LiveEngine, setTestLate, watchLine } from '../src/lib/sw/live-engine';
import type { LiveTarget } from '../src/lib/sw/live-engine';
import { LiveDecodedPool, liveDecodedPool } from '../src/lib/sw/live-scheduler';
import type { Control } from '../src/lib/sw/control';
import { MediaSession } from '../src/lib/sw/media';
import type { PictureView, TilePlace } from '../src/lib/sw/decoder';
import { Overlays, setStillTracks } from '../src/lib/sw/overlays';
import { DecoderPressure, LinePressure } from '../src/lib/sw/stream-choice';
import type { DeviceSize } from '../src/lib/sw/stream-choice';
import type { Tracks } from '../src/lib/sw/wire';
import { pictureBox, shownPart } from '../src/ui/tile-picture';
import { boxDrawing } from './box-canvas';

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

type Listener = Parameters<MediaSession['open']>[2];

function fixture(display?: DeviceSize, visible = true, playoutDelayUs?: number,
  fixtureOptions: { views?: number; measurement?: LiveTarget['measurement']; profile?: LiveTarget['profile']; lastProfile?: LiveTarget['profile'];
    deferOutput?: () => boolean; decodeQueueSize?: () => number; inOrderAvc?: boolean; failDecode?: (timestamp: number) => boolean; support?: () => Promise<void> | undefined;
    /** A decoder that takes `takes` ms (fake) a picture, one after the other, and holds `holds` back until the next is decoded. */
    decoder?: { takes: number; holds: number }; failConfigure?: () => boolean; manualFirst?: boolean; health?: LiveTarget['health'];
    keepPicture?: boolean; tile?: LiveTarget['place'] } = {}) {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  vi.spyOn(Math, 'random').mockReturnValue(0);
  let animate: FrameRequestCallback | undefined;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { animate = callback; return 1; });
  vi.stubGlobal('cancelAnimationFrame', () => {});
  vi.stubGlobal('EncodedVideoChunk', class { constructor(chunk: EncodedVideoChunkInit) { Object.assign(this, chunk); } });
  const decoders: VideoDecoderInit[] = [];
  const chunks: number[] = [];
  const sizes = new Map<number, number>();
  const frames: VideoFrame[] = [];
  vi.stubGlobal('VideoDecoder', class {
    static async isConfigSupported() { await fixtureOptions.support?.(); return { supported: true }; }
    state: CodecState = 'unconfigured';
    private busy = 0;
    private free = 0;
    private readonly held: VideoFrame[] = [];
    ondequeue: (() => void) | null = null;
    get decodeQueueSize() { return fixtureOptions.decodeQueueSize?.() ?? this.busy; }
    constructor(private readonly init: VideoDecoderInit) { decoders.push(init); }
    configure() {
      // As a decoder that passed the support check and then cannot be set up: configure() throws.
      if (fixtureOptions.failConfigure?.()) throw new DOMException('Configure failed', 'NotSupportedError');
      this.state = 'configured';
    }
    decode({ timestamp }: EncodedVideoChunkInit) {
      chunks.push(timestamp);
      const slow = fixtureOptions.decoder;
      if (slow) {
        const fails = fixtureOptions.failDecode?.(timestamp) ?? false;
        const now = performance.now();
        this.free = Math.max(now, this.free) + slow.takes;
        this.busy++;
        setTimeout(() => {
          if (this.state === 'closed') return;
          this.busy--;
          if (fails) {
            this.state = 'closed';
            this.init.error(new DOMException('Decode failed', 'EncodingError'));
            return;
          }
          const frame = { timestamp, close: vi.fn(), codedWidth: 2, codedHeight: 2, displayWidth: 1920, displayHeight: 1080, allocationSize: () => 6 } as unknown as VideoFrame;
          frames.push(frame);
          this.held.push(frame);
          while (this.held.length > slow.holds) this.init.output(this.held.shift()!);
          this.ondequeue?.();
        }, this.free - now);
        return;
      }
      // As a decoder fails: it closes and reports through its error callback.
      if (fixtureOptions.failDecode?.(timestamp)) {
        this.state = 'closed';
        queueMicrotask(() => this.init.error(new DOMException('Decode failed', 'EncodingError')));
        return;
      }
      if (fixtureOptions.deferOutput?.()) return;
      const bytes = sizes.get(timestamp) ?? 6;
      sizes.delete(timestamp);
      const frame = { timestamp, close: vi.fn(), codedWidth: 2, codedHeight: 2, displayWidth: 1920, displayHeight: 1080, allocationSize: () => bytes } as unknown as VideoFrame;
      frames.push(frame);
      this.init.output(frame);
    }
    close() { this.state = 'closed'; }
  });

  const opened: { lanes: Lane[]; listener: Listener }[] = [];
  const edits: { lanes: Lane[]; request: number }[] = [];
  const clock = vi.fn(() => null as { offsetUs: number; rttUs: number; uncertaintyUs: number } | null);
  const channels: { close: ReturnType<typeof vi.fn>; listen: ReturnType<typeof vi.fn> }[] = [];
  const session = {
    ended: false,
    line: new LinePressure(),
    open: (_purpose: string, lanes: Lane[], listener: Listener) => {
      opened.push({ lanes, listener });
      const channel = {
        subscribe: (next: Lane[]) => {
          const request = edits.length + 2;
          edits.push({ lanes: next, request });
          return request;
        },
        // As a media channel's: a failure closes it and tells the view it is disconnected.
        clock, listen: vi.fn(), close: vi.fn(), wake: vi.fn(), fail: vi.fn((detail: string) => listener.disconnected(detail)),
      };
      channels.push(channel);
      return channel;
    },
  };
  const drawImage = vi.fn();
  const strokeRect = vi.fn();
  const canvas = { width: 960, height: 540, getContext: () => ({ canvas, drawImage, ...boxDrawing(strokeRect) }) } as unknown as OffscreenCanvas;
  const targets = Array.from({ length: fixtureOptions.views ?? 1 }, (_, index) =>
    ({ cameraId: `camera-${index}`, canvas, display, playoutDelayUs, measurement: fixtureOptions.measurement, health: fixtureOptions.health, keepPicture: fixtureOptions.keepPicture, ...(fixtureOptions.tile && { tile: true, place: fixtureOptions.tile }), profile: (index === (fixtureOptions.views ?? 1) - 1 ? fixtureOptions.lastProfile : undefined) ?? fixtureOptions.profile }));
  const engine = new LiveEngine(info, ['avc'], targets, performance.now(), session as unknown as MediaSession, visible);
  const reply = (message: MediaReply) => opened.at(-1)!.listener.reply(message, monotonicUs());
  const accept = (request = edits.at(-1)?.request ?? 1) => reply({ type: 'accepted', request });
  const timing = (lane: Lane, epoch = 1, periodUs = 0) => opened.at(-1)!.listener.record({ lane: lane.lane, epoch,
    payload: { kind: 'timing', periodUs, delayUs: 0 } }, 0);
  const tracks = (lane: Lane, sampleUs: number, entries: Tracks['entries'], epoch = 1) => opened.at(-1)!.listener.record({
    lane: lane.lane, epoch, payload: { kind: 'tracks', sampleUs, entries },
  }, 0);
  const picture = async (lane: Lane, sequence = 1, options: {
    key?: boolean; epoch?: number; pts?: number; arrival?: number; bytes?: number; reset?: boolean;
    still?: boolean; liveEdge?: boolean; width?: number; height?: number; data?: Uint8Array<ArrayBuffer>; ageUs?: number;
  } = {}) => {
    const ptsUs = options.pts ?? monotonicUs();
    const key = options.key ?? sequence === 1;
    if (options.bytes) sizes.set(ptsUs, options.bytes);
    opened.at(-1)!.listener.record({ lane: lane.lane, epoch: options.epoch ?? 1, payload: {
      kind: 'picture', sequence, ptsUs, dtsUs: ptsUs, arrivalUs: options.arrival ?? ptsUs, captureUs: null, ageUs: options.ageUs ?? 0, key, reset: options.reset ?? false,
      still: options.still ?? false, liveEdge: options.liveEdge ?? !(options.still ?? false), codec: 'avc', width: options.width ?? 2, height: options.height ?? 2,
      config: !key ? new Uint8Array() : fixtureOptions.inOrderAvc ?
        Uint8Array.from(Buffer.from('01640033ffe1000b27640033ac56803c0043e401000428ee3cb0fdf8f800', 'hex')) :
        Uint8Array.of(1, 100, 0, 31, 255, 0, 0),
      data: options.data ?? Uint8Array.of(0, 0, 0, 1, 0x65),
    } }, 0);
    for (let i = 0; i < 5; i++) await Promise.resolve();
  };
  const frame = () => animate?.(performance.now());
  const advance = (ms: number) => { vi.advanceTimersByTime(ms); frame(); };
  if (opened.length && !fixtureOptions.manualFirst) accept(1);
  return { engine, opened, edits, accept, reply, timing, tracks, picture, frame, advance, drawImage, strokeRect, decoders, chunks, clock, session, frames, channels, canvas };
}

it('matches simulated live track batches to their picture timestamps and resets on the next epoch', async () => {
  const f = fixture();
  const lane = f.opened[0].lanes[0];
  const start = monotonicUs();
  const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .5, height: .5 };
  f.timing(lane);
  f.tracks(lane, start + 50_000, [{ op: 'measured', id: 'box', box }]);
  f.tracks(lane, start + 100_000, [{ op: 'measured', id: 'box', box: { ...box, x: .5 } }]);
  await f.picture(lane, 1, { pts: start });
  f.frame();
  expect(f.strokeRect).not.toHaveBeenCalled();
  await f.picture(lane, 2, { pts: start + 50_000 });
  f.frame();
  // The track appears after the first picture, so it fades in from nothing at its first sample.
  expect(f.strokeRect).not.toHaveBeenCalled();
  await f.picture(lane, 3, { pts: start + 100_000 });
  f.frame();
  expect(f.strokeRect).toHaveBeenLastCalledWith(480, 135, 480, 270);
  f.timing(lane, 2);
  await f.picture(lane, 1, { epoch: 2, pts: start + 150_000 });
  f.frame();
  expect(f.drawImage).toHaveBeenCalledTimes(4);
  expect(f.strokeRect).toHaveBeenCalledTimes(1);
  f.engine.close();
});

it('gives the last picture a tile drew, no longer than 960 pixels, with the part it holds and when it was taken', async () => {
  const view = { x: 0.25, y: 0, w: 0.5, h: 1 };
  const f = fixture(undefined, true, undefined, { tile: { size: { width: 960, height: 1080 }, view, picture: { width: 1920, height: 1080 } } });
  f.canvas.width = 1920;
  f.canvas.height = 1080;
  const drawn: unknown[][] = [];
  vi.stubGlobal('OffscreenCanvas', class {
    constructor(readonly width: number, readonly height: number) {}
    getContext() { return { canvas: this, drawImage: (...what: unknown[]) => drawn.push(what) }; }
    transferToImageBitmap() { return { width: this.width, height: this.height }; }
  });
  expect(f.engine.lastPicture(0)).toBeNull();
  const lane = f.opened[0].lanes[0];
  f.timing(lane);
  await f.picture(lane);
  f.frame();
  const { lastDrawnAtMs } = f.engine.stats()[0];
  expect(f.engine.lastPicture(0)).toEqual({ bitmap: { width: 960, height: 540 }, view, atMs: lastDrawnAtMs });
  expect(drawn).toEqual([[f.canvas, 0, 0, 960, 540]]);
  f.engine.close();
});

it('still knows how old a picture the server had kept is after the connection is lost', async () => {
  const f = fixture();
  vi.stubGlobal('OffscreenCanvas', class {
    constructor(readonly width: number, readonly height: number) {}
    getContext() { return { canvas: this, drawImage() {} }; }
    transferToImageBitmap() { return {}; }
  });
  const lane = f.opened[0].lanes[0];
  f.timing(lane);
  await f.picture(lane, 1, { still: true, ageUs: 7_200_000_000 });
  f.frame();
  const { lastDrawnAtMs } = f.engine.stats()[0];
  f.opened[0].listener.disconnected('Lost');
  expect(f.engine.lastPicture(0)?.atMs).toBe(lastDrawnAtMs! - 7_200_000);
  f.engine.close();
});

it('asks for animation frames only while a view has a lane, and for one at a time', async () => {
  const f = fixture();
  let pending: FrameRequestCallback[] = [];
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => pending.push(callback));
  const frame = () => { const due = pending; pending = []; for (const callback of due) callback(performance.now()); };
  f.frame();
  frame();
  expect(pending).toHaveLength(1);
  f.engine.pause(0);
  frame();
  expect(pending).toHaveLength(0);
  // Resumed, it runs again; paused and resumed between two frames, still once a frame.
  f.engine.resume(0);
  f.engine.pause(0);
  f.engine.resume(0);
  expect(pending).toHaveLength(1);
  frame();
  expect(pending).toHaveLength(1);
  f.engine.setVisible(false);
  frame();
  expect(pending).toHaveLength(0);
  f.engine.setVisible(true);
  expect(pending).toHaveLength(1);
  f.engine.close();
});

it('works out no boxes for a view that draws none, until something draws them', async () => {
  const at = vi.spyOn(Overlays.prototype, 'at');
  const f = fixture();
  try {
    const [lane] = f.opened[0].lanes;
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
    f.engine.boxesChanged();
    await play(f, lane, 1);
    expect(at).not.toHaveBeenCalled();
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.engine.boxesChanged();
    await f.picture(lane, 2);
    f.frame();
    expect(at).toHaveBeenCalledOnce();
  } finally {
    setBoxSettings(DEFAULT_BOX_SETTINGS);
    f.engine.close();
  }
});

it('reports the time of the last picture drawn, and keeps it while paused', async () => {
  const f = fixture();
  const main = f.opened[0].lanes[0];
  expect(f.engine.stats()[0].lastPtsUs).toBeNull();
  const start = monotonicUs();
  f.timing(main);
  await f.picture(main, 1, { pts: start });
  f.frame();
  expect(f.engine.stats()[0].lastPtsUs).toBe(start);
  await f.picture(main, 2, { pts: start + 50_000 });
  f.frame();
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, lastPtsUs: start + 50_000 });
  f.engine.pause(0);
  expect(f.engine.stats()[0]).toMatchObject({ phase: 'paused', drawn: 2, lastPtsUs: start + 50_000 });
  f.engine.close();
});

it('keeps the seed after a reset key out of the overlay hold, which only live samples move', async () => {
  const f = fixture();
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 0, uncertaintyUs: 0 });
  const lane = f.opened[0].lanes[0];
  const box = { classCode: 2, confidence: 1, x: .25, y: .25, width: .2, height: .2 };
  const hold = () => f.engine.stats()[0].playoutDelayUs;
  f.timing(lane, 1, 100_000);
  const key = monotonicUs();
  await f.picture(lane, 1, { pts: key, reset: true });
  // The seed: two still tracks' last two samples, up to 1.6 s before the key.
  f.tracks(lane, key - 1_600_000, [{ op: 'measured', id: 'a', box }, { op: 'measured', id: 'b', box }]);
  f.tracks(lane, key - 600_000, [{ op: 'measured', id: 'a', box }, { op: 'measured', id: 'b', box }]);
  f.frame();
  for (let i = 2; i < 60; i++) {
    f.advance(50);
    await f.picture(lane, i, { pts: monotonicUs() });
  }
  expect(hold()).toBe(100_000);
  // A live sample 50 ms late moves it towards the detector period plus that lag.
  f.tracks(lane, monotonicUs() - 50_000, [{ op: 'measured', id: 'a', box }]);
  for (let i = 60; i < 100; i++) {
    f.advance(50);
    await f.picture(lane, i, { pts: monotonicUs() });
  }
  expect(hold()).toBe(150_000);
  f.engine.close();
});

it('keeps a lane’s tracks across restarts inside its epoch, and clears them at the server’s reset key', async () => {
  let failing = false;
  const f = fixture(undefined, true, undefined, { failDecode: () => failing });
  const lane = f.opened[0].lanes[0];
  const start = monotonicUs();
  // A parked car with one sample: only its history can draw it after a restart.
  setStillTracks([['car', start - 60_000_000]]);
  const drawn = () => f.engine.stats()[0].boxes.drawn;
  f.timing(lane);
  await f.picture(lane, 1, { pts: start, reset: true });
  f.tracks(lane, start, [{ op: 'measured', id: 'car', box: { classCode: 2, confidence: 1, x: .25, y: .25, width: .2, height: .2 } }]);
  const counts: number[] = [];
  const show = async (sequence: number, ms: number, options: { key?: boolean; reset?: boolean } = {}) => {
    await f.picture(lane, sequence, { pts: start + ms * 1_000, ...options });
    f.frame();
    counts.push(drawn());
  };
  try {
    await show(2, 50);
    // A sequence gap: the decoder starts again at the next key picture.
    await show(4, 100, { key: true });
    // The clock realigned.
    f.opened[0].listener.realign!();
    await show(5, 150, { key: true });
    // A decoder error, recovered at the next key picture.
    failing = true;
    await f.picture(lane, 6, { pts: start + 200_000, key: false });
    failing = false;
    await show(7, 250, { key: true });
    expect(f.engine.stats()[0].decoderErrors).toBe(1);
    // The server's reset key starts the history again: its seed would follow it.
    await show(8, 300, { key: true, reset: true });
    expect(f.drawImage).toHaveBeenCalledTimes(6);
    expect(counts).toEqual([1, 1, 1, 1, 0]);
  } finally {
    setStillTracks([]);
    f.engine.close();
  }
});

it('does not step down when a view pauses for four seconds', async () => {
  const f = fixture();
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main);
  f.frame();
  f.engine.pause(0);
  expect(f.engine.visibleViewCount).toBe(0);
  f.accept();
  f.advance(4_000);
  f.engine.resume(0);
  const resumed = f.edits.at(-1)!.lanes[0];
  f.accept();
  f.timing(resumed);
  await f.picture(resumed, 1, { key: false });
  await f.picture(resumed, 2, { key: true });
  f.frame();
  expect(f.edits.every(({ lanes }) => lanes.every(({ stream }) => stream === 'main'))).toBe(true);
  expect(f.engine.stats()[0].drawn).toBe(2);
  f.engine.close();
});

it('starts a hidden live view without opening a channel', () => {
  const f = fixture(undefined, false);
  expect(f.opened).toHaveLength(0);
  expect(f.engine.visibleViewCount).toBe(0);
  f.engine.setVisible(true);
  expect(f.opened).toHaveLength(1);
  expect(f.engine.visibleViewCount).toBe(1);
  f.engine.close();
});

it('does not subscribe a zero-size tile until layout, and omits it when collapsed', () => {
  const f = fixture({ width: 0, height: 0 });
  expect(f.opened).toHaveLength(0);
  expect(f.engine.visibleViewCount).toBe(0);
  f.engine.resize(0, { width: 400, height: 225 });
  expect(f.opened[0].lanes).toHaveLength(1);
  expect(f.engine.visibleViewCount).toBe(1);
  f.accept(1);
  f.engine.resize(0, { width: 0, height: 0 });
  expect(f.edits.at(-1)?.lanes).toEqual([]);
  expect(f.engine.visibleViewCount).toBe(0);
  f.engine.close();
});

it('does not step up when a pressure-limited view spends fifteen seconds hidden', async () => {
  const f = fixture();
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main);
  f.frame();
  for (let i = 0; i < 9; i++) f.advance(1_000);
  const sub = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
  expect(sub).toBeDefined();
  f.accept();
  f.timing(sub);
  await f.picture(sub);
  f.frame();
  f.accept();
  f.engine.setVisible(false);
  f.accept();
  f.advance(15_000);
  f.engine.setVisible(true);
  const resumed = f.edits.at(-1)!.lanes[0];
  f.accept();
  expect(resumed.stream).toBe('sub');
  f.timing(resumed);
  await f.picture(resumed);
  f.advance(1_000);
  expect(f.edits.at(-1)!.lanes.map(({ stream }) => stream)).toEqual(['sub']);
  f.engine.close();
});

it.each([5_000, 40_000, 70_000, null])('keeps true delay after a forced sub-to-main handoff with first-picture age %s', async (age) => {
  const f = fixture(undefined, true, 30_000, { measurement: 'draws', profile: 'sub' });
  const estimate = { offsetUs: 80_000, rttUs: 100, uncertaintyUs: 50 };
  f.clock.mockReturnValue(estimate);
  const [sub] = f.opened[0].lanes;
  f.timing(sub);
  await f.picture(sub, 1, { pts: monotonicUs() + estimate.offsetUs });
  f.engine.measure();
  f.engine.select(0, 'main');
  const main = f.edits.at(-1)!.lanes.find((lane) => lane.stream === 'main')!;
  f.accept();
  f.timing(main);
  const before = f.engine.stats()[0];
  await f.picture(main, 1, { key: false });
  expect(f.engine.stats()[0]).toMatchObject({ received: before.received + 1, excluded: before.excluded + 1, dropped: before.dropped });
  vi.advanceTimersByTime(3_000);
  if (age === null) f.clock.mockReturnValue(null);
  await f.picture(main, 2, { key: true, pts: monotonicUs() + estimate.offsetUs - (age ?? 5_000) });
  if (age === 5_000) {
    expect(f.engine.stats()[0].profile).toBe('sub');
    vi.advanceTimersByTime(24);
    expect(f.engine.stats()[0].profile).toBe('sub');
    vi.advanceTimersByTime(1);
  }
  expect(f.engine.stats()[0].profile).toBe('main');
  expect(f.engine.measure().samples[0].map(({ delayUs }) => delayUs)).toEqual([age === null ? null : Math.max(age, 30_000)]);
  expect(f.engine.stats()[0].late).toBe(age === 70_000 ? 1 : 0);
  f.accept();
  f.clock.mockReturnValue(estimate);
  const pressure = vi.spyOn(DecoderPressure.prototype, 'observe');
  // The first five seconds on the screen don't count.
  vi.advanceTimersByTime(5_000);
  await f.picture(main, 3, { pts: monotonicUs() + estimate.offsetUs - 10_000 });
  vi.advanceTimersByTime(20);
  f.frame();
  expect(f.engine.measure().samples[0].map(({ delayUs }) => delayUs)).toEqual([30_000]);
  expect(pressure).toHaveBeenCalled();
  expect(pressure.mock.lastCall?.[2]).toBe(age === 70_000 ? 1 : 0);
  f.engine.close();
});

it('clamps an overlapping cutover only until true timestamps overtake the last draw', async () => {
  const f = fixture(undefined, true, 30_000, { measurement: 'draws', profile: 'sub' });
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [sub] = f.opened[0].lanes;
  f.timing(sub);
  await f.picture(sub);
  f.engine.select(0, 'main');
  const main = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'main')!;
  f.accept();
  f.timing(main);
  vi.advanceTimersByTime(2_950);
  const prior = monotonicUs();
  await f.picture(sub, 2, { pts: prior });
  vi.advanceTimersByTime(50);
  f.engine.measure();
  const before = f.engine.stats()[0];
  await f.picture(main, 1, { pts: prior - 500_000 });
  expect(f.engine.stats()[0].profile).toBe('sub');
  expect(f.engine.stats()[0].excluded).toBe(before.excluded + 1);
  await f.picture(main, 2, { pts: prior - 10_000 });
  expect(f.engine.stats()[0].profile).toBe('main');
  expect(f.engine.measure().samples[0][0].delayUs).toBe(50_000);
  vi.advanceTimersByTime(50);
  await f.picture(main, 3, { pts: monotonicUs() - 35_000 });
  expect(f.engine.measure().samples[0][0].delayUs).toBe(35_000);
  f.engine.close();
});

it('waits for the next key on the same lane after a decoder failure', async () => {
  const f = fixture();
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main);
  f.decoders[0].error(new DOMException('Decode failed'));
  f.advance(50);
  await f.picture(main, 2);
  expect(f.chunks).toHaveLength(1);
  f.advance(50);
  await f.picture(main, 3, { key: true });
  expect(f.decoders).toHaveLength(2);
  expect(f.chunks).toHaveLength(2);
  expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', drawn: 2, decoderErrors: 1 });
  expect(f.edits).toEqual([]);
  f.engine.close();
});

it('preserves reconnect backoff through a quiet connection and resets it after five healthy seconds', async () => {
  const f = fixture();
  const disconnect = () => f.opened.at(-1)!.listener.disconnected('Lost');
  disconnect();
  f.advance(125);
  expect(f.opened).toHaveLength(2);
  f.accept(1);
  f.advance(5_100);
  const late = f.opened[1].lanes[0];
  f.timing(late);
  await f.picture(late);
  disconnect();
  f.engine.resize(0, { width: 960, height: 540 });
  f.advance(249);
  expect(f.opened).toHaveLength(2);
  f.advance(1);
  expect(f.opened).toHaveLength(3);
  f.accept(1);
  const main = f.opened[2].lanes[0];
  f.timing(main);
  await f.picture(main);
  for (let i = 2; i <= 11; i++) {
    f.advance(500);
    await f.picture(main, i);
  }
  disconnect();
  f.advance(124);
  expect(f.opened).toHaveLength(3);
  f.advance(1);
  expect(f.opened).toHaveLength(4);
  f.engine.close();
});

it.each(['forbidden'] as const)('retires a %s lane across disconnects', (reason) => {
  const f = fixture();
  f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason });
  f.opened[0].listener.disconnected('Lost');
  f.advance(20_000);
  expect(f.opened).toHaveLength(1);
  expect(f.engine.stats()[0].status).toContain(reason);
  f.engine.close();
});

it.each([
  ['disabled', 'This camera was disabled.'],
  ['removed', 'This camera was removed.'],
] as const)('stops for good when the camera is %s, and says so in words', (reason, words) => {
  const f = fixture();
  f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason });
  f.opened[0].listener.disconnected('Lost');
  f.advance(20_000);
  expect(f.opened).toHaveLength(1);
  expect(f.engine.stats()[0]).toMatchObject({ phase: 'stopped', heldBy: reason, status: words });
  f.engine.close();
});

it('scores server-timestamp delay at the 65 ms boundary', async () => {
  const f = fixture();
  f.clock.mockReturnValue({ offsetUs: 2_000, rttUs: 1, uncertaintyUs: 1 });
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main, 1, { pts: monotonicUs() + 2_000 - 65_000 });
  f.frame();
  expect(f.engine.stats()[0]).toMatchObject({ received: 1, scoredDrawn: 1, late: 0 });
  f.advance(50);
  await f.picture(main, 2, { pts: monotonicUs() + 2_000 - 65_001 });
  f.frame();
  expect(f.engine.stats()[0]).toMatchObject({ received: 2, scoredDrawn: 2, late: 1 });
  f.engine.close();
});

it.each(['animation', 'pause', 'resize', 'fallback'] as const)('cancels a superseded deadline after %s', async (action) => {
  const f = fixture(undefined, true, 60_000);
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main);
  vi.advanceTimersByTime(50);
  if (action === 'animation') setTimeout(() => {
    f.clock.mockReturnValue({ offsetUs: 1_000, rttUs: 1, uncertaintyUs: 1 });
    f.frame();
  }, 59);
  await f.picture(main, 2);
  expect(vi.getTimerCount()).toBe(action === 'animation' ? 2 : 1);
  if (action === 'pause') f.engine.pause(0);
  else if (action === 'resize') f.engine.resize(0, { width: 0, height: 0 });
  else if (action === 'fallback') f.reply({ type: 'closed', lane: main.lane, reason: 'unsupported' });
  else {
    vi.advanceTimersToNextTimer();
    expect(f.engine.stats()[0].drawn).toBe(2);
  }
  expect(vi.getTimerCount()).toBe(0);
  f.engine.close();
});

it('wakes for a queued picture without waiting for the animation callback', async () => {
  const f = fixture(undefined, true, 60_000);
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const main = f.opened[0].lanes[0];
  f.timing(main);
  await f.picture(main);
  vi.advanceTimersByTime(50);
  await f.picture(main, 2);
  vi.advanceTimersByTime(59);
  expect(f.engine.stats()[0].drawn).toBe(1);
  vi.advanceTimersByTime(1);
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, late: 0, playoutDelayUs: 60_000 });
  f.engine.close();
});

it('draws a sole ready picture 25 ms past its due time without a refresh callback', async () => {
  const f = fixture(undefined, true, 30_000);
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const lane = f.opened[0].lanes[0];
  f.timing(lane);
  await f.picture(lane);
  vi.advanceTimersByTime(100);
  await f.picture(lane, 2, { pts: monotonicUs() - 55_000 });
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, late: 0 });
  expect(vi.getTimerCount()).toBe(0);
  f.engine.close();
});

it.each([
  { hold: 15_000, age: 40_000, spacing: 25_000, skipped: 0 },
  { hold: 15_000, age: 70_000, spacing: 25_000, skipped: 1 },
  { hold: 100_000, age: 115_000, spacing: 10_000, skipped: 0 },
])('applies the absolute draw budget and hold tolerance at $hold us', async ({ hold, age, spacing, skipped }) => {
  const f = fixture(undefined, true, hold, { measurement: 'draws' });
  try {
    const clock = { offsetUs: 0, rttUs: 1, uncertaintyUs: 1 };
    f.clock.mockReturnValue(clock);
    const [lane] = f.opened[0].lanes;
    f.timing(lane);
    await f.picture(lane);
    f.engine.measure();
    const first = monotonicUs() + 50_000;
    await f.picture(lane, 2, { pts: first });
    await f.picture(lane, 3, { pts: first + spacing });
    f.clock.mockReturnValue({ ...clock, offsetUs: 50_000 + age });
    f.frame();
    const { stats, samples } = f.engine.measure();
    expect(stats[0].dropped).toBe(skipped);
    expect(samples[0].map(({ delayUs }) => delayUs)).toEqual([age - skipped * spacing]);
  } finally { f.engine.close(); }
});

it.each([false, true])('classifies three boundary pictures by the 65 ms budget with decoder output deferred=%s', async (deferred) => {
  let defer = false;
  const f = fixture(undefined, true, 30_000, { measurement: 'draws', deferOutput: () => defer });
  try {
    const clock = { offsetUs: 0, rttUs: 1, uncertaintyUs: 1 };
    f.clock.mockReturnValue(clock);
    const [lane] = f.opened[0].lanes;
    f.timing(lane);
    await f.picture(lane);
    f.engine.measure();
    defer = deferred;
    const start = monotonicUs();
    await f.picture(lane, 2, { pts: start + 10_000 });
    await f.picture(lane, 3, { pts: start + 20_000 });
    await f.picture(lane, 4, { pts: start + 30_000 });
    f.clock.mockReturnValue({ ...clock, offsetUs: 80_000 });
    if (deferred) expect(f.engine.stats()[0]).toMatchObject({ decodeQueue: 3, decodedBytes: 0 });
    expect(f.engine.measure().pictures[0]).toMatchObject({ received: 3, drawn: 0, dropped: 0, excluded: 0, inFlight: 2, overdue: 1 });
    expect(f.engine.measure().pictures[0]).toMatchObject({ received: 0, inFlight: 0, overdue: 0 });
  } finally { f.engine.close(); }
});

it('records only in-window drawings, drops and exclusions, and publishes earlier dispositions separately', async () => {
  const f = fixture(undefined, true, 30_000, { measurement: 'draws' });
  try {
    const clock = { offsetUs: 0, rttUs: 1, uncertaintyUs: 1 };
    f.clock.mockReturnValue(clock);
    const [lane] = f.opened[0].lanes;
    f.timing(lane);
    await f.picture(lane, 2);
    await f.picture(lane, 3, { key: true });
    const start = monotonicUs();
    await f.picture(lane, 4, { pts: start + 10_000 });
    await f.picture(lane, 5, { pts: start + 30_000 });
    expect(f.engine.measure().pictures[0]).toMatchObject({ received: 4, drawn: 1, excluded: 1, inFlight: 2 });

    await f.picture(lane, 6, { pts: start + 110_000 });
    await f.picture(lane, 7, { pts: start + 140_000 });
    f.clock.mockReturnValue({ ...clock, offsetUs: 60_000 });
    f.frame();
    f.clock.mockReturnValue({ ...clock, offsetUs: 190_000 });
    f.frame();
    const measured = f.engine.measure();
    expect(measured.pictures[0]).toEqual({ received: 2, drawn: 1, dropped: 1, excluded: 0, inFlight: 0, overdue: 0,
      carriedIn: { drawn: 1, dropped: 1 } });
    expect(measured.samples[0].map(({ receipt }) => receipt)).toEqual([3, 6]);
  } finally { f.engine.close(); }
});

it('arms an immediate wake for another tile that became due during a clock adjustment', async () => {
  const f = fixture(undefined, true, 30_000, { views: 2 });
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [left, right] = f.opened[0].lanes;
  for (const lane of [left, right]) {
    f.timing(lane);
    await f.picture(lane);
  }
  vi.advanceTimersByTime(50);
  await f.picture(left, 2);
  await f.picture(right, 2, { pts: monotonicUs() + 2_000 });
  f.clock.mockReturnValue({ offsetUs: 34_000, rttUs: 1, uncertaintyUs: 1 });
  f.engine.pause(0);
  expect(vi.getTimerCount()).toBe(1);
  vi.advanceTimersByTime(1);
  expect(f.engine.stats().map(({ drawn }) => drawn)).toEqual([1, 2]);
  expect(vi.getTimerCount()).toBe(0);
  f.engine.close();
});

it('keeps an incoming handoff deadline when another tile pauses', async () => {
  const f = fixture(undefined, true, 30_000, { views: 2 });
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [main] = f.opened[0].lanes;
  f.timing(main);
  await f.picture(main);
  f.engine.select(0, 'sub');
  const incoming = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
  f.accept();
  f.timing(incoming);
  await f.picture(incoming, 1, { pts: monotonicUs() + 30_000 });
  f.engine.pause(1);
  vi.advanceTimersByTime(60);
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, profile: 'sub' });
  f.engine.close();
});

it('cancels the deadline armed for a rejected replacement', async () => {
  const f = fixture(undefined, true, 30_000);
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [main] = f.opened[0].lanes;
  f.timing(main);
  await f.picture(main);
  f.engine.select(0, 'sub');
  const pending = f.edits.at(-1)!;
  const incoming = pending.lanes.find(({ stream }) => stream === 'sub')!;
  f.timing(incoming);
  await f.picture(incoming, 1, { pts: monotonicUs() + 30_000 });
  expect(vi.getTimerCount()).toBe(1);
  f.reply({ type: 'rejected', request: pending.request, error: { code: 'invalid_value', message: 'Rejected replacement' } });
  expect(vi.getTimerCount()).toBe(0);
  f.engine.close();
});

it('does not wake for a picture discarded by the decoded budget', async () => {
  const f = fixture(undefined, true, 30_000);
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [lane] = f.opened[0].lanes;
  f.timing(lane);
  await f.picture(lane);
  vi.advanceTimersByTime(50);
  vi.spyOn(LiveDecodedPool.prototype, 'reserve').mockReturnValue(false);
  await f.picture(lane, 2);
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 1, dropped: 1 });
  expect(vi.getTimerCount()).toBe(0);
  f.engine.close();
});

it('reserves two main pictures for the twelfth 10-bit tile while its sub stream is still displayed', async () => {
  const f = fixture(undefined, true, 100_000, { views: 12, lastProfile: 'sub' });
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const bytes = 24_883_200;
  const initial = f.opened[0].lanes;
  for (const lane of initial) {
    f.timing(lane);
    await f.picture(lane, 1, { bytes: lane.stream === 'main' ? bytes : 460_800 });
  }
  expect(f.engine.stats()[11].profile).toBe('sub');
  f.engine.select(11, 'main');
  const main = f.edits.at(-1)!.lanes.find(({ camera_id, stream }) => camera_id === initial[11].camera_id && stream === 'main')!;
  f.accept();
  f.timing(main);
  await f.picture(main, 1, { pts: monotonicUs() + 60_000, bytes });
  await f.picture(main, 2, { pts: monotonicUs() + 110_000, bytes });
  expect(f.engine.stats()[11]).toMatchObject({ profile: 'sub', decodedBytes: 2 * bytes });
  expect(liveDecodedPool.capacity).toBe(24 * bytes);
  f.engine.close();
  expect(liveDecodedPool.capacity).toBe(512 * 1024 * 1024);
});

it('marks draw end, clears the mark, and stamps the ingress delay and callback source', async () => {
  const f = fixture(undefined, true, 30_000, { measurement: 'presentation' });
  const mark = vi.spyOn(performance, 'mark');
  const clear = vi.spyOn(performance, 'clearMarks');
  f.clock.mockReturnValue({ offsetUs: 2_000, rttUs: 1, uncertaintyUs: 1 });
  const [lane] = f.opened[0].lanes;
  f.timing(lane);
  const serverNow = monotonicUs() + 2_000;
  await f.picture(lane, 1, { pts: serverNow - 12_000, arrival: serverNow - 7_000 });
  expect(mark).toHaveBeenCalledWith('sw-draw:0:1:12000', { startTime: performance.now() });
  expect(clear).toHaveBeenCalledWith('sw-draw:0:1:12000');
  expect(mark.mock.invocationCallOrder[0]).toBeLessThan(clear.mock.invocationCallOrder[0]);
  expect(f.engine.measure().samples[0]).toMatchObject([{ source: 'ready', delayUs: 12_000, ingressDelayUs: 7_000 }]);
  f.engine.close();
});

it('re-arms an animation-cancelled deadline for a second tile later in the same frame interval', async () => {
  const f = fixture(undefined, true, 30_000, { views: 2, measurement: 'ticks' });
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const [left, right] = f.opened[0].lanes;
  for (const lane of [left, right]) {
    f.timing(lane);
    await f.picture(lane);
  }
  f.engine.measure();
  vi.advanceTimersByTime(50);
  await f.picture(left, 2);
  await f.picture(right, 2, { pts: monotonicUs() + 10_000 });
  vi.advanceTimersByTime(29);
  f.clock.mockReturnValue({ offsetUs: 1_000, rttUs: 1, uncertaintyUs: 1 });
  f.frame();
  expect(f.engine.stats().map(({ drawn }) => drawn)).toEqual([2, 1]);
  expect(vi.getTimerCount()).toBe(1);
  vi.advanceTimersToNextTimer();
  expect(f.engine.stats().map(({ drawn }) => drawn)).toEqual([2, 2]);
  expect(f.engine.measure().samples.map((samples) => samples.map(({ source }) => source))).toEqual([['animation'], ['deadline']]);
  f.engine.close();
});

it.each([
  { views: 1, share: '128 MiB' },
  { views: 6, share: 'a sixth of 512 MiB' },
])('never holds 4K30 pictures for boxes past what the view’s $share of decoded memory carries', async ({ views }) => {
  const f = fixture(undefined, true, undefined, { views });
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const lanes = f.opened[0].lanes;
    // A slow detector: the boxes need half a second, so the hold heads for its 0.4 s cap.
    for (const lane of lanes) f.timing(lane, 1, 500_000);
    const bytes = 3840 * 2160 * 1.5;
    const perSecond: number[] = [];
    let sequence = 0;
    for (let second = 0; second < 7; second++) {
      const before = f.engine.stats()[0].drawn;
      for (let n = 0; n < 30; n++) {
        sequence++;
        for (const lane of lanes) await f.picture(lane, sequence, { bytes });
        f.advance(n % 3 === 2 ? 34 : 33);
      }
      perSecond.push(f.engine.stats()[0].drawn - before);
    }
    // Presentation keeps advancing every second: no queued picture is pushed out before it is due.
    expect(Math.min(...perSecond)).toBeGreaterThanOrEqual(25);
    const { boxHold } = f.engine.stats()[0];
    expect(boxHold.us).toBeGreaterThan(0);
    expect(boxHold.us).toBeLessThan(400_000);
    // Holding less than the boxes need is a shortfall like any other: the view says its boxes are behind.
    expect(boxHold.behindUs).toBe(500_000);
  } finally { f.engine.close(); }
});

describe('the hold fits what the view can really hold, at its real cadence', () => {
  /** Plays `seconds` of 4K pictures at `fps` against a detector needing half a second; the pictures drawn each second. */
  async function play(f: ReturnType<typeof fixture>, fps: number, seconds: number, start = 0, during?: (second: number) => void) {
    const lane = f.opened[0].lanes[0];
    const steps = Array.from({ length: fps }, (_, n) => Math.floor((n + 1) * 1000 / fps) - Math.floor(n * 1000 / fps));
    const perSecond: number[] = [];
    let sequence = start;
    for (let second = 0; second < seconds; second++) {
      during?.(second);
      const before = f.engine.stats()[0].drawn;
      for (const ms of steps) {
        await f.picture(lane, ++sequence, { bytes: 3840 * 2160 * 1.5 });
        f.advance(ms);
      }
      perSecond.push(f.engine.stats()[0].drawn - before);
    }
    return { perSecond, sequence };
  }

  it('keeps presenting a 4K30 view while four recorded views hold the rest of decoded memory', async () => {
    const f = fixture();
    const archives: { budget: { retained: number; reserve(bytes: number): boolean; release(bytes: number): void }; close(): void }[] = [];
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      f.timing(f.opened[0].lanes[0], 1, 500_000);
      // The first second sets the picture size; then four recorded views each take all the decoded memory they can.
      const { perSecond, sequence } = await play(f, 30, 1, 0);
      for (let n = 0; n < 4; n++) {
        const view = liveDecodedPool.archiveView((limit) => { while (view.budget.retained > limit) view.budget.release(12 * 1024 * 1024); });
        while (view.budget.reserve(12 * 1024 * 1024)) { /* Fill. */ }
        archives.push(view);
      }
      const rest = await play(f, 30, 6, sequence);
      // Presentation keeps advancing: no second without pictures drawn.
      expect(Math.min(...perSecond, ...rest.perSecond)).toBeGreaterThanOrEqual(25);
      const { boxHold } = f.engine.stats()[0];
      // The view holds what its queue can take, and says its boxes are behind.
      expect(boxHold.us).toBeLessThan(100_000);
      expect(boxHold.behindUs).toBe(500_000);
    } finally {
      for (const view of archives) { view.budget.release(view.budget.retained); view.close(); }
      f.engine.close();
    }
  });

  it('keeps presenting a lone 4K120 view: the hold counts its real 8.3 ms picture interval', async () => {
    const f = fixture();
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      f.timing(f.opened[0].lanes[0], 1, 500_000);
      const { perSecond } = await play(f, 120, 7);
      expect(Math.min(...perSecond)).toBeGreaterThanOrEqual(100);
      const { boxHold } = f.engine.stats()[0];
      expect(boxHold.us).toBeGreaterThan(0);
      expect(boxHold.us).toBeLessThan(60_000);
    } finally { f.engine.close(); }
  });
});

describe('Timing belongs to its lane until it takes over', () => {
  /** Plays `ms` of pictures on `lane`, one every 50 ms, from `sequence`; returns the next sequence. */
  async function play(f: Fixture, lane: Lane, sequence: number, ms: number) {
    for (let t = 0; t < ms; t += 50) {
      f.advance(50);
      await f.picture(lane, sequence++, { pts: monotonicUs() });
    }
    return sequence;
  }
  const hold = (f: Fixture) => f.engine.stats()[0].boxHold;

  it('leaves the displayed lane’s hold as it was when a switch to an unaligned stream is cancelled', async () => {
    const f = fixture();
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [main] = f.opened[0].lanes;
      f.timing(main, 1, 100_000);
      let sequence = await play(f, main, 1, 3_000);
      expect(hold(f)).toMatchObject({ us: 100_000, targetUs: 100_000, neededUs: 100_000 });
      f.engine.select(0, 'sub');
      f.accept();
      const sub = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
      // The sub stream is not aligned to analysis: its Timing has no period.
      f.timing(sub, 1, 0);
      expect(hold(f)).toMatchObject({ us: 100_000, targetUs: 100_000, neededUs: 100_000 });
      // Cancelled before sub shows a picture: main plays on, held as before.
      f.engine.select(0, 'main');
      f.accept();
      sequence = await play(f, main, sequence, 2_000);
      expect(f.engine.stats()[0].profile).toBe('main');
      expect(hold(f)).toMatchObject({ us: 100_000, targetUs: 100_000, neededUs: 100_000 });
      // And main's own lags still move it.
      f.tracks(main, monotonicUs() - 60_000, [{ op: 'measured', id: 'a', box: { classCode: 2, confidence: 1, x: .2, y: .2, width: .2, height: .2 } }]);
      await play(f, main, sequence, 1_000);
      expect(hold(f).neededUs).toBe(160_000);
    } finally { f.engine.close(); }
  });

  it('leaves an unaligned view unheld when a switch to an aligned stream is cancelled', async () => {
    const f = fixture(undefined, true, undefined, { profile: 'sub' });
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [sub] = f.opened[0].lanes;
      f.timing(sub, 1, 0);
      let sequence = await play(f, sub, 1, 2_000);
      expect(hold(f)).toMatchObject({ us: 0, targetUs: 0, neededUs: 0 });
      f.engine.select(0, 'main');
      f.accept();
      const main = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'main')!;
      f.timing(main, 1, 100_000);
      expect(hold(f)).toMatchObject({ us: 0, targetUs: 0, neededUs: 0 });
      f.engine.select(0, 'sub');
      f.accept();
      sequence = await play(f, sub, sequence, 2_000);
      expect(f.engine.stats()[0].profile).toBe('sub');
      expect(hold(f)).toMatchObject({ us: 0, targetUs: 0, neededUs: 0 });
    } finally { f.engine.close(); }
  });

  it('takes the incoming lane’s Timing at handover and moves from where the hold was, never a jump', async () => {
    const f = fixture();
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [main] = f.opened[0].lanes;
      f.timing(main, 1, 100_000);
      const sequence = await play(f, main, 1, 3_000);
      f.engine.select(0, 'sub');
      f.accept();
      const sub = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
      f.timing(sub, 1, 0);
      let subSequence = 1;
      for (let n = 0; n < 40 && f.engine.stats()[0].profile !== 'sub'; n++) {
        f.advance(50);
        await f.picture(main, sequence + n, { pts: monotonicUs() });
        await f.picture(sub, subSequence++, { pts: monotonicUs() });
      }
      expect(f.engine.stats()[0].profile).toBe('sub');
      const at = hold(f);
      expect(at).toMatchObject({ targetUs: 0, neededUs: 0 });
      expect(at.us).toBeGreaterThan(80_000);
      // Then it falls at 150 ms a second.
      await play(f, sub, subSequence, 300);
      expect(hold(f).us).toBeGreaterThan(at.us - 50_000);
      expect(hold(f).us).toBeLessThan(at.us);
    } finally { f.engine.close(); }
  });
});

it('never says a parked car’s boxes are behind across the server’s five-second refresh of it', async () => {
  const f = fixture();
  const start = monotonicUs();
  // The mirror says the car has not moved for a minute.
  setStillTracks([['car', start - 60_000_000]]);
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    f.timing(lane, 1, 100_000);
    const box = { classCode: 2, confidence: 1, x: .25, y: .25, width: .2, height: .2 };
    const behind: (number | null)[] = [];
    let sequence = 1;
    await f.picture(lane, sequence++, { pts: start });
    f.frame();
    // A quiet scene: the server measures the parked car again every five seconds, and nothing else moves.
    for (let ms = 0; ms < 12_000; ms += 50) {
      if (ms % 5_000 === 0) f.tracks(lane, monotonicUs() - 40_000, [{ op: 'measured', id: 'car', box }]);
      f.advance(50);
      await f.picture(lane, sequence++, { pts: monotonicUs() });
      behind.push(f.engine.stats()[0].boxHold.behindUs);
    }
    expect(f.engine.stats()[0].boxes.drawn).toBe(1);
    expect(behind.filter((value) => value !== null)).toEqual([]);
  } finally {
    setStillTracks([]);
    f.engine.close();
  }
});

it('counts the second over the cap again after a Timing dips under it, with no picture between', async () => {
  const f = fixture();
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    const behind = () => f.engine.stats()[0].boxHold.behindUs;
    // The boxes need 0.5 s, past the 0.4 s cap, for 0.9 s of pictures.
    f.timing(lane, 1, 500_000);
    for (let n = 1; n <= 18; n++) {
      await f.picture(lane, n, { pts: monotonicUs() });
      f.advance(50);
    }
    expect(behind()).toBeNull();
    // Two new epochs before the decoder gives another picture: the need dips to 0.1 s, then is back at 0.5 s.
    f.timing(lane, 2, 100_000);
    f.timing(lane, 3, 500_000);
    f.advance(200);
    // Past the cap again for 0.2 s only, not 1.1 s.
    expect(behind()).toBeNull();
    f.advance(900);
    expect(behind()).toBe(500_000);
  } finally { f.engine.close(); }
});

it('says nothing of boxes behind while a view is paused, and counts its second again from the next picture', async () => {
  const f = fixture();
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    const box = { classCode: 2, confidence: 1, x: .25, y: .25, width: .2, height: .2 };
    const behind = () => f.engine.stats()[0].boxHold.behindUs;
    f.timing(lane, 1, 100_000);
    let sequence = 1;
    await f.picture(lane, sequence++, { pts: monotonicUs() });
    f.frame();
    // Every record half a second late: the boxes need 0.6 s.
    for (let n = 0; n < 8; n++) f.tracks(lane, monotonicUs() - 500_000, [{ op: 'measured', id: 'a', box }]);
    expect(behind()).toBeNull();
    f.advance(500);
    // Paused (out of view, or recorded footage on screen): nothing presented, nothing to say.
    f.engine.pause(0);
    f.advance(2_000);
    expect(behind()).toBeNull();
    f.engine.resume(0);
    f.accept();
    const [resumed] = f.edits.at(-1)?.lanes ?? f.opened.at(-1)!.lanes;
    f.timing(resumed, 2, 100_000);
    await f.picture(resumed, 1, { pts: monotonicUs(), epoch: 2 });
    f.frame();
    for (let n = 0; n < 8; n++) f.tracks(resumed, monotonicUs() - 500_000, [{ op: 'measured', id: 'a', box }], 2);
    expect(behind()).toBeNull();
    for (let n = 2; n < 12; n++) {
      f.advance(50);
      await f.picture(resumed, n, { pts: monotonicUs(), epoch: 2 });
    }
    expect(behind()).toBeNull();
    for (let n = 12; n < 24; n++) {
      f.advance(50);
      await f.picture(resumed, n, { pts: monotonicUs(), epoch: 2 });
    }
    expect(behind()).toBe(600_000);
  } finally { f.engine.close(); }
});

/** Canvases a tile copies its picture onto (`OffscreenCanvas`, which tests have none of): each copy's draws. */
function canvasCopies() {
  const copies: { width: number; height: number; drawImage: ReturnType<typeof vi.fn> }[] = [];
  vi.stubGlobal('OffscreenCanvas', class {
    constructor(readonly width: number, readonly height: number) {}
    getContext() {
      const context = { canvas: this, drawImage: vi.fn(), fillRect() {}, getImageData: () => ({ data: new Uint8ClampedArray(4) }) };
      copies.push({ width: this.width, height: this.height, drawImage: context.drawImage });
      return context;
    }
  });
  return copies;
}

describe('a stalled view never shows boxes the settings no longer allow', () => {
  afterEach(() => setBoxSettings(DEFAULT_BOX_SETTINGS));

  /** A view whose last picture has a box on it, and then no more pictures: a grid tile, or the camera view. */
  async function stalledTile(keepPicture = false) {
    canvasCopies();
    const f = fixture(undefined, true, undefined, { keepPicture });
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    const start = monotonicUs();
    const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .5, height: .5 };
    f.timing(lane);
    f.tracks(lane, start, [{ op: 'measured', id: 'walker', box }]);
    await f.picture(lane, 1, { pts: start });
    f.frame();
    f.tracks(lane, start + 50_000, [{ op: 'measured', id: 'walker', box }]);
    await f.picture(lane, 2, { pts: start + 50_000 });
    f.advance(50);
    expect(f.engine.stats()[0].boxes.drawn).toBe(1);
    return f;
  }

  it('draws the last picture again without its boxes when boxes are turned off elsewhere', async () => {
    const f = await stalledTile();
    try {
      const painted = f.drawImage.mock.calls.length;
      const stroked = f.strokeRect.mock.calls.length;
      // Turned off in another tab: the page sends the settings, and the worker tells the engine.
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
      f.engine.boxesChanged();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked);
      expect(f.engine.stats()[0].boxes.drawn).toBe(0);
      expect(f.engine.probe(0)?.boxes).toEqual([]);
      // And on again: the same picture with its box.
      setBoxSettings(DEFAULT_BOX_SETTINGS);
      f.engine.boxesChanged();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 2);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked + 1);
    } finally { f.engine.close(); }
  });

  it('draws the camera view’s picture alone before the pool takes back the picture its boxes were drawn on', async () => {
    const f = await stalledTile(true);
    const other = liveDecodedPool.lane();
    try {
      f.engine.pause(0);
      const painted = f.drawImage.mock.calls.length;
      const stroked = f.strokeRect.mock.calls.length;
      // A shown view needs the room: the hidden view's kept picture goes, its canvas left with no boxes on it.
      other.pictureSize(300 * 1024 * 1024);
      other.show(true);
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked);
      expect(f.engine.probe(0)?.boxes).toEqual([]);
    } finally {
      other.show(false);
      f.engine.close();
    }
  });
});

describe('a tile keeps no decoded picture for its boxes, so its hold has a view’s whole room', () => {
  afterEach(() => setBoxSettings(DEFAULT_BOX_SETTINGS));
  const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .5, height: .5 };

  it('gives six 4K tiles at 20 pictures a second a 0.2 s room, boxes drawn or not', async () => {
    canvasCopies();
    const f = fixture(undefined, true, undefined, { views: 6 });
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const lanes = f.opened[0].lanes;
      // The boxes need half a second: the hold heads for what the room allows.
      for (const lane of lanes) f.timing(lane, 1, 500_000);
      const bytes = 3840 * 2160 * 1.5;
      let sequence = 0;
      const play = async (pictures: number) => {
        for (let n = 0; n < pictures; n++) {
          sequence++;
          for (const lane of lanes) {
            f.tracks(lane, monotonicUs(), [{ op: 'measured', id: 'walker', box }]);
            await f.picture(lane, sequence, { bytes });
          }
          f.advance(50);
        }
      };
      await play(60);
      // A sixth of 512 MiB holds seven such pictures: two of margin and the one due leave 0.2 s, as for a view without
      // boxes, where a kept decoded picture would leave 0.15 s.
      expect(f.engine.stats()[0].boxes.drawn).toBe(1);
      expect(f.engine.stats()[0].boxHold.capUs).toBe(200_000);
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
      f.engine.boxesChanged();
      await play(20);
      expect(f.engine.stats()[0].boxHold.capUs).toBe(200_000);
    } finally { f.engine.close(); }
  });

  it('closes every picture it draws, and keeps its canvas as drawn under the boxes, at the canvas’s size', async () => {
    const copies = canvasCopies();
    const f = fixture();
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [lane] = f.opened[0].lanes;
      f.timing(lane);
      for (let n = 1; n <= 4; n++) {
        f.tracks(lane, monotonicUs(), [{ op: 'measured', id: 'walker', box }]);
        await f.picture(lane, n, { pts: monotonicUs() });
        f.advance(50);
      }
      expect(f.engine.stats()[0].drawn).toBeGreaterThanOrEqual(3);
      expect(f.engine.stats()[0].boxes.drawn).toBe(1);
      // No decoded picture is held past its draw: nothing of the view's share goes to its boxes.
      const drawn = f.drawImage.mock.calls.map(([frame]) => frame as VideoFrame);
      for (const frame of drawn) expect(frame.close).toHaveBeenCalled();
      expect(f.engine.stats()[0].decodedBytes).toBe(0);
      // One copy, the canvas's size, drawn again for each picture with boxes.
      expect(copies).toEqual([expect.objectContaining({ width: 960, height: 540 })]);
      expect(copies[0].drawImage.mock.calls.length).toBe(f.engine.stats()[0].drawn);
    } finally { f.engine.close(); }
  });

  it('draws a paused tile’s boxes again from its copy when the settings change, and at a new size', async () => {
    canvasCopies();
    const f = fixture();
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [lane] = f.opened[0].lanes;
      f.timing(lane);
      for (let n = 1; n <= 3; n++) {
        f.tracks(lane, monotonicUs(), [{ op: 'measured', id: 'walker', box }]);
        await f.picture(lane, n, { pts: monotonicUs() });
        f.advance(50);
      }
      f.engine.pause(0);
      const painted = f.drawImage.mock.calls.length;
      const stroked = f.strokeRect.mock.calls.length;
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
      f.engine.boxesChanged();
      // The picture as drawn, from the copy, with no box on it.
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      expect(f.drawImage.mock.lastCall?.[0]).toMatchObject({ width: 960, height: 540 });
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked);
      setBoxSettings(DEFAULT_BOX_SETTINGS);
      f.engine.boxesChanged();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 2);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked + 1);
      // A new size clears the canvas: the last picture stays, scaled from the copy, its box drawn for that size.
      f.engine.resize(0, { width: 480, height: 270 });
      expect(f.drawImage.mock.lastCall?.slice(1)).toEqual([0, 0, 480, 270]);
      expect(f.strokeRect).toHaveBeenLastCalledWith(120, 68, 240, 135);
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
      f.engine.boxesChanged();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 4);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked + 2);
    } finally { f.engine.close(); }
  });
});

it('defaults to a 15 ms hold with live peers and returns a solo view to zero', async () => {
  const f = fixture();
  f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
  const main = f.opened[0].lanes[0];
  f.timing(main);
  f.engine.setPageViewCount(2);
  await f.picture(main);
  vi.advanceTimersByTime(50);
  await f.picture(main, 2);
  expect(f.engine.stats()[0].drawn).toBe(1);
  vi.advanceTimersByTime(15);
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, playoutDelayUs: 15_000 });
  f.engine.setPageViewCount(1);
  vi.advanceTimersByTime(20);
  await f.picture(main, 3);
  expect(f.engine.stats()[0]).toMatchObject({ drawn: 3, playoutDelayUs: 0 });
  f.engine.close();
});

it('counts one view visible and fifteen paused as one view, for the single-view delay, and the resumed ones again', async () => {
  const f = fixture(undefined, true, undefined, { views: 16 });
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    expect(f.engine.visibleViewCount).toBe(16);
    for (let index = 1; index < 16; index++) f.engine.pause(index);
    expect(f.engine.visibleViewCount).toBe(1);
    // The worker gives every live engine the page's count after a pause or resume.
    f.engine.setPageViewCount(f.engine.visibleViewCount);
    const main = f.opened[0].lanes[0];
    f.timing(main);
    await f.picture(main);
    f.frame();
    expect(f.engine.stats()[0]).toMatchObject({ drawn: 1, playoutDelayUs: 0 });
    f.engine.resume(1);
    expect(f.engine.visibleViewCount).toBe(2);
    f.engine.setPageViewCount(f.engine.visibleViewCount);
    vi.advanceTimersByTime(50);
    await f.picture(main, 2);
    vi.advanceTimersByTime(15);
    expect(f.engine.stats()[0]).toMatchObject({ drawn: 2, playoutDelayUs: 15_000 });
  } finally { f.engine.close(); }
});

it('releases a paused view’s share and reservation of the decoded-picture budget, and takes them back on resume', async () => {
  const f = fixture(undefined, true, undefined, { views: 2 });
  try {
    const bytes = 300 * 1024 * 1024;
    for (const lane of f.opened[0].lanes) {
      f.timing(lane);
      await f.picture(lane, 1, { bytes });
    }
    // Two pictures reserved for each shown view: 2 × 2 × 300 MiB, above the 512 MiB floor.
    expect(liveDecodedPool.capacity).toBe(4 * bytes);
    f.engine.pause(1);
    expect(liveDecodedPool.capacity).toBe(2 * bytes);
    f.engine.resume(1);
    expect(liveDecodedPool.capacity).toBe(4 * bytes);
    f.engine.pause(0);
    f.engine.pause(1);
    expect(liveDecodedPool.capacity).toBe(512 * 1024 * 1024);
  } finally { f.engine.close(); }
  expect(liveDecodedPool.capacity).toBe(512 * 1024 * 1024);
});

it('recovers a decoder stall on the next configured key', async () => {
  let blocked = true;
  const f = fixture(undefined, true, 0, { deferOutput: () => blocked, inOrderAvc: true });
  const lane = f.opened[0].lanes[0];
  f.timing(lane);
  await f.picture(lane, 1);
  f.advance(2_000);
  expect(f.engine.stats()[0]).toMatchObject({
    decoderErrors: 1, status: 'Recovering at the next keyframe.',
    decoderDiagnostics: [expect.objectContaining({ stage: 'stall' })],
  });
  blocked = false;
  await f.picture(lane, 2, { key: true });
  f.frame();
  expect(f.engine.stats()[0]).toMatchObject({ decoderErrors: 1, drawn: 1 });
  expect(f.decoders).toHaveLength(2);
  f.engine.close();
});


it('releases a terminated tile’s floor even when its outgoing stream was still active', async () => {
  const f = fixture();
  try {
    const lane = f.opened[0].lanes[0];
    const bytes = 300 * 1024 * 1024;
    f.timing(lane);
    await f.picture(lane, 1, { bytes });
    expect(liveDecodedPool.capacity).toBe(2 * bytes);
    f.engine.select(0, 'sub');
    const wanted = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
    f.accept();
    f.reply({ type: 'closed', lane: wanted.lane, reason: 'forbidden' });
    expect(liveDecodedPool.capacity).toBe(512 * 1024 * 1024);
    expect(f.edits.at(-1)?.lanes).toEqual([]);
  } finally { f.engine.close(); }
});

it('retries a profile on reconnect after transient decoder failures without changing cameras', async () => {
  const f = fixture();
  try {
    const lane = f.opened[0].lanes[0];
    f.timing(lane);
    await f.picture(lane, 1);
    f.decoders[0].error(new DOMException('Temporary decode error', 'EncodingError'));
    await f.picture(lane, 2, { key: true });
    f.decoders[1].error(new DOMException('Temporary decode error', 'EncodingError'));
    expect(f.edits.at(-1)?.lanes.map(({ stream }) => stream)).toEqual(['sub']);
    f.opened[0].listener.disconnected('Lost');
    f.advance(250);
    expect(f.opened.at(-1)?.lanes.map(({ stream }) => stream)).toEqual(['main']);
  } finally { f.engine.close(); }
});


it('keeps a silent live lane configured when a pending picture predates the last output', async () => {
  const f = fixture(undefined, true, 0, { deferOutput: () => true, inOrderAvc: true });
  try {
    const lane = f.opened[0].lanes[0];
    f.timing(lane);
    const start = monotonicUs();
    await f.picture(lane, 1, { pts: start });
    await f.picture(lane, 2, { pts: start + 50_000 });
    f.decoders[0].output({ timestamp: start, close: vi.fn(), codedWidth: 2, codedHeight: 2, allocationSize: () => 6 } as unknown as VideoFrame);
    f.advance(5_000);
    expect(f.engine.stats()[0]).toMatchObject({ drawn: 1, decodeQueue: 1, decoderErrors: 0 });
    expect(f.decoders).toHaveLength(1);
  } finally { f.engine.close(); }
});


it.each([
  { hold: 100_000, analysis: false, behind: false },
  { hold: 80_000, analysis: true, behind: false },
  { hold: 100_000, analysis: false, behind: true },
  { hold: 80_000, analysis: true, behind: true },
])('judges pressure beyond a $hold us hold (analysis=$analysis, delayed=$behind)', async ({ hold, analysis, behind }) => {
  const f = fixture(undefined, true, analysis ? 0 : hold);
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    f.opened[0].listener.record({ lane: lane.lane, epoch: 1,
      payload: { kind: 'timing', delayUs: analysis ? hold - 50_000 : 0, periodUs: analysis ? 50_000 : 0 } }, 0);
    let sequence = 1;
    for (; sequence <= 201; sequence++) {
      await f.picture(lane, sequence, { pts: monotonicUs() - (behind ? hold + 25_000 : 0) });
      f.advance(50);
      if (f.edits.some(({ lanes }) => lanes.some(({ stream }) => stream === 'sub'))) break;
    }
    if (behind) {
      expect(f.edits.some(({ lanes }) => lanes.some(({ stream }) => stream === 'sub'))).toBe(true);
      expect(f.engine.stats()[0].late).toBeGreaterThan(0);
    } else {
      f.advance(100);
      expect(f.edits.some(({ lanes }) => lanes.some(({ stream }) => stream === 'sub'))).toBe(false);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', drawn: 201, dropped: 0, late: 0, playoutDelayUs: hold });
    }
  } finally { f.engine.close(); }
});

it('accounts for the sixty-fifth received picture when a decoder reaches its pending limit', async () => {
  const f = fixture(undefined, true, 15_000, { measurement: 'draws', deferOutput: () => true });
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [lane] = f.opened[0].lanes;
    f.timing(lane);
    f.engine.measure();
    for (let i = 1; i <= 65; i++) await f.picture(lane, i, { pts: monotonicUs() + i * 50_000 });
    const { stats, pictures: [window] } = f.engine.measure();
    expect(f.chunks).toHaveLength(64);
    expect(stats[0].decoderErrors).toBe(1);
    expect(window.received).toBe(65);
    expect(window.received - window.excluded - window.drawn - window.dropped - window.inFlight - window.overdue).toBe(0);
    expect(window.dropped).toBe(65);
  } finally { f.engine.close(); }
});

it('accounts for pictures on an incoming lane replaced while the subscription change is pending', async () => {
  let defer = false;
  const f = fixture(undefined, true, 15_000, { measurement: 'draws', deferOutput: () => defer });
  try {
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [main] = f.opened[0].lanes;
    f.timing(main);
    await f.picture(main);
    f.frame();
    f.engine.measure();
    f.engine.select(0, 'sub');
    const incoming = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
    f.accept();
    defer = true;
    f.timing(incoming);
    await f.picture(incoming, 1, { pts: monotonicUs() + 50_000 });
    await f.picture(incoming, 2, { pts: monotonicUs() + 100_000 });
    f.engine.select(0, 'main');
    expect(f.edits.at(-1)!.lanes.some(({ lane }) => lane === incoming.lane)).toBe(false);
    const [window] = f.engine.measure().pictures;
    expect(window.received).toBe(2);
    expect(window.received - window.excluded - window.drawn - window.dropped - window.inFlight - window.overdue).toBe(0);
    expect(window.inFlight).toBe(2);
  } finally { f.engine.close(); }
});

// Recovery: a live view comes back by itself from what a server and its cameras go through in normal use, and stops
// only when asking again cannot work. The server's answers are played as media.rs gives them: a set naming a camera
// turned off (or a stream removed from its settings) is refused with not_found; an open lane of one is closed as
// unavailable; a withdrawn grant closes it as forbidden.

type Fixture = ReturnType<typeof fixture>;
type StreamState = StreamHealth['state'];
const probes = { main: { width: 1920, height: 1080 }, sub: { width: 640, height: 360 } };
function health(main: StreamState, sub: StreamState = main, probe: Partial<Record<Profile, { width: number; height: number }>> = {}) {
  const stream = (state: StreamState, profile: Profile) => ({
    state, since_us: 0, last_picture_us: null, reconnects: 0, key_age_us: null, current_video: [], accepts_key_request: null,
    warnings: [], probe: { codec: 'avc', fps: 20, ...probes[profile], ...probe[profile] },
  }) as unknown as StreamHealth;
  return { main: stream(main, 'main'), sub: stream(sub, 'sub') };
}
/** Drawn smaller than the sub stream, so the usual rule picks sub. */
const small = { width: 320, height: 180 };

/** Every set the view has asked for, in order: each channel's first set and each subscribe after it. */
const asks = (f: Fixture) => f.opened.length + f.edits.length;
/** The streams of the set the view asked for last. */
function lastAsk(f: Fixture) {
  const edit = f.edits.at(-1);
  const opened = f.opened.at(-1);
  const lanes = (edit && (!opened || f.edits.indexOf(edit) >= openedAtEdit.get(opened)!) ? edit.lanes : opened?.lanes) ?? [];
  return lanes.map(({ stream }) => stream);
}
const openedAtEdit = new WeakMap<object, number>();
/** Notes where each channel opened among the edits, so `lastAsk` can tell a later channel's first set from an edit. */
function track(f: Fixture) {
  const push = f.opened.push.bind(f.opened);
  for (const opened of f.opened) openedAtEdit.set(opened, 0);
  f.opened.push = (...items) => { for (const item of items) openedAtEdit.set(item, f.edits.length); return push(...items); };
  return f;
}
/** The lane of `stream` in the set asked for last. */
function laneOf(f: Fixture, stream: Profile) {
  const edit = f.edits.at(-1);
  const opened = f.opened.at(-1)!;
  const lanes = edit && f.edits.indexOf(edit) >= openedAtEdit.get(opened)! ? edit.lanes : opened.lanes;
  return lanes.find((lane) => lane.stream === stream)!;
}
/** Answers the set asked for last as accepted: a channel's first set with request 1, an edit with its own. */
function acceptLast(f: Fixture) {
  const edit = f.edits.at(-1);
  if (edit && f.edits.indexOf(edit) >= openedAtEdit.get(f.opened.at(-1)!)!) f.accept(edit.request);
  else f.accept(1);
}
/** A new epoch and `count` pictures on `lane`, then an animation frame. */
async function play(f: Fixture, lane: Lane, count = 1) {
  f.timing(lane);
  for (let i = 1; i <= count; i++) await f.picture(lane, i);
  f.frame();
}
const state = (f: Fixture) => {
  const { phase, heldBy, retryAtMs, profile } = f.engine.stats()[0];
  return { phase, heldBy, retryAtMs, profile };
};
const at = (ms: number) => Math.round(performance.timeOrigin + performance.now() + ms);

it('says in its stats whether it is starting, live, paused, waiting or stopped for good, and why', async () => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    const [main] = f.opened[0].lanes;
    expect(state(f)).toMatchObject({ phase: 'starting', heldBy: null, retryAtMs: null });
    await play(f, main);
    expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, retryAtMs: null });
    f.engine.pause(0);
    expect(state(f)).toMatchObject({ phase: 'paused', heldBy: null, retryAtMs: null });
    acceptLast(f);
    f.engine.resume(0);
    acceptLast(f);
    f.opened.at(-1)!.listener.disconnected('Lost');
    expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'disconnected', retryAtMs: at(125) });
    f.advance(125);
    acceptLast(f);
    expect(state(f)).toMatchObject({ phase: 'starting', heldBy: null, retryAtMs: null });
    f.engine.updateHealth(0, health('disabled'));
    acceptLast(f);
    expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'camera-off', retryAtMs: null });
    f.engine.updateHealth(0, health('live'));
    acceptLast(f);
    f.reply({ type: 'closed', lane: laneOf(f, 'main').lane, reason: 'forbidden' });
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden', retryAtMs: null });
  } finally { f.engine.close(); }
});

it.each([
  { first: 'the close', disconnect: false },
  { first: 'the health', disconnect: false },
  { first: 'the close', disconnect: true },
])('gets its pictures back when the camera is turned off for ten minutes and on again, $first arriving first (connection closed meanwhile: $disconnect)', async ({ first, disconnect }) => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    const main = f.opened[0].lanes[0];
    await play(f, main);
    expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, profile: 'main' });
    const close = () => f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
    const off = () => f.engine.updateHealth(0, health('disabled'));
    if (first === 'the close') { close(); off(); } else { off(); close(); }
    // Ten minutes off. Whatever is asked for meanwhile gets the server's answer for a camera turned off; the server
    // closes a connection left with nothing to send after 30 s.
    for (let second = 0; second < 600; second++) {
      const ask = lastAsk(f);
      if (asks(f) > 1 && second % 5 === 0) ask.length ? refuseLast(f, 'not_found', ask.length) : acceptLast(f);
      if (disconnect && second === 40) f.opened.at(-1)!.listener.disconnected('Media disconnected.');
      f.advance(1_000);
    }
    expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'camera-off', retryAtMs: null });
    expect(lastAsk(f), 'asking for nothing while the camera is off').toEqual([]);
    expect(vi.getTimerCount(), 'no timer while the camera is off').toBe(0);
    const before = asks(f);
    f.engine.updateHealth(0, health('connecting'));
    expect(asks(f)).toBe(before + 1);
    expect(lastAsk(f)).toEqual(['main']);
    acceptLast(f);
    f.engine.updateHealth(0, health('live'));
    await play(f, laneOf(f, 'main'));
    expect(f.engine.stats()[0]).toMatchObject({ phase: 'live', heldBy: null, profile: 'main', drawn: 2 });
  } finally { f.engine.close(); }
});

it.each([
  { how: 'closed as unavailable, health unchanged', back: 'its backoff', sets: ['main', 'main+sub', 'sub'] },
  { how: 'closed as unavailable, then turned off', back: 'health', sets: ['main', 'main+sub', 'sub'] },
  // Health first: the view starts moving to main while sub is still shown, until the close takes sub away.
  { how: 'removed from the settings, then closed', back: 'health', sets: ['sub+main', 'main', 'main+sub', 'sub'] },
])('moves a view on sub to main when sub is $how, and back to sub when it returns, without flapping', async ({ how, back, sets }) => {
  const f = track(fixture(small, true, undefined, { health: health('live') }));
  try {
    const sub = f.opened[0].lanes[0];
    expect(sub.stream).toBe('sub');
    await play(f, sub);
    const close = () => f.reply({ type: 'closed', lane: sub.lane, reason: 'unavailable' });
    const off = () => f.engine.updateHealth(0, health('live', 'disabled'));
    if (how.startsWith('closed')) close();
    if (how.endsWith('turned off') || how.startsWith('removed')) off();
    if (how.startsWith('removed')) close();
    if (lastAsk(f).length > 1) acceptLast(f);
    expect(lastAsk(f)).toEqual(['main']);
    acceptLast(f);
    await play(f, laneOf(f, 'main'));
    expect(state(f)).toMatchObject({ phase: 'live', profile: 'main' });
    if (back === 'health') {
      // Health holds sub back now, and nothing else does: no timer, and sub is not asked for however long it is off.
      expect(vi.getTimerCount()).toBe(0);
      const before = asks(f);
      f.advance(60_000);
      expect(asks(f)).toBe(before);
      f.engine.updateHealth(0, health('live', 'connecting'));
    } else {
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: 'unavailable', retryAtMs: at(125) });
      f.advance(124);
      expect(lastAsk(f)).toEqual(['main']);
      f.advance(1);
    }
    expect(lastAsk(f)).toEqual(['main', 'sub']);
    acceptLast(f);
    f.advance(300);
    await play(f, laneOf(f, 'sub'));
    expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, profile: 'sub' });
    acceptLast(f);
    const settled = asks(f);
    for (let i = 0; i < 60; i++) f.advance(1_000);
    expect(asks(f), 'no change of stream after it returned').toBe(settled);
    expect(f.edits.map(({ lanes }) => lanes.map(({ stream }) => stream).join('+'))).toEqual(sets);
  } finally { f.engine.close(); }
});

it('keeps the lane it shows when health says a lost stream is off after it was already asked for again', async () => {
  const f = track(fixture(small, true, undefined, { health: health('live') }));
  try {
    const [sub] = f.opened[0].lanes;
    await play(f, sub);
    f.reply({ type: 'closed', lane: sub.lane, reason: 'unavailable' });
    acceptLast(f);
    const main = laneOf(f, 'main');
    await play(f, main);
    // The backoff runs out before health says sub is off: sub is asked for again, and refused while it is gone.
    f.advance(125);
    expect(lastAsk(f)).toEqual(['main', 'sub']);
    refuseLast(f, 'not_found', 2);
    const refused = asks(f);
    // The refused set changed nothing on the server, which still sends main: nothing more to ask for.
    f.engine.updateHealth(0, health('live', 'disabled'));
    f.advance(125);
    expect(asks(f)).toBe(refused);
    await f.picture(main, 2);
    f.frame();
    expect(f.engine.stats()[0]).toMatchObject({ phase: 'live', heldBy: null, profile: 'main', drawn: 3 });
    const settled = asks(f);
    f.advance(60_000);
    expect(asks(f)).toBe(settled);
  } finally { f.engine.close(); }
});

it('moves a view on main to sub when main is closed as unavailable, and back to main when it returns', async () => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    await play(f, f.opened[0].lanes[0]);
    f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'unavailable' });
    expect(lastAsk(f)).toEqual(['sub']);
    acceptLast(f);
    await play(f, laneOf(f, 'sub'));
    expect(state(f)).toMatchObject({ phase: 'live', profile: 'sub' });
    f.advance(125);
    expect(lastAsk(f)).toEqual(['sub', 'main']);
    acceptLast(f);
    f.advance(300);
    await play(f, laneOf(f, 'main'));
    expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, profile: 'main' });
  } finally { f.engine.close(); }
});

it('asks nothing while paused when its lost sub stream returns, and chooses sub by size on resume', async () => {
  const f = track(fixture(small, true, undefined, { health: health('live') }));
  try {
    await play(f, f.opened[0].lanes[0]);
    f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'unavailable' });
    acceptLast(f);
    await play(f, laneOf(f, 'main'));
    f.engine.pause(0);
    expect(lastAsk(f)).toEqual([]);
    acceptLast(f);
    const before = { asks: asks(f), decoders: f.decoders.length, chunks: f.chunks.length };
    f.engine.updateHealth(0, health('live', 'disabled'));
    f.advance(30_000);
    f.engine.updateHealth(0, health('live', 'live'));
    f.advance(30_000);
    expect({ asks: asks(f), decoders: f.decoders.length, chunks: f.chunks.length }).toEqual(before);
    expect(state(f).phase).toBe('paused');
    f.engine.resume(0);
    expect(lastAsk(f)).toEqual(['sub']);
  } finally { f.engine.close(); }
});

/** Answers the set asked for last as refused, with how many lanes it held across every view on the socket. */
function refuseLast(f: Fixture, code: string, lanes = 1) {
  const edit = f.edits.at(-1);
  const request = edit && f.edits.indexOf(edit) >= openedAtEdit.get(f.opened.at(-1)!)! ? edit.request : 1;
  f.opened.at(-1)!.listener.reply({ type: 'rejected', request, error: { code, message: code.replace('_', ' ') } }, monotonicUs(), lanes);
}

type Situation = 'first subscribe' | 'resume' | 'stream change';
/** A view that has just sent the set the server will refuse, and the streams in it. */
async function refusedSet(situation: Situation) {
  const f = track(fixture(undefined, true, undefined, { health: health('live'), manualFirst: situation === 'first subscribe' }));
  if (situation === 'first subscribe') return { f, set: ['main'] };
  acceptLast(f);
  await play(f, f.opened[0].lanes[0]);
  if (situation === 'resume') {
    f.engine.pause(0);
    acceptLast(f);
    f.engine.resume(0);
    return { f, set: ['main'] };
  }
  f.engine.resize(0, small);
  return { f, set: ['main', 'sub'] };
}
const situations: Situation[] = ['first subscribe', 'resume', 'stream change'];

describe.each(situations)('a refused subscription on %s', (situation) => {
  it.each([
    { code: 'rate_limited', lanes: 1 }, { code: 'unavailable', lanes: 1 }, { code: 'conflict', lanes: 1 },
    { code: 'not_found', lanes: 1 }, { code: 'invalid_value', lanes: 33 },
  ])('is asked again after the backoff for $code ($lanes lanes in the set)', async ({ code, lanes }) => {
    const { f, set } = await refusedSet(situation);
    try {
      expect(lastAsk(f)).toEqual(set);
      for (const delay of [125, 250, 500]) {
        refuseLast(f, code, lanes);
        expect(state(f)).toMatchObject({ phase: situation === 'stream change' ? 'live' : 'waiting', heldBy: code, retryAtMs: at(delay) });
        const before = asks(f);
        f.advance(delay - 1);
        expect(asks(f), `not before ${delay} ms`).toBe(before);
        f.advance(1);
        expect(asks(f), `at ${delay} ms`).toBe(before + 1);
        expect(lastAsk(f)).toEqual(set);
      }
      acceptLast(f);
      if (situation === 'stream change') f.advance(300);
      await play(f, laneOf(f, situation === 'stream change' ? 'sub' : 'main'));
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, retryAtMs: null, profile: situation === 'stream change' ? 'sub' : 'main' });
    } finally { f.engine.close(); }
  });

  it.each([
    { code: 'invalid_value', lanes: 1 }, { code: 'malformed', lanes: 1 }, { code: 'unsupported_feature', lanes: 1 },
    { code: 'forbidden', lanes: 1 }, { code: 'a_code_this_client_does_not_know', lanes: 1 },
  ])('stops for $code and says why, asking only for the other stream first when nothing is shown', async ({ code, lanes }) => {
    const { f, set } = await refusedSet(situation);
    try {
      expect(lastAsk(f)).toEqual(set);
      refuseLast(f, code, lanes);
      if (situation === 'stream change') {
        // The server left the view as it was: it keeps drawing main and does not ask for sub again, even on a resize.
        expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: code, retryAtMs: null });
        f.engine.resize(0, { width: 300, height: 170 });
      } else if (code !== 'forbidden') {
        // Main is refused; sub is a different request, asked once.
        expect(lastAsk(f)).toEqual(['sub']);
        refuseLast(f, code, lanes);
      }
      const before = asks(f);
      for (let i = 0; i < 60; i++) f.advance(1_000);
      expect(asks(f), 'asked again').toBe(before);
      if (situation !== 'stream change') expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: code, retryAtMs: null });
      else expect(state(f)).toMatchObject({ phase: 'live', profile: 'main' });
    } finally { f.engine.close(); }
  });
});

it.each(['comes back when the camera is turned on', 'is stopped again by a forbidden close', 'is stopped again by a forbidden refusal'])('forgets on restart that it was forbidden: retried after not_found, it %s', async (outcome) => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    await play(f, f.opened[0].lanes[0]);
    f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'forbidden' });
    acceptLast(f);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden' });
    // The grant given back while the camera was off: the server answers not_found, as for any camera turned off.
    f.engine.restart(0);
    expect(lastAsk(f)).toEqual(['main']);
    refuseLast(f, 'not_found');
    expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'not_found', retryAtMs: at(125) });
    f.advance(125);
    expect(lastAsk(f)).toEqual(['main']);
    if (outcome.startsWith('comes back')) {
      acceptLast(f);
      await play(f, laneOf(f, 'main'));
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, retryAtMs: null });
      return;
    }
    if (outcome.endsWith('close')) {
      acceptLast(f);
      f.reply({ type: 'closed', lane: laneOf(f, 'main').lane, reason: 'forbidden' });
    } else refuseLast(f, 'forbidden');
    const before = asks(f);
    for (let i = 0; i < 60; i++) f.advance(1_000);
    expect(asks(f)).toBe(before);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden', retryAtMs: null });
  } finally { f.engine.close(); }
});

it('stops for good when the lane it shows is closed as forbidden while a change of stream is waiting', async () => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    const [main] = f.opened[0].lanes;
    await play(f, main);
    f.engine.resize(0, small);
    expect(lastAsk(f)).toEqual(['main', 'sub']);
    const closedAt = asks(f);
    // The grant is withdrawn: the server closes the lane shown, then refuses the change, hiding the camera as not_found.
    f.reply({ type: 'closed', lane: main.lane, reason: 'forbidden' });
    refuseLast(f, 'not_found');
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden', retryAtMs: null });
    for (let i = 0; i < 60; i++) f.advance(1_000);
    // Only the dropped lanes are taken off; the camera is not asked for again.
    expect(f.edits.slice(closedAt - f.opened.length).map(({ lanes }) => lanes)).toEqual([[]]);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden', retryAtMs: null });
    expect(vi.getTimerCount()).toBe(0);
  } finally { f.engine.close(); }
});

it('chooses the stream by the size the whole picture is drawn at, where the canvas holds only a part of it', async () => {
  const f = track(fixture(undefined, true, undefined, { health: health('live') }));
  try {
    await play(f, f.opened[0].lanes[0]);
    // A camera in Fill: drawn 800 × 450, of which a 360 × 300 canvas shows the middle. The sub stream is 640 × 360.
    const before = asks(f);
    const size = { width: 360, height: 300 };
    f.engine.place(0, { size, view: { x: 0.275, y: 1 / 6, w: 0.45, h: 2 / 3 }, picture: { width: 800, height: 450 } });
    expect(asks(f), 'main stays').toBe(before);
    f.engine.place(0, { size, view: { x: 0.16, y: 0, w: 0.68, h: 1 }, picture: { width: 533, height: 300 } });
    expect(lastAsk(f)).toEqual(['main', 'sub']);
  } finally { f.engine.close(); }
});

describe('timers that end with what they were for', () => {
  it.each(['dropped', 'ended by signing out'])('leaves no timer of a view when the connection is %s while a lost stream waits on its backoff', async (how) => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      const [main] = f.opened[0].lanes;
      await play(f, main);
      f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
      acceptLast(f);
      expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'unavailable', retryAtMs: at(125) });
      const signedOut = how !== 'dropped';
      if (signedOut) f.session.ended = true;
      f.opened[0].listener.disconnected(signedOut ? 'Signed out' : 'Lost');
      // After a drop the reconnect is the only timer; after signing out there is none.
      expect(vi.getTimerCount()).toBe(signedOut ? 0 : 1);
      expect(state(f)).toMatchObject(signedOut ? { phase: 'stopped', heldBy: 'signed-out' } : { phase: 'waiting', heldBy: 'disconnected', retryAtMs: at(125) });
      const before = asks(f);
      f.advance(60_000);
      if (signedOut) expect(asks(f)).toBe(before);
    } finally { f.engine.close(); }
  });

  it.each([
    { code: 'not_found', how: 'paused' }, { code: 'not_found', how: 'hidden' },
    { code: 'rate_limited', how: 'paused' }, { code: 'rate_limited', how: 'hidden' },
  ])('takes off the lanes of a view $how while its refused change ($code) waits to be asked again, at once unless rate limited', async ({ code, how }) => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.engine.resize(0, small);
      refuseLast(f, code);
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: code, retryAtMs: at(125) });
      const before = asks(f);
      if (how === 'paused') f.engine.pause(0);
      else f.engine.setVisible(false);
      if (code === 'rate_limited') {
        // The wait the server asked for is kept; the lanes go when it ends.
        expect(asks(f)).toBe(before);
        f.advance(125);
      }
      expect(asks(f)).toBe(before + 1);
      expect(lastAsk(f)).toEqual([]);
      acceptLast(f);
      // Hidden, only the tab's release of its connection after 20 s.
      expect(vi.getTimerCount()).toBe(how === 'hidden' ? 1 : 0);
    } finally { f.engine.close(); }
  });

  it('arms no reconnect while the tab is hidden, and connects when it shows without having moved its backoff on', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.engine.setVisible(false);
      acceptLast(f);
      // The server closes a connection with nothing asked for after 30 s.
      f.opened[0].listener.disconnected('Idle');
      expect(vi.getTimerCount()).toBe(0);
      const before = asks(f);
      f.advance(60_000);
      expect(asks(f)).toBe(before);
      f.engine.setVisible(true);
      expect(f.opened).toHaveLength(2);
      acceptLast(f);
      f.opened[1].listener.disconnected('Lost');
      expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'disconnected', retryAtMs: at(125) });
    } finally { f.engine.close(); }
  });
});

/**
 * A camera sending a key picture every 100 ms on each lane the view has asked for, each set accepted at once, for
 * `ms` milliseconds. Returns each new lane asked for, with when (ms from the start) and its stream.
 */
async function source(f: Fixture, ms: number, asked: { at: number; stream: Profile }[] = [], start = performance.now()) {
  const sequences = new Map<number, number>();
  let answered = -1;
  for (let t = 0; t < ms; t += 100) {
    // Accepting one set can send the next at once.
    while (asks(f) !== answered) { answered = asks(f); acceptLast(f); }
    const edit = f.edits.at(-1);
    const lanes = edit && f.edits.indexOf(edit) >= openedAtEdit.get(f.opened.at(-1)!)! ? edit.lanes : f.opened.at(-1)!.lanes;
    for (const lane of lanes) {
      if (!seenLanes.has(lane)) {
        seenLanes.add(lane);
        asked.push({ at: Math.round(performance.now() - start), stream: lane.stream });
        f.timing(lane);
      }
      const sequence = (sequences.get(lane.lane) ?? 0) + 1;
      sequences.set(lane.lane, sequence);
      await f.picture(lane, sequence, { key: true });
    }
    f.advance(100);
  }
  return asked;
}
const seenLanes = new WeakSet<Lane>();

// A stream whose decoder fails on its first keys is not asked for again on a timer.
it('stops after trying each stream once with a decoder that always fails on the first keys, and asks for nothing more on a timer', async () => {
  const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => true }));
  try {
    const asked = await source(f, 120_000);
    expect(asked.map(({ stream }) => stream)).toEqual(['main', 'sub']);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'decoder', retryAtMs: null });
    expect(f.engine.stats()[0]).toMatchObject({ drawn: 0, note: { kind: 'unplayable' } });
  } finally { f.engine.close(); }
});

it('settles on sub when main fails twice on its first keys and sub then works, and stays there', async () => {
  let failures = 2;
  const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => failures-- > 0 }));
  try {
    const asked = await source(f, 30_000);
    expect(asked.map(({ stream }) => stream)).toEqual(['main', 'sub']);
    expect(f.engine.stats()[0]).toMatchObject({ phase: 'live', heldBy: null, profile: 'sub', decoderErrors: 2,
      note: { kind: 'codec', cause: 'decoder', stream: 'main' } });
  } finally { f.engine.close(); }
});

it('tries again at once after both streams failed on their first keys when health gives new settings, not when a stream only comes back online', async () => {
  let failing = true;
  const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => failing }));
  try {
    const asked = await source(f, 15_000);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'decoder', retryAtMs: null });
    failing = false;
    // Offline and live again with the same settings: nothing says the decoder would do better now.
    f.engine.updateHealth(0, health('offline'));
    f.engine.updateHealth(0, health('live'));
    const before = asked.length;
    await source(f, 2_000, asked);
    expect(asked.slice(before)).toEqual([]);
    f.engine.updateHealth(0, health('live', 'live', { main: { width: 1280, height: 720 } }));
    await source(f, 200, asked);
    expect(asked.slice(before).map(({ stream, at }) => ({ stream, soon: at < 100 }))).toEqual([{ stream: 'main', soon: true }]);
    expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: null, retryAtMs: null });
    const asking = asks(f);
    f.advance(10_000);
    expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: null, retryAtMs: null });
    expect(asks(f)).toBe(asking);
  } finally { f.engine.close(); }
});

describe('a decoder that takes the settings and fails on the first key', () => {
  /**
   * Two keys on the stream asked for last, each failing: the second makes it a stream this decoder cannot play. 50 ms
   * apart, inside the first backoff before the stream that failed before is tried again.
   */
  async function failTwice(f: Fixture, stream: Profile) {
    acceptLast(f);
    const lane = laneOf(f, stream);
    f.timing(lane);
    await f.picture(lane, 1, { key: true });
    f.advance(50);
    await f.picture(lane, 2, { key: true });
    f.advance(0);
  }

  it('says main failed in the decoder, with its codec and size, once the sub stream draws, however far apart its keys are', async () => {
    let failing = true;
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => failing, manualFirst: true }));
    try {
      expect(lastAsk(f)).toEqual(['main']);
      // Keys 6 s apart: still the decoder failing on its first key, not a stream that drew and then failed.
      acceptLast(f);
      const main = laneOf(f, 'main');
      f.timing(main);
      await f.picture(main, 1, { key: true });
      f.advance(6_000);
      await f.picture(main, 2, { key: true });
      f.advance(0);
      expect(lastAsk(f)).toEqual(['sub']);
      expect(f.engine.stats()[0].note, 'no note before a picture').toBeNull();
      failing = false;
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0].note).toEqual({ kind: 'codec', cause: 'decoder', stream: 'main', codec: 'avc', width: 2, height: 2,
        other: 'sub', otherCodec: 'avc' });
    } finally { f.engine.close(); }
  });

  it('says neither stream can be played, with both codecs, when both fail on their first key, and no picture is drawn', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => true, manualFirst: true }));
    try {
      await failTwice(f, 'main');
      expect(f.engine.stats()[0].note).toBeNull();
      await failTwice(f, 'sub');
      expect(f.engine.stats()[0]).toMatchObject({ drawn: 0, note: { kind: 'unplayable', streams: [
        { stream: 'main', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
        { stream: 'sub', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
      ] } });
      // Still tried again after the backoff; the note stays while both keep failing.
      f.advance(10_000);
      expect(f.engine.stats()[0].note).toMatchObject({ kind: 'unplayable' });
    } finally { f.engine.close(); }
  });

  it('says neither can be played when the codec check refuses one and the decoder fails on the other', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live', 'live'), failDecode: () => true, manualFirst: true }));
    try {
      f.engine.updateHealth(0, { ...health('live'), sub: { ...health('live').sub, probe: { ...health('live').sub.probe, codec: 'hevc' } } });
      expect(lastAsk(f)).toEqual(['main']);
      await failTwice(f, 'main');
      expect(f.engine.stats()[0].note).toEqual({ kind: 'unplayable', streams: [
        { stream: 'main', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
        { stream: 'sub', codec: 'hevc', width: 640, height: 360, cause: 'browser' },
      ] });
    } finally { f.engine.close(); }
  });

  // A stream known not to decode is asked for again only on evidence (new settings, the person's
  // choice, a reload), never on the backoff timer.
  /** Every stream asked for in the sets sent from edit `from` on. */
  const askedSince = (f: Fixture, from: number) => f.edits.slice(from).flatMap(({ lanes }) => lanes.map(({ stream }) => stream));

  it('does not ask for a stream the decoder failed on again while the other draws, after any backoff; Try main again and new settings do', async () => {
    let failing = true;
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => failing, manualFirst: true }));
    try {
      await failTwice(f, 'main');
      expect(lastAsk(f)).toEqual(['sub']);
      failing = false;
      acceptLast(f);
      const sub = laneOf(f, 'sub');
      await play(f, sub);
      const from = f.edits.length;
      for (let i = 0; i < 120; i++) {
        f.advance(500);
        await f.picture(sub, 10 + i);
        f.frame();
      }
      expect(askedSince(f, from)).not.toContain('main');
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', note: { kind: 'codec', cause: 'decoder', stream: 'main' } });
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, retryAtMs: null });
      // The person asks for it: tried once more.
      f.engine.tryMain(0);
      expect(lastAsk(f)).toContain('main');
    } finally { f.engine.close(); }
  });

  it('asks for neither stream after the backoff when both failed on their first key, and says so until settings change', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => true, manualFirst: true }));
    try {
      await failTwice(f, 'main');
      await failTwice(f, 'sub');
      acceptLast(f);
      const from = f.edits.length;
      for (let i = 0; i < 60; i++) f.advance(1_000);
      expect(askedSince(f, from)).toEqual([]);
      expect(f.engine.stats()[0].note).toMatchObject({ kind: 'unplayable' });
      expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'decoder', retryAtMs: null });
      expect(vi.getTimerCount()).toBe(0);
      // New settings on sub: evidence it may play now.
      f.engine.updateHealth(0, health('live', 'live', { sub: { width: 1280, height: 720 } }));
      expect(lastAsk(f)).toEqual(['sub']);
    } finally { f.engine.close(); }
  });

  // A decoder that cannot be set up is told apart from one rejecting the first key.
  it('says the browser could not set up a decoder for main when configure() throws twice, once sub draws', async () => {
    let failing = true;
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failConfigure: () => failing, manualFirst: true }));
    try {
      expect(lastAsk(f)).toEqual(['main']);
      await failTwice(f, 'main');
      expect(lastAsk(f)).toEqual(['sub']);
      failing = false;
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0].note).toEqual({ kind: 'codec', cause: 'setup', stream: 'main', codec: 'avc', width: 2, height: 2,
        other: 'sub', otherCodec: 'avc' });
    } finally { f.engine.close(); }
  });

  it('says neither can be played, each for its own reason, when configure() throws on one and the first keys fail on the other', async () => {
    let configureFails = true;
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failConfigure: () => configureFails,
      failDecode: () => !configureFails, manualFirst: true }));
    try {
      await failTwice(f, 'main');
      configureFails = false;
      await failTwice(f, 'sub');
      expect(f.engine.stats()[0].note).toEqual({ kind: 'unplayable', streams: [
        { stream: 'main', codec: 'avc', width: 2, height: 2, cause: 'setup' },
        { stream: 'sub', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
      ] });
    } finally { f.engine.close(); }
  });

  // One stream offline and the other not playable here is a plain failure, saying why for each,
  // with no lane asked for the offline one; either becoming playable starts the view again.
  describe('one stream offline and the other not playable here', () => {
    const everAsked = (f: Fixture) => [...f.opened.flatMap(({ lanes }) => lanes), ...f.edits.flatMap(({ lanes }) => lanes)].map(({ stream }) => stream);

    it('main offline, sub failing on its first keys: says both, asks main never, and main back online asks it', async () => {
      let failing = true;
      const f = track(fixture(undefined, true, undefined, { health: health('offline', 'live'), failDecode: () => failing, manualFirst: true }));
      try {
        expect(lastAsk(f)).toEqual(['sub']);
        await failTwice(f, 'sub');
        acceptLast(f);
        expect(f.engine.stats()[0].note).toEqual({ kind: 'unplayable', streams: [
          { stream: 'main', codec: 'avc', width: 1920, height: 1080, cause: 'offline' },
          { stream: 'sub', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
        ] });
        for (let i = 0; i < 30; i++) f.advance(1_000);
        expect(everAsked(f)).not.toContain('main');
        expect(lastAsk(f)).toEqual([]);
        failing = false;
        f.engine.updateHealth(0, health('live', 'live'));
        expect(f.engine.stats()[0].note).toBeNull();
        expect(lastAsk(f)).toEqual(['main']);
      } finally { f.engine.close(); }
    });

    it('main failing on its first keys, sub offline: says both, asks sub never, and new sub settings ask it', async () => {
      const f = track(fixture(undefined, true, undefined, { health: health('live', 'offline'), failDecode: () => true, manualFirst: true }));
      try {
        expect(lastAsk(f)).toEqual(['main']);
        await failTwice(f, 'main');
        acceptLast(f);
        expect(f.engine.stats()[0].note).toEqual({ kind: 'unplayable', streams: [
          { stream: 'main', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
          { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'offline' },
        ] });
        for (let i = 0; i < 30; i++) f.advance(1_000);
        expect(everAsked(f)).not.toContain('sub');
        // The sub stream back, with new settings: worth asking for.
        f.engine.updateHealth(0, health('live', 'live', { sub: { width: 1280, height: 720 } }));
        expect(f.engine.stats()[0].note).toBeNull();
        expect(lastAsk(f)).toEqual(['sub']);
      } finally { f.engine.close(); }
    });

    it('main offline, sub a codec this browser does not play: says both at once and asks for nothing', () => {
      const hevcSub = { ...health('offline', 'live'), sub: { ...health('offline', 'live').sub, probe: { ...health('live').sub.probe, codec: 'hevc' } } };
      const f = track(fixture(undefined, true, undefined, { health: hevcSub, manualFirst: true }));
      try {
        expect(everAsked(f)).toEqual([]);
        expect(f.engine.stats()[0].note).toEqual({ kind: 'unplayable', streams: [
          { stream: 'main', codec: 'avc', width: 1920, height: 1080, cause: 'offline' },
          { stream: 'sub', codec: 'hevc', width: 640, height: 360, cause: 'browser' },
        ] });
      } finally { f.engine.close(); }
    });
  });

  it('forgets a stream the decoder failed on when it draws, and on new settings in health', async () => {
    let failing = true;
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => failing, manualFirst: true }));
    try {
      await failTwice(f, 'main');
      await failTwice(f, 'sub');
      expect(f.engine.stats()[0].note).toMatchObject({ kind: 'unplayable' });
      f.engine.updateHealth(0, health('live', 'live', { main: { width: 1280, height: 720 } }));
      expect(f.engine.stats()[0].note, 'main has new settings: worth trying').toBeNull();
      failing = false;
      acceptLast(f);
      await play(f, laneOf(f, lastAsk(f)[0] as Profile));
      expect(f.engine.stats()[0].note).toBeNull();
    } finally { f.engine.close(); }
  });
});

it('stops after trying each stream once when the server closes both as unsupported, until restarted or their settings change', () => {
  // Before health has given the streams' settings, as a browser that decodes neither stream's codec can be.
  const f = track(fixture());
  try {
    const lanesAsked = () => [f.opened[0].lanes, ...f.edits.map(({ lanes }) => lanes)].filter((lanes) => lanes.length);
    f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'unsupported' });
    expect(lastAsk(f)).toEqual(['sub']);
    acceptLast(f);
    f.reply({ type: 'closed', lane: laneOf(f, 'sub').lane, reason: 'unsupported' });
    for (let i = 0; i < 60; i++) f.advance(1_000);
    expect(lanesAsked().map((lanes) => lanes.map(({ stream }) => stream))).toEqual([['main'], ['sub']]);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'unsupported', retryAtMs: null });
    expect(vi.getTimerCount()).toBe(0);
    acceptLast(f);
    f.engine.restart(0);
    expect(lastAsk(f)).toEqual(['main']);
    acceptLast(f);
    f.reply({ type: 'closed', lane: laneOf(f, 'main').lane, reason: 'unsupported' });
    expect(lastAsk(f)).toEqual(['sub']);
    acceptLast(f);
    f.reply({ type: 'closed', lane: laneOf(f, 'sub').lane, reason: 'unsupported' });
    acceptLast(f);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'unsupported' });
    // Settings for both streams arrive: main is asked for again.
    f.engine.updateHealth(0, health('live'));
    expect(lastAsk(f)).toEqual(['main']);
  } finally { f.engine.close(); }
});

describe('stats that say only what is true', () => {
  it('names a refusal on a live view only while the stream it wants is the one refused, and not after its settings change', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.engine.resize(0, small);
      refuseLast(f, 'unsupported_feature');
      expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: 'unsupported_feature', retryAtMs: null });
      // Drawn large, the view wants main, which it shows.
      f.engine.resize(0, { width: 1920, height: 1080 });
      expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: null, retryAtMs: null });
      f.engine.resize(0, small);
      expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: 'unsupported_feature', retryAtMs: null });
      // New settings for sub: it is asked for again, and nothing holds the view back.
      const before = asks(f);
      f.engine.updateHealth(0, health('live', 'live', { sub: { width: 480, height: 270 } }));
      expect(asks(f)).toBe(before + 1);
      expect(lastAsk(f)).toEqual(['main', 'sub']);
      expect(state(f)).toMatchObject({ phase: 'live', profile: 'main', heldBy: null, retryAtMs: null });
    } finally { f.engine.close(); }
  });

  it.each(['live', 'camera-off'])('says stopped with nothing held after close, for a view that was %s', async (was) => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    const [main] = f.opened[0].lanes;
    await play(f, main);
    if (was === 'camera-off') {
      f.engine.updateHealth(0, health('disabled'));
      f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
      acceptLast(f);
    }
    expect(state(f).phase).toBe(was === 'live' ? 'live' : 'waiting');
    f.engine.close();
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: null, retryAtMs: null });
  });

  it('keeps a camera-off view waiting, its status as it was and nothing asked, on restart and resize', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      const [main] = f.opened[0].lanes;
      await play(f, main);
      f.engine.updateHealth(0, health('disabled'));
      f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
      acceptLast(f);
      const before = { ...state(f), status: f.engine.stats()[0].status, asks: asks(f) };
      expect(before).toMatchObject({ phase: 'waiting', heldBy: 'camera-off', retryAtMs: null });
      f.engine.restart(0);
      f.engine.resize(0, small);
      f.engine.resize(0, { width: 1280, height: 720 });
      expect({ ...state(f), status: f.engine.stats()[0].status, asks: asks(f) }).toEqual(before);
    } finally { f.engine.close(); }
  });
});

describe('starting a view over (restart, for a Retry control)', () => {
  it('does nothing on a healthy view, however often', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      const before = { asks: asks(f), timers: vi.getTimerCount(), decoders: f.decoders.length };
      for (let i = 0; i < 5; i++) f.engine.restart(0);
      expect({ asks: asks(f), timers: vi.getTimerCount(), decoders: f.decoders.length }).toEqual(before);
      await f.picture(f.opened[0].lanes[0], 2);
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ phase: 'live', heldBy: null, drawn: 2 });
    } finally { f.engine.close(); }
  });

  it('asks for nothing on a paused view, and chooses on resume', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.engine.pause(0);
      acceptLast(f);
      const before = asks(f);
      f.engine.restart(0);
      f.engine.restart(0);
      expect(asks(f)).toBe(before);
      expect(state(f).phase).toBe('paused');
      f.engine.resume(0);
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  it.each(['a lost stream', 'a refused set', 'a reconnect', 'decoder failures'])('asks at once on a view waiting after %s', async (what) => {
    const f = track(fixture(undefined, true, undefined, { health: health('live'), failDecode: () => what === 'decoder failures' }));
    try {
      const [main] = f.opened[0].lanes;
      if (what === 'a lost stream') {
        f.engine.updateHealth(0, health('live', 'disabled'));
        f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
        acceptLast(f);
      } else if (what === 'a refused set') {
        f.engine.pause(0);
        acceptLast(f);
        f.engine.resume(0);
        refuseLast(f, 'not_found');
      } else if (what === 'a reconnect') {
        f.opened[0].listener.disconnected('Lost');
      } else await source(f, 1_000);
      // Both streams failing on their first keys stop the view; a restart tries them again.
      expect(state(f).phase).toBe(what === 'decoder failures' ? 'stopped' : 'waiting');
      const before = asks(f);
      f.engine.restart(0);
      expect(asks(f)).toBe(before + 1);
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  // Hiding cuts a wait short unless the server asked for it, so the hidden case waits on a rate limit.
  it.each([{ how: 'paused', code: 'not_found' }, { how: 'hidden', code: 'rate_limited' }])('sends and arms nothing on a $how view while another view\'s refused change waits ($code)', async ({ how, code }) => {
    const f = track(fixture(undefined, true, undefined, { views: 2, health: health('live') }));
    try {
      if (how === 'paused') {
        f.engine.pause(0);
        acceptLast(f);
      }
      f.engine.resize(1, small);
      refuseLast(f, code);
      if (how === 'hidden') f.engine.setVisible(false);
      const before = { asks: asks(f), timers: vi.getTimerCount() };
      // The other view's wait; hidden, also the tab's release of its connection after 20 s.
      expect(before.timers).toBe(how === 'hidden' ? 2 : 1);
      f.engine.restart(0);
      f.engine.restart(0);
      expect({ asks: asks(f), timers: vi.getTimerCount() }).toEqual(before);
      expect(state(f).phase).toBe('paused');
    } finally { f.engine.close(); }
  });

  it('asks first for the stream now preferred, not the one it fell back to, when its fallback was refused', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      const [main] = f.opened[0].lanes;
      await play(f, main);
      f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
      expect(lastAsk(f)).toEqual(['sub']);
      refuseLast(f, 'not_found');
      expect(state(f)).toMatchObject({ phase: 'waiting', heldBy: 'not_found' });
      const before = f.edits.length;
      f.engine.restart(0);
      expect(f.edits.slice(before).map(({ lanes }) => lanes.map(({ stream }) => stream))).toEqual([['main']]);
      acceptLast(f);
      f.advance(60_000);
      expect(f.edits.slice(before).map(({ lanes }) => lanes.map(({ stream }) => stream))).toEqual([['main']]);
    } finally { f.engine.close(); }
  });

  it('keeps the wait the server asked for when rate limited', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.engine.pause(0);
      acceptLast(f);
      f.engine.resume(0);
      refuseLast(f, 'rate_limited');
      const before = asks(f);
      f.engine.restart(0);
      expect(asks(f)).toBe(before);
      f.advance(125);
      expect(asks(f)).toBe(before + 1);
    } finally { f.engine.close(); }
  });

  it('asks again for a view stopped for good, and does nothing once closed', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    await play(f, f.opened[0].lanes[0]);
    f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'forbidden' });
    acceptLast(f);
    expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden' });
    f.engine.restart(0);
    expect(lastAsk(f)).toEqual(['main']);
    acceptLast(f);
    await play(f, laneOf(f, 'main'));
    expect(state(f)).toMatchObject({ phase: 'live', heldBy: null });
    f.engine.close();
    const before = asks(f);
    f.engine.restart(0);
    f.engine.updateHealth(0, health('connecting'));
    f.engine.updateHealth(0, health('live'));
    f.advance(60_000);
    expect(asks(f)).toBe(before);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe('what stays as it is', () => {
  it('asks for nothing and decodes nothing while paused, whatever its camera does, and acts on its state on resume', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      const [main] = f.opened[0].lanes;
      await play(f, main);
      f.engine.pause(0);
      acceptLast(f);
      const before = { asks: asks(f), decoders: f.decoders.length, chunks: f.chunks.length, timers: vi.getTimerCount() };
      f.reply({ type: 'closed', lane: main.lane, reason: 'unavailable' });
      f.engine.updateHealth(0, health('disabled'));
      f.advance(10_000);
      f.engine.updateHealth(0, health('connecting', 'live', { main: { width: 1280, height: 720 } }));
      f.engine.updateHealth(0, health('disabled', 'live'));
      f.advance(50_000);
      expect({ asks: asks(f), decoders: f.decoders.length, chunks: f.chunks.length, timers: vi.getTimerCount() }).toEqual(before);
      expect(state(f)).toMatchObject({ phase: 'paused', heldBy: null, retryAtMs: null });
      // Main is off as it resumes: it takes sub.
      f.engine.resume(0);
      expect(lastAsk(f)).toEqual(['sub']);
    } finally { f.engine.close(); }
  });

  it('keeps a view the server forbids stopped, whatever its health says', async () => {
    const f = track(fixture(undefined, true, undefined, { health: health('live') }));
    try {
      await play(f, f.opened[0].lanes[0]);
      f.reply({ type: 'closed', lane: f.opened[0].lanes[0].lane, reason: 'forbidden' });
      acceptLast(f);
      const before = asks(f);
      f.engine.updateHealth(0, health('offline'));
      f.engine.updateHealth(0, health('live', 'live', { main: { width: 1280, height: 720 } }));
      f.opened[0].listener.disconnected('Lost');
      f.advance(60_000);
      expect(asks(f)).toBe(before);
      expect(state(f)).toMatchObject({ phase: 'stopped', heldBy: 'forbidden' });
    } finally { f.engine.close(); }
  });

  it('runs no more timers and sends nothing more over a healthy minute than before recovery was added', async () => {
    const f = track(fixture(undefined, true, 30_000, { health: health('live') }));
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const [main] = f.opened[0].lanes;
      f.timing(main);
      const timeouts = vi.spyOn(globalThis, 'setTimeout');
      const before = asks(f);
      for (let i = 1; i <= 1_200; i++) {
        await f.picture(main, i, { key: i % 20 === 1 });
        f.advance(50);
      }
      // Measured on the code before this package (2169cba): the same view over the same minute armed 1,199 timers
      // (its draw deadlines and the decoder's output watch) and sent nothing.
      expect({ timers: timeouts.mock.calls.length, sent: asks(f) - before, drawn: f.engine.stats()[0].drawn > 1_000 })
        .toEqual({ timers: 1_199, sent: 0, drawn: true });
      expect(state(f)).toMatchObject({ phase: 'live', heldBy: null, retryAtMs: null });
    } finally { f.engine.close(); }
  });
});

it('counts the media bytes of every picture taken for the view once, for the stream on screen and the one switched to', async () => {
  const f = fixture(undefined, true, 15_000);
  try {
    const send = (lane: Lane, sequence: number, bytes: number, key = false) => f.opened.at(-1)!.listener.record({ lane: lane.lane, epoch: 1, payload: {
      kind: 'picture', sequence, ptsUs: monotonicUs(), dtsUs: monotonicUs(), arrivalUs: monotonicUs(), captureUs: null, ageUs: 0, key, reset: false,
      still: false, liveEdge: true, codec: 'avc', width: 2, height: 2,
      config: key ? Uint8Array.of(1, 100, 0, 31, 255, 0, 0) : new Uint8Array(), data: new Uint8Array(bytes),
    } }, 0);
    expect(f.engine.stats()[0].receivedBytes).toBe(0);
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const [main] = f.opened[0].lanes;
    f.timing(main);
    send(main, 1, 900, true);
    for (let i = 0; i < 5; i++) await Promise.resolve();
    f.frame();
    expect(f.engine.stats()[0].drawn).toBe(1);
    send(main, 2, 100);
    // A picture that arrives after a gap, before the next keyframe, is still media received.
    send(main, 4, 50);
    expect(f.engine.stats()[0].receivedBytes).toBe(907 + 100 + 50);
    f.engine.select(0, 'sub');
    const sub = f.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
    f.accept();
    f.timing(sub);
    send(sub, 1, 300, true);
    send(main, 5, 70);
    expect(f.engine.stats()[0].receivedBytes).toBe(1057 + 307 + 70);
    // A lane that is neither on screen nor wanted counts nothing; nor does a record that is not a picture.
    f.opened.at(-1)!.listener.record({ lane: 999, epoch: 1, payload: { kind: 'timing', periodUs: 0, delayUs: 0 } }, 0);
    send({ ...main, lane: 999 }, 1, 5_000, true);
    f.tracks(sub, monotonicUs(), []);
    expect(f.engine.stats()[0].receivedBytes).toBe(1434);
  } finally { f.engine.close(); }
});

describe('a zoomed picture', () => {
  const view = { x: 0.25, y: 0.5, w: 0.25, h: 0.25 };
  const closed = (frame: VideoFrame) => (frame.close as ReturnType<typeof vi.fn>).mock.calls.length;
  /** Draws the part `view` on the whole canvas, as an open camera asks: a zoom changes nothing else. */
  const zoom = (f: Fixture, view: PictureView | null) => f.engine.place(0, { size: { width: 960, height: 540 }, view, picture: { width: 960, height: 540 } });

  it('keeps the last picture drawn with keepPicture, draws it again at once in a new view, and lets it go when closed', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    const [main] = f.opened[0].lanes;
    await play(f, main, 1);
    expect(f.drawImage).toHaveBeenCalledTimes(1);
    const first = f.frames[0];
    expect(closed(first)).toBe(0);
    zoom(f, view);
    // At once, from the kept picture: only the part shown, into the whole canvas.
    expect(f.drawImage).toHaveBeenCalledTimes(2);
    expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([first, 480, 540, 480, 270, 0, 0, 960, 540]);
    await f.picture(main, 2);
    f.frame();
    // The next picture is drawn in the view too, and the one it replaces is let go.
    expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[1], 480, 540, 480, 270, 0, 0, 960, 540]);
    expect(closed(first)).toBe(1);
    // Paused, the picture on screen stays and is drawn again for a new view; closing lets it go.
    f.engine.pause(0);
    expect(closed(f.frames[1])).toBe(0);
    zoom(f, null);
    expect(f.drawImage).toHaveBeenCalledTimes(4);
    expect(f.drawImage).toHaveBeenLastCalledWith(f.frames[1], 0, 0, 960, 540);
    f.engine.close();
    expect(closed(f.frames[1])).toBe(1);
  });

  /** Three pictures of a box that moves to the right: drawn at the third at 480, 135, 480 × 270 on the 960 × 540 canvas. */
  async function boxed(f: Fixture) {
    const [lane] = f.opened[0].lanes;
    const start = monotonicUs();
    const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .5, height: .5 };
    f.timing(lane);
    f.tracks(lane, start + 50_000, [{ op: 'measured', id: 'box', box }]);
    f.tracks(lane, start + 100_000, [{ op: 'measured', id: 'box', box: { ...box, x: .5 } }]);
    for (const [i, pts] of [start, start + 50_000, start + 100_000].entries()) {
      await f.picture(lane, i + 1, { pts });
      f.frame();
    }
    expect(f.strokeRect).toHaveBeenLastCalledWith(480, 135, 480, 270);
  }

  it('draws the kept picture again for a new view after the tab was hidden and shown with no new picture', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    try {
      await boxed(f);
      f.engine.setVisible(false);
      f.engine.setVisible(true);
      zoom(f, { x: 0.5, y: 0, w: 0.5, h: 0.5 });
      expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[2], 960, 0, 960, 540, 0, 0, 960, 540]);
      expect(f.strokeRect).toHaveBeenLastCalledWith(0, 270, 960, 540);
    } finally { f.engine.close(); }
  });

  it('keeps the boxes of the frozen picture when the connection drops, as at 1×, and draws them again for a new view', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    try {
      await boxed(f);
      f.opened.at(-1)!.listener.disconnected('Connection lost');
      zoom(f, { x: 0.5, y: 0, w: 0.5, h: 0.5 });
      expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[2], 960, 0, 960, 540, 0, 0, 960, 540]);
      expect(f.strokeRect).toHaveBeenLastCalledWith(0, 270, 960, 540);
    } finally { f.engine.close(); }
  });

  it('draws the kept picture again at a new canvas size, its boxes placed and drawn afresh at their usual width', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    try {
      const [lane] = f.opened[0].lanes;
      const start = monotonicUs();
      const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .5, height: .5 };
      f.timing(lane);
      f.tracks(lane, start + 50_000, [{ op: 'measured', id: 'box', box }]);
      f.tracks(lane, start + 100_000, [{ op: 'measured', id: 'box', box: { ...box, x: .5 } }]);
      for (const [i, pts] of [start, start + 50_000, start + 100_000].entries()) {
        await f.picture(lane, i + 1, { pts });
        f.frame();
      }
      expect(f.strokeRect).toHaveBeenLastCalledWith(480, 135, 480, 270);
      f.engine.resize(0, { width: 480, height: 270 });
      expect(f.drawImage).toHaveBeenLastCalledWith(f.frames[2], 0, 0, 480, 270);
      // The 2 px line's edges on pixel boundaries (67.5 to 68, 202.5 to 203).
      expect(f.strokeRect).toHaveBeenLastCalledWith(240, 68, 240, 135);
      const places = (f.engine as unknown as { slots: { places: { canvas: number[]; line: number }[] }[] }).slots[0].places;
      expect(places).toEqual([expect.objectContaining({ canvas: [240, 68, 240, 135], line: 2 })]);
    } finally { f.engine.close(); }
  });

  it('draws the kept picture’s boxes again for a new device pixel ratio and for the part a framed tile shows', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    try {
      const [lane] = f.opened[0].lanes;
      const start = monotonicUs();
      const box = { classCode: 1, confidence: 1, x: .25, y: .25, width: .25, height: .5 };
      f.timing(lane);
      f.tracks(lane, start + 50_000, [{ op: 'measured', id: 'box', box }]);
      f.tracks(lane, start + 100_000, [{ op: 'measured', id: 'box', box }]);
      for (const [i, pts] of [start, start + 50_000, start + 100_000].entries()) {
        await f.picture(lane, i + 1, { pts });
        f.frame();
      }
      const stats = () => f.engine.stats()[0].boxes;
      const place = () => (f.engine as unknown as { slots: { places: { line: number; label: unknown; notch: unknown }[] }[] }).slots[0].places[0];
      // 960 CSS px: medium, 2 px, labelled.
      expect(stats()).toMatchObject({ drawn: 1, tier: 'm', labels: 1 });
      expect(place()).toMatchObject({ line: 2, label: { text: 'PERSON' } });
      // The same canvas on a 2× screen is 480 CSS px wide: medium still, labelled, its 2 px line 4 of its pixels.
      f.engine.resize(0, { width: 960, height: 540, ratio: 2 });
      expect(place()).toMatchObject({ line: 4, label: { text: 'PERSON' } });
      // At 3× it is 320 px: small, a 4.5 px line, no label.
      f.engine.resize(0, { width: 960, height: 540, ratio: 3 });
      expect(stats()).toMatchObject({ drawn: 1, tier: 's', labels: 0 });
      expect(place()).toMatchObject({ line: 4.5, label: null });
      // Measured 480 CSS px at 1.33×: 638 pixels, which read back would be 479.7 px; the measured width counts, so medium
      // and labelled. Then 479.9 CSS px, the same 638 pixels: drawn again, small and unlabelled.
      f.engine.resize(0, { width: 638, height: 359, ratio: 1.33, css: { width: 480, height: 270 } });
      expect(stats()).toMatchObject({ drawn: 1, tier: 'm', labels: 1 });
      f.engine.resize(0, { width: 638, height: 359, ratio: 1.33, css: { width: 479.9, height: 269.9 } });
      expect(stats()).toMatchObject({ drawn: 1, tier: 's', labels: 0 });
      // The right half at 1×, the box at the left wholly outside it: it gets a notch where Fill cut it off, none where a
      // zoom did, at once either way.
      const half = { size: { width: 480, height: 540, ratio: 1 }, view: { x: 0.5, y: 0, w: 0.5, h: 1 }, picture: { width: 960, height: 540 } };
      f.engine.place(0, { ...half, marks: true });
      expect(stats()).toMatchObject({ drawn: 1, notches: 1, labels: 0 });
      expect(place()).toMatchObject({ notch: { edge: 'left' } });
      f.engine.place(0, half);
      expect(stats()).toMatchObject({ notches: 0 });
      f.engine.place(0, { size: { width: 960, height: 540, ratio: 1 }, view: null, picture: { width: 960, height: 540 } });
      expect(stats()).toMatchObject({ notches: 0, labels: 1 });
    } finally { f.engine.close(); }
  });

  it('counts the kept picture in the view’s decoded budget and its decodedBytes until it is replaced or let go', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    const memory = (f.engine as unknown as { slots: { memory: { retained: number } }[] }).slots[0].memory;
    const [lane] = f.opened[0].lanes;
    f.timing(lane);
    await f.picture(lane, 1, { bytes: 1_000 });
    f.frame();
    expect(f.engine.stats()[0].decodedBytes).toBe(1_000);
    expect(memory.retained).toBe(1_000);
    // The next picture takes its place; the one it replaces gives its place back.
    await f.picture(lane, 2, { bytes: 3_000 });
    f.frame();
    expect(f.engine.stats()[0].decodedBytes).toBe(3_000);
    expect(memory.retained).toBe(3_000);
    f.engine.close();
    expect(memory.retained).toBe(0);
  });

  it('lets the pool take the kept picture back: its frame closes and its place goes, and the next picture draws', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    try {
      const memory = (f.engine as unknown as { slots: { memory: { retained: number; letGoKept(): boolean } }[] }).slots[0].memory;
      const [lane] = f.opened[0].lanes;
      f.timing(lane);
      await f.picture(lane, 1, { bytes: 1_000 });
      f.frame();
      expect(memory.retained).toBe(1_000);
      expect(memory.letGoKept()).toBe(true);
      expect(closed(f.frames[0])).toBe(1);
      expect(memory.retained).toBe(0);
      expect(f.engine.stats()[0].decodedBytes).toBe(0);
      // A zoom now has nothing to draw again; the next picture is drawn through it.
      const drawn = f.drawImage.mock.calls.length;
      zoom(f, view);
      expect(f.drawImage).toHaveBeenCalledTimes(drawn);
      await f.picture(lane, 2, { bytes: 1_000 });
      f.frame();
      expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[1], 480, 540, 480, 270, 0, 0, 960, 540]);
      expect(memory.letGoKept()).toBe(true);
      expect(memory.letGoKept()).toBe(false);
    } finally { f.engine.close(); }
  });

  it('lets go of the kept picture when closed', async () => {
    const f = fixture(undefined, true, undefined, { keepPicture: true });
    await play(f, f.opened[0].lanes[0], 1);
    f.engine.close();
    expect(closed(f.frames[0])).toBe(1);
  });

  it('keeps nothing without keepPicture: a new view is drawn from the next picture', async () => {
    const f = fixture();
    const [main] = f.opened[0].lanes;
    await play(f, main, 1);
    expect(closed(f.frames[0])).toBe(1);
    zoom(f, view);
    expect(f.drawImage).toHaveBeenCalledTimes(1);
    await f.picture(main, 2);
    f.frame();
    expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[1], 480, 540, 480, 270, 0, 0, 960, 540]);
    f.engine.close();
  });

  /** What a tile's canvas of `width` × `height` holds when it shows the part `view` of the picture, at one device pixel a CSS pixel. */
  const placed = (width: number, height: number, view: PictureView | null): TilePlace => ({
    size: { width, height, ratio: 1, css: { width, height } }, view, picture: { width: Math.round(width / (view?.w ?? 1)), height: Math.round(height / (view?.h ?? 1)) },
  });
  const middle = { x: 0.25, y: 0, w: 0.5, h: 1 };

  it('chooses a cropped tile’s stream by the whole picture’s size, from the start and as it changes, whatever its canvas’s', async () => {
    // A 320 × 180 canvas holding a quarter of a picture 1280 wide, past the 640 × 360 sub stream.
    const f = track(fixture(undefined, true, undefined, { health: health('live'), tile: placed(320, 180, view) }));
    try {
      expect(lastAsk(f)).toEqual(['main']);
      await play(f, laneOf(f, 'main'));
      expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[0], 480, 540, 480, 270, 0, 0, 960, 540]);
      const before = asks(f);
      // Another part of the same picture, and a smaller canvas for the same picture, ask for nothing.
      f.engine.place(0, placed(320, 180, { ...view, x: 0 }));
      f.engine.place(0, placed(160, 90, { ...view, w: 0.125, h: 0.125 }));
      expect(asks(f)).toBe(before);
      f.engine.place(0, placed(320, 180, null));
      expect(lastAsk(f)).toContain('sub');
    } finally { f.engine.close(); }
  });

  it('takes a tile’s part, canvas size and picture size together: the next picture is drawn with all three', async () => {
    const f = fixture(undefined, true, undefined, { tile: placed(960, 540, null) });
    const [main] = f.opened[0].lanes;
    try {
      await play(f, main, 1);
      const painted = f.drawImage.mock.calls.length;
      f.engine.place(0, placed(300, 600, { x: 0.36, y: 0, w: 0.28125, h: 1 }));
      expect([f.canvas.width, f.canvas.height]).toEqual([300, 600]);
      // No copy could be made here (no OffscreenCanvas), so nothing is drawn until the next picture, and then once.
      expect(f.drawImage).toHaveBeenCalledTimes(painted);
      await f.picture(main, 2);
      f.frame();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      const [, x, y, w, h] = f.drawImage.mock.lastCall!;
      expect([x, y, w, h].map((value) => Math.round(value) || 0)).toEqual([-384, 0, 1067, 600]);
      expect(f.engine.probe(0)?.offProportion).toBeLessThan(0.01);
    } finally { f.engine.close(); }
  });

  it('keeps a framed tile’s pictures so each step is drawn at once, and lets the kept one go as soon as the drag ends', async () => {
    const f = fixture(undefined, true, undefined, { tile: placed(960, 540, null) });
    const [main] = f.opened[0].lanes;
    try {
      await play(f, main, 1);
      expect(closed(f.frames[0])).toBe(1);
      f.engine.place(0, placed(960, 540, null), true);
      await f.picture(main, 2);
      f.frame();
      expect(closed(f.frames[1])).toBe(0);
      const painted = f.drawImage.mock.calls.length;
      f.engine.place(0, placed(960, 540, view), true);
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      expect(asCrop(f.drawImage.mock.lastCall!, 960, 540)).toEqual([f.frames[1], 480, 540, 480, 270, 0, 0, 960, 540]);
      // Let go with the drag, not with the next picture, which may never come.
      f.engine.place(0, placed(960, 540, view), false);
      expect(closed(f.frames[1])).toBe(1);
      await f.picture(main, 3);
      f.frame();
      expect(closed(f.frames[2])).toBe(1);
    } finally { f.engine.close(); }
  });

  it('draws what a stopped camera’s tile holds again for each new part and size, always from its last picture', async () => {
    const copies = canvasCopies();
    const f = fixture(undefined, true, undefined, { tile: placed(960, 540, middle) });
    const at = () => f.drawImage.mock.lastCall!.slice(1).map((value: number) => Math.round(value));
    try {
      await play(f, f.opened[0].lanes[0], 1);
      expect(copies).toHaveLength(0);
      // The part a tenth of the picture further left: what is held moves right by a fifth of the canvas.
      f.engine.place(0, placed(960, 540, { ...middle, x: 0.15 }), true);
      expect(at()).toEqual([192, 0, 960, 540]);
      // Pressing W for a moment: the whole picture, black beside what was held.
      f.engine.place(0, placed(800, 450, null));
      expect(at()).toEqual([200, 0, 400, 450]);
      f.engine.place(0, placed(480, 270, middle));
      expect(at()).toEqual([0, 0, 480, 270]);
      // Back where it began, it is the drawing itself, unscaled, and it was copied once in all.
      f.engine.place(0, placed(960, 540, middle));
      expect(at()).toEqual([0, 0]);
      expect(copies).toHaveLength(1);
    } finally { f.engine.close(); }
  });

  it('never leaves a stopped tile’s old boxes where turning boxes off can’t take them away', async () => {
    canvasCopies();
    const f = fixture(undefined, true, undefined, { tile: placed(960, 540, null) });
    try {
      await boxed(f);
      // Another part at the same size, as when the camera's proportions are learnt late.
      f.engine.place(0, placed(960, 540, { x: 0.5, y: 0, w: 0.5, h: 0.5 }));
      expect(f.engine.stats()[0].boxes.drawn).toBe(1);
      const stroked = f.strokeRect.mock.calls.length, painted = f.drawImage.mock.calls.length;
      setBoxSettings({ ...DEFAULT_BOX_SETTINGS, on: false });
      f.engine.boxesChanged();
      expect(f.drawImage).toHaveBeenCalledTimes(painted + 1);
      expect(f.strokeRect).toHaveBeenCalledTimes(stroked);
      expect(f.engine.stats()[0].boxes.drawn).toBe(0);
    } finally {
      setBoxSettings(DEFAULT_BOX_SETTINGS);
      f.engine.close();
    }
  });

  it.each([
    ['a wide tile of a 16:9 camera', 900, 270, 16 / 9], ['a tall tile of a 16:9 camera', 200, 800, 16 / 9], ['a wide tile of a 9:16 camera', 900, 500, 9 / 16],
  ] as const)('goes by the picture’s own proportions for what is not moving, not the tile’s: %s', async (_what, w, h, aspect) => {
    const at = vi.spyOn(Overlays.prototype, 'at');
    const part = shownPart(pictureBox(w, h, { cs: 1, rs: 1 }, null, aspect, 0), w, h);
    const f = fixture(undefined, true, undefined, { tile: placed(w, h, part) });
    try {
      f.engine.place(0, placed(w, h, part));
      await play(f, f.opened[0].lanes[0], 1);
      expect(at.mock.lastCall![1]).toBeCloseTo(1 / aspect, 2);
    } finally { f.engine.close(); }
  });

});

// The camera view's notes about its stream ("Stepped down to sub" and "Decoder failure"). The
// engine says why it shows a stream other than the one it would choose: stepped down to sub with the share of
// pictures late or dropped that decided it, Slow on main when pictures fall behind with no sub stream to step down to,
// or a stream this browser cannot play with its codec and size. Try 4K again goes back to main; Keep SD pins sub.
describe('why the view shows the stream it shows', () => {
  const large = { width: 1920, height: 1080 };
  /** One picture on main, then none drawn: after the first five seconds, which don't count, four more step the view down. */
  async function pressed(f: Fixture) {
    const main = laneOf(f, 'main');
    await play(f, main);
    for (let i = 0; i < 8; i++) f.advance(1_000);
    expect(f.engine.stats()[0]).toMatchObject({ reason: 'size', note: null });
    f.advance(1_000);
  }

  it('steps down to sub with the share of pictures late, goes back to main on Try 4K again, and keeps sub when pinned', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live') }));
    try {
      await pressed(f);
      expect(lastAsk(f)).toContain('sub');
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      // No picture was drawn in the seconds that stepped it down: no share to give.
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure', note: { kind: 'stepped-down', latePercent: null } });
      acceptLast(f);
      // Try 4K again: main is asked for at once, and the note goes with the step-down.
      f.engine.tryMain(0);
      expect(lastAsk(f)).toContain('main');
      expect(f.engine.stats()[0].note).toBeNull();
      acceptLast(f);
      f.advance(300);
      await play(f, laneOf(f, 'main'));
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', note: null });
      // Behind again: down again, and Keep SD pins sub with no note.
      acceptLast(f);
      for (let i = 0; i < 9; i++) f.advance(1_000);
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0].note).toMatchObject({ kind: 'stepped-down' });
      acceptLast(f);
      f.engine.select(0, 'sub');
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'application', note: null });
    } finally { f.engine.close(); }
  });

  // From pictures really drawn late, through the engine's own counters, with no share injected.
  it('gives the share of pictures late when pictures were drawn and counted late', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live') }));
    try {
      f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
      const main = laneOf(f, 'main');
      f.timing(main);
      // Ten pictures a second, every fourth 90 ms behind the server's clock (past the 65 ms bound), the others 20 ms:
      // in order, and a quarter late.
      for (let i = 1; i <= 200 && lastAsk(f).length === 1; i++) {
        await f.picture(main, i, { pts: monotonicUs() - (i % 4 === 0 ? 90_000 : 20_000) });
        f.frame();
        f.advance(100);
      }
      const { late, scoredDrawn, dropped } = f.engine.stats()[0];
      expect(late).toBeGreaterThan(0);
      expect(late / (scoredDrawn + dropped)).toBeGreaterThan(0.2);
      expect(lastAsk(f)).toContain('sub');
      acceptLast(f);
      const sub = laneOf(f, 'sub');
      f.timing(sub);
      for (let i = 1; i <= 20 && f.engine.stats()[0].profile !== 'sub'; i++) {
        await f.picture(sub, i, { pts: monotonicUs() - 20_000 });
        f.frame();
        f.advance(100);
      }
      const note = f.engine.stats()[0].note;
      expect(note).toMatchObject({ kind: 'stepped-down' });
      expect(note?.kind === 'stepped-down' ? note.latePercent : null).toBeGreaterThanOrEqual(20);
      expect(note?.kind === 'stepped-down' ? note.latePercent : null).toBeLessThanOrEqual(30);
    } finally { f.engine.close(); }
  });

  it('with no sub stream stays on main and says Slow, with the share late', async () => {
    const noSub = health('live', 'disabled');
    noSub.sub.warnings = ['no_sub'];
    const f = track(fixture(large, true, undefined, { health: noSub, keepPicture: true }));
    try {
      await pressed(f);
      expect(lastAsk(f)).toEqual(['main']);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', note: { kind: 'slow', latePercent: null } });
    } finally { f.engine.close(); }
  });

  it('with a sub stream health calls unusable (no_sub) stays on main and says Slow, rather than stepping down to it', async () => {
    const unusable = health('live');
    unusable.sub.warnings = ['no_sub'];
    const f = track(fixture(large, true, undefined, { health: unusable }));
    try {
      await pressed(f);
      expect(lastAsk(f)).toEqual(['main']);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', note: { kind: 'slow', latePercent: null } });
    } finally { f.engine.close(); }
  });

  it('with the sub stream offline stays on main and says Slow, rather than stepping down to a dead stream', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live', 'offline') }));
    try {
      await pressed(f);
      expect(lastAsk(f)).toEqual(['main']);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', note: { kind: 'slow', latePercent: null } });
    } finally { f.engine.close(); }
  });

  it('asks for the live stream when the other is offline, main or sub, and goes back when it is live again', async () => {
    // Main offline, sub live: drawn large, the usual rule would ask for main.
    const f = track(fixture(large, true, undefined, { health: health('offline', 'live') }));
    try {
      expect(lastAsk(f)).toEqual(['sub']);
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', note: null });
      f.engine.updateHealth(0, health('live'));
      expect(lastAsk(f)).toContain('main');
    } finally { f.engine.close(); }
    // Sub offline, main live: drawn small, the usual rule would ask for sub.
    const g = track(fixture(small, true, undefined, { health: health('live', 'offline') }));
    try {
      expect(lastAsk(g)).toEqual(['main']);
      g.engine.updateHealth(0, health('live'));
      expect(lastAsk(g)).toContain('sub');
    } finally { g.engine.close(); }
  });

  it('names the stream this browser cannot play, its codec and size, and the stream it plays instead', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live', 'live', { main: { width: 3840, height: 2160 } }) }));
    try {
      f.engine.updateHealth(0, { ...health('live', 'live', { main: { width: 3840, height: 2160 } }), main: { ...health('live').main, probe: { codec: 'hevc', width: 3840, height: 2160 } } as StreamHealth });
      acceptLast(f);
      expect(lastAsk(f)).toEqual(['sub']);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'codec',
        note: { kind: 'codec', stream: 'main', codec: 'hevc', width: 3840, height: 2160, other: 'sub', otherCodec: 'avc', cause: 'browser' } });
      // Use the sub stream: pinned, no note.
      f.engine.select(0, 'sub');
      expect(f.engine.stats()[0]).toMatchObject({ reason: 'application', note: null });
    } finally { f.engine.close(); }
  });
});

// "Too many windows": a hidden tab gives its window's slot back after 20 s, so a window waiting
// for one can take over; shown again, it connects again.
describe('a hidden tab releases its media connection after 20 s', () => {
  it('keeps the connection for 20 s hidden, closes it then, and connects again when shown', async () => {
    const f = fixture();
    try {
      const lane = f.opened[0].lanes[0];
      f.timing(lane);
      await f.picture(lane);
      f.frame();
      f.engine.setVisible(false);
      f.advance(19_900);
      expect(f.channels[0].close).not.toHaveBeenCalled();
      f.advance(200);
      // At once, not kept for the next screen: the slot is wanted back.
      expect(f.channels[0].close.mock.calls).toEqual([[true]]);
      expect(f.opened).toHaveLength(1);
      f.advance(60_000);
      expect(f.opened).toHaveLength(1);
      f.engine.setVisible(true);
      expect(f.opened).toHaveLength(2);
      expect(f.opened[1].lanes.map(({ camera_id }) => camera_id)).toEqual(['camera-0']);
    } finally { f.engine.close(); }
  });

  it('closed while the tab shows, lets the connection be kept for the next screen; closed while hidden, it does not', () => {
    for (const visible of [true, false]) {
      const f = fixture();
      f.engine.setVisible(visible);
      f.engine.close();
      expect(f.channels[0].close.mock.calls).toEqual([[!visible]]);
    }
  });

  it('shown again within 20 s, it keeps the connection it has', async () => {
    const f = fixture();
    try {
      f.engine.setVisible(false);
      f.advance(15_000);
      f.engine.setVisible(true);
      f.advance(30_000);
      expect(f.channels[0].close).not.toHaveBeenCalled();
      expect(f.opened).toHaveLength(1);
    } finally { f.engine.close(); }
  });
});

describe('live view with long keyframe gaps', () => {
  const large = { width: 1920, height: 1080 };

  it('bridges with SD while 4K waits for its first live keyframe after a retained still, never steps down, and cuts over to 4K when the keyframe arrives', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      // Server sends only the retained 4K keyframe (still: true) because the long GOP was truncated.
      await f.picture(main, 1, { key: true, reset: true, still: true, liveEdge: false, width: 3840, height: 2160 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ drawn: 1, profile: 'main', waitingForKey: true });
      // Bridge opens sub alongside main right away so live SD plays while main waits for its next keyframe.
      expect(lastAsk(f).sort()).toEqual(['main', 'sub']);
      acceptLast(f);
      const sub = laneOf(f, 'sub');
      f.timing(sub);
      // 16 seconds pass with live SD pictures every second and no 4K keyframe yet.
      for (let s = 1; s <= 16; s++) {
        await f.picture(sub, s, { key: s === 1, reset: s === 1, pts: monotonicUs(), width: 704, height: 480 });
        f.frame();
        f.advance(1_000);
      }
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', stepDowns: 0, note: null, waitingForKey: true });
      expect(lastAsk(f).sort()).toEqual(['main', 'sub']);
      // At 16 s, 4K sends its live keyframe: cuts over to main and drops sub.
      await f.picture(main, 2, { key: true, reset: true, still: false, liveEdge: true, pts: monotonicUs(), width: 3840, height: 2160 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', width: 3840, height: 2160, waitingForKey: false, note: null, stepDowns: 0 });
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  it('keeps the accepted main wait and still after the SD bridge is refused', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true }));
    const main = laneOf(f, 'main');
    f.timing(main);
    const stillPts = monotonicUs();
    await f.picture(main, 1, { still: true, reset: true, pts: stillPts });
    f.frame();
    expect(lastAsk(f)).toEqual(['main', 'sub']);
    expect(f.edits).toHaveLength(1);

    f.reply({ type: 'rejected', request: f.edits[0].request, error: { code: 'invalid_value', message: 'Too many lanes.' } });
    f.advance(10_000);
    expect(f.edits).toHaveLength(1);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', waitingForKey: true, drawn: 1, lastPtsUs: stillPts });

    // A fresh live key ends the refused wait. Main is still bound and can draw it on the same lane.
    await f.picture(main, 2, { key: true, pts: monotonicUs() });
    f.frame();
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', waitingForKey: false, drawn: 2 });
    f.timing(main, 2);
    await f.picture(main, 1, { epoch: 2, still: true, reset: true, pts: monotonicUs() });
    f.frame();
    expect(f.edits).toHaveLength(2);
    expect(lastAsk(f)).toEqual(['main', 'sub']);
  });

  it('opens an SD bridge after waiting for a first 4K keyframe with no still, then switches to 4K when it arrives', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      expect(lastAsk(f)).toEqual(['main']);
      // After 1.5 s without a live 4K picture, opens sub alongside main.
      f.advance(1_600);
      expect(lastAsk(f).sort()).toEqual(['main', 'sub']);
      acceptLast(f);
      const sub = laneOf(f, 'sub');
      f.timing(sub);
      await f.picture(sub, 1, { key: true, reset: true, pts: monotonicUs(), width: 704, height: 480 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', waitingForKey: true, note: null });
      f.advance(8_000);
      await f.picture(main, 1, { key: true, reset: true, pts: monotonicUs(), width: 3840, height: 2160 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', waitingForKey: false, note: null });
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  it.each([500, 2_000])('arms the bridge when sub becomes live %d ms into a main key wait', (elapsed) => {
    const f = track(fixture(large, true, undefined, { health: health('live', 'connecting'), keepPicture: true }));
    f.timing(laneOf(f, 'main'));
    f.advance(elapsed);
    expect(lastAsk(f)).toEqual(['main']);

    f.engine.updateHealth(0, health('live'));
    if (elapsed < 1_500) {
      f.advance(1_500 - elapsed - 1);
      expect(lastAsk(f)).toEqual(['main']);
    }
    f.advance(1);
    expect(lastAsk(f)).toEqual(['main', 'sub']);
    expect(f.engine.stats()[0]).toMatchObject({ waitingForKey: true, drawn: 0 });
  });

  it('keeps the retained 4K picture without decoder pressure or Slow when no sub stream is available', async () => {
    const noSub = health('live', 'disabled');
    noSub.sub.warnings = ['no_sub'];
    const f = track(fixture(large, true, undefined, { health: noSub, keepPicture: true }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      await f.picture(main, 1, { key: true, reset: true, still: true, liveEdge: false, width: 3840, height: 2160 });
      f.frame();
      for (let s = 0; s < 16; s++) f.advance(1_000);
      expect(lastAsk(f)).toEqual(['main']);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', waitingForKey: true, note: null, stepDowns: 0 });
    } finally { f.engine.close(); }
  });

  it('leaves one damaged picture out and shows the next, with no wait for a key and no other stream (LIVESTALL)', async () => {
    let failNext = false;
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true, failDecode: () => {
      if (!failNext) return false;
      failNext = false;
      return true;
    } }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      await f.picture(main, 1, { key: true, reset: true, pts: monotonicUs() });
      f.frame();
      failNext = true;
      await f.picture(main, 2, { key: false, pts: monotonicUs() + 1 });
      for (let i = 0; i < 20; i++) await Promise.resolve();
      f.advance(70);
      expect(f.engine.stats()[0]).toMatchObject({ drawn: 1, dropped: 0, decoderErrors: 0, decoderRepairs: 0, waitingForKey: false });
      await f.picture(main, 3, { key: false, pts: monotonicUs() });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', drawn: 2, dropped: 0, excluded: 1, decoderRepairs: 1, stepDowns: 0, waitingForKey: false });
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  /**
   * Ten pictures a second for `seconds` on `lane`, each shown `lateMs` after its time. Every `damageEvery`th is damaged,
   * and the new decoder is ready 200 ms after it: the picture after it waits 100 ms, and is late only for that.
   */
  async function damagedStream(options: { keepPicture?: boolean; tile?: LiveTarget['place'] } = {}) {
    let failNext = false;
    let release: (() => void) | undefined;
    let slow = false;
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: options.keepPicture ?? true, tile: options.tile,
      support: () => slow ? new Promise<void>((resolve) => { release = resolve; }) : undefined,
      failDecode: () => { const fail = failNext; failNext = false; return fail; } }));
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const settle = async () => { for (let i = 0; i < 200; i++) await Promise.resolve(); };
    let sequence = 0;
    const run = async (lane: Lane, seconds: number, damageEvery: number, lateMs = 0) => {
      const from = sequence;
      for (let n = 0; n < seconds * 10; n++) {
        const damaged = damageEvery > 0 && n % damageEvery === damageEvery - 5;
        if (damaged) failNext = slow = true;
        await f.picture(lane, ++sequence, { key: sequence - from === 1 || n % 20 === 0, pts: monotonicUs() - lateMs * 1000 });
        await settle();
        f.advance(100);
        if (damageEvery > 0 && n % damageEvery === damageEvery - 4) {
          slow = false;
          release?.();
          release = undefined;
          await settle();
          f.frame();
        }
      }
    };
    return { f, run };
  }

  it('does not step down for pictures late only because a damaged one was left out (LIVESTALL)', async () => {
    const { f, run } = await damagedStream();
    const main = laneOf(f, 'main');
    f.timing(main);
    await run(main, 12, 10);
    const stats = f.engine.stats()[0];
    expect(stats.decoderRepairs).toBe(12);
    // They were late, and are counted so; they don't say the computer is slow.
    expect(stats.late + stats.dropped).toBeGreaterThanOrEqual(12);
    expect(stats).toMatchObject({ profile: 'main', reason: 'size', decoderErrors: 0 });
    expect(lastAsk(f)).toEqual(['main']);
  });

  it('still steps down when every picture is late, however often one is damaged (LIVESTALL)', async () => {
    const { f, run } = await damagedStream();
    const main = laneOf(f, 'main');
    f.timing(main);
    // Less late than a repair holds a picture up: that excuses only the ones it held.
    await run(main, 13, 10, 150);
    expect(f.engine.stats()[0].decoderRepairs).toBeGreaterThanOrEqual(4);
    expect(lastAsk(f)).toContain('sub');
    expect(f.engine.stats()[0].reason).toBe('decoder-pressure');
  });

  // On a line of 140 ms every tile of a grid went to its small stream within half a minute (2026-12-29).
  it('does not step down for the time pictures are on their way, and does for more than that', async () => {
    const asked = async (rttUs: number, lateMs: number) => {
      const { f, run } = await damagedStream();
      f.clock.mockReturnValue({ offsetUs: 0, rttUs, uncertaintyUs: 1 });
      const main = laneOf(f, 'main');
      f.timing(main);
      await run(main, 13, 0, lateMs);
      expect(f.engine.stats()[0].late).toBeGreaterThan(50);
      return lastAsk(f);
    };
    expect(await asked(180_000, 90)).toEqual(['main']);
    expect(await asked(1, 90)).toContain('sub');
    expect(await asked(180_000, 200)).toContain('sub');
  });

  // On a line of 140 ms that loses 0.2%, five of nine tiles went to their small streams as this computer's fault (2026-12-30).
  it('does not hold it against the decoder that a grid tile’s pictures come late, only what it takes from then on', async () => {
    const asked = async (tile: boolean, busy: boolean) => {
      const { f, run } = await damagedStream(tile ? { tile: { size: large, view: null, picture: large } } : {});
      const main = laneOf(f, 'main');
      f.timing(main);
      f.engine.lineTiles(2, busy);
      // The first 5 s count for nothing.
      await run(main, 11, 0, 900);
      expect(f.engine.stats()[0].late).toBeGreaterThan(50);
      return lastAsk(f);
    };
    expect(await asked(true, false)).toEqual(['main']);
    // One that had no time to take them in may have made them late itself. An open camera steps down for a slow line too.
    expect(await asked(true, true)).toContain('sub');
    expect(await asked(false, false)).toContain('sub');
  });

  // On the owner's kind of line one tile of nine went small for a quarter of a minute as the grid opened (2026-12-30).
  it('does not judge the decoder of a grid tile by the rush it begins with', async () => {
    const { f, run } = await damagedStream({ tile: { size: large, view: null, picture: large } });
    const main = laneOf(f, 'main');
    f.timing(main);
    // Late by this computer's doing, as far as anyone can tell.
    f.engine.lineTiles(2, true);
    await run(main, 5, 0, 900);
    expect(lastAsk(f)).toEqual(['main']);
    await run(main, 6, 0, 900);
    expect(lastAsk(f)).toContain('sub');
  });

  /** `fps` pictures a second on main for `seconds`, every `damageEvery`th damaged, from a decoder that takes its time. */
  async function slowStream(decoder: { takes: number; holds: number }, fps: number, keyEvery: number, damageEvery: number, seconds: number, setUpMs = 0) {
    const damaged = new Set<number>();
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true, decoder,
      support: () => setUpMs ? new Promise<void>((resolve) => { setTimeout(resolve, setUpMs); }) : undefined,
      failDecode: (timestamp) => damaged.has(timestamp) }));
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const main = laneOf(f, 'main');
    f.timing(main);
    let steppedAt: number | null = null;
    const settle = async () => { for (let i = 0; i < 30; i++) await Promise.resolve(); };
    const step = 1_000 / fps;
    let next = 0, sequence = 0;
    for (let t = 0; t < seconds * 1_000; t += 5) {
      if (t >= next) {
        next += step;
        sequence++;
        if (sequence % damageEvery === 0 && sequence % keyEvery !== 1) damaged.add(monotonicUs());
        await f.picture(main, sequence, { key: sequence % keyEvery === 1, pts: monotonicUs() });
      }
      f.advance(5);
      await settle();
      if (steppedAt === null && f.engine.stats()[0].reason === 'decoder-pressure') steppedAt = t;
    }
    return { f, steppedAt, stats: f.engine.stats()[0] };
  }
  it.each([
    // Late for the picture the decoder holds back, on each of the few pictures between two repairs.
    ['holds a picture back', { takes: 30, holds: 1 }, 15, 8, 4],
    // Too slow for the stream and the repairs: pictures wait outside the decoder through more than one.
    ['falls behind between repairs', { takes: 30, holds: 0 }, 25, 8, 5],
  ] as const)('steps down when a decoder %s and is late by itself, however often a picture is damaged (LIVESTALL)', async (_what, decoder, fps, keyEvery, damageEvery) => {
    const { steppedAt, stats } = await slowStream(decoder, fps, keyEvery, damageEvery, 11, 50);
    expect(steppedAt).not.toBeNull();
    // The first five seconds don't count.
    expect(steppedAt!).toBeLessThan(10_000);
    expect(stats.decoderRepairs).toBeGreaterThan(20);
    expect(stats.decoderErrors).toBe(0);
  });

  it('does not step down for the time a quick enough decoder takes to decode a group again (LIVESTALL)', async () => {
    // Half idle, but for 50 ms to set up and up to 14 pictures at 20 ms each after each of two damaged a second.
    const { steppedAt, stats } = await slowStream({ takes: 20, holds: 0 }, 10, 15, 5, 9, 50);
    expect(steppedAt).toBeNull();
    expect(stats.late).toBeGreaterThan(10);
    expect(stats).toMatchObject({ profile: 'main', reason: 'size', decoderErrors: 0 });
  });

  it('does not excuse a picture dropped for want of room, though it waited for a repair (LIVESTALL)', async () => {
    let failNext = false;
    let release: (() => void) | undefined;
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true,
      support: () => new Promise<void>((resolve) => { release = resolve; }),
      failDecode: () => { const fail = failNext; failNext = false; return fail; } }));
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 1, uncertaintyUs: 1 });
    const settle = async () => { release?.(); for (let i = 0; i < 100; i++) await Promise.resolve(); };
    const main = laneOf(f, 'main');
    f.timing(main);
    await f.picture(main, 1, { key: true });
    await settle();
    f.frame();
    failNext = true;
    await f.picture(main, 2, { pts: monotonicUs() + 1 });
    // More than the view keeps ready, let out at once 10 ms later: some must go, and none of them is late.
    for (let n = 3; n <= 12; n++) await f.picture(main, n, { pts: monotonicUs() + n });
    f.advance(10);
    await settle();
    f.frame();
    expect(f.engine.stats()[0]).toMatchObject({ decoderRepairs: 1, late: 0 });
    expect(f.engine.stats()[0].dropped).toBeGreaterThan(0);
    const [slot] = (f.engine as unknown as { slots: { excused: number }[] }).slots;
    expect(slot.excused).toBeLessThan(f.engine.stats()[0].dropped);
  });

  it('goes back to main after a step down though sub has damaged pictures too (LIVESTALL)', async () => {
    const { f, run } = await damagedStream();
    const main = laneOf(f, 'main');
    f.timing(main);
    await run(main, 13, 0, 300);
    expect(lastAsk(f)).toContain('sub');
    acceptLast(f);
    const sub = laneOf(f, 'sub');
    f.timing(sub);
    await run(sub, 4, 0);
    acceptLast(f);
    expect(f.engine.stats()[0].profile).toBe('sub');
    await run(sub, 20, 50);
    expect(f.engine.stats()[0].decoderRepairs).toBeGreaterThanOrEqual(3);
    expect(lastAsk(f)).toContain('main');
  });

  it('recovers from a 4K decode error by asking for the next keyframe, showing SD meanwhile, and returning to 4K', async () => {
    // Every decode fails, the pictures decoded again too: the decoder itself is failing, not one damaged picture.
    let failing = false;
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true, failDecode: () => failing }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      await f.picture(main, 1, { key: true, reset: true, pts: monotonicUs(), width: 3840, height: 2160 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', drawn: 1, waitingForKey: false });
      // Decode error on a P-frame: resets main to wait for the next keyframe and opens an SD bridge.
      failing = true;
      await f.picture(main, 2, { key: false, reset: false, pts: monotonicUs(), width: 3840, height: 2160 });
      for (let i = 0; i < 20; i++) await Promise.resolve();
      failing = false;
      expect(f.engine.stats()[0]).toMatchObject({ decoderErrors: 1, waitingForKey: true });
      expect(lastAsk(f).sort()).toEqual(['main', 'sub']);
      acceptLast(f);
      const sub = laneOf(f, 'sub');
      f.timing(sub);
      // 16 seconds of non-key P-frames on main (discarded without counting as drops) while SD plays live.
      const droppedBefore = f.engine.stats()[0].dropped;
      for (let s = 1; s <= 16; s++) {
        await f.picture(main, 2 + s, { key: false, reset: false, pts: monotonicUs(), width: 3840, height: 2160 });
        await f.picture(sub, s, { key: s === 1, reset: s === 1, pts: monotonicUs(), width: 704, height: 480 });
        f.frame();
        f.advance(1_000);
      }
      expect(f.engine.stats()[0].dropped).toBe(droppedBefore);
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', stepDowns: 0, note: null, waitingForKey: true });
      // Next 4K keyframe arrives: returns to 4K and drops sub.
      await f.picture(main, 19, { key: true, reset: false, pts: monotonicUs(), width: 3840, height: 2160 });
      f.frame();
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', waitingForKey: false, note: null, stepDowns: 0 });
      expect(lastAsk(f)).toEqual(['main']);
    } finally { f.engine.close(); }
  });

  it('steps down after repeated queue-limit resets between live keys', async () => {
    let overloaded = false;
    const f = track(fixture(large, true, undefined, {
      health: health('live'), keepPicture: true, decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
    }));
    const main = laneOf(f, 'main');
    f.timing(main);
    let sequence = 0;
    for (let gop = 0; gop < 3; gop++) {
      overloaded = false;
      await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
      f.frame();
      await f.picture(main, ++sequence, { pts: monotonicUs() + 1 });
      f.frame();
      overloaded = true;
      for (let i = 0; i <= LIVE_QUEUE_MAX; i++) {
        await f.picture(main, ++sequence, { pts: monotonicUs() + 2 + i });
      }
      expect(f.engine.stats()[0]).toMatchObject({ waitingForKey: true, dropped: (gop + 1) * LIVE_QUEUE_MAX });
      f.advance(2_000);
    }

    overloaded = false;
    await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
    f.frame();
    expect(lastAsk(f)).toContain('sub');
    acceptLast(f);
    f.advance(2_000);
    await play(f, laneOf(f, 'sub'));
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure', stepDowns: 1 });
  });

  it('steps down by the second queue-limit reset within 30 s even with keys 8 s apart, while an ordinary 8 s key wait does not', async () => {
    let overloaded = false;
    const f = track(fixture(large, true, undefined, {
      health: health('live'), keepPicture: true, decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
    }));
    try {
      const main = laneOf(f, 'main');
      f.accept();
      f.timing(main);
      let sequence = 0;
      // Key 1 + overflow right after it.
      await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() });
      f.frame();
      overloaded = true;
      for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
      expect(lastAsk(f)).toEqual(['main']);
      // 8 s keyframe gap before key 2.
      f.advance(8_000);
      overloaded = false;
      await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
      f.frame();
      // Second overflow right after key 2 (within 30 s of the first): steps down immediately.
      overloaded = true;
      for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
      expect(lastAsk(f)).toContain('sub');
      acceptLast(f);
      overloaded = false;
      f.advance(2_000);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure', stepDowns: 1 });
    } finally { f.engine.close(); }

    // An ordinary 8 s keyframe wait (no overflow) does not step down.
    const ordinary = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true }));
    try {
      const main = laneOf(ordinary, 'main');
      ordinary.accept();
      ordinary.timing(main);
      await ordinary.picture(main, 1, { key: true, reset: true, still: true, liveEdge: false, width: 3840, height: 2160 });
      ordinary.frame();
      acceptLast(ordinary);
      ordinary.advance(8_000);
      await ordinary.picture(main, 2, { key: true, reset: true, still: false, liveEdge: true, pts: monotonicUs(), width: 3840, height: 2160 });
      ordinary.frame();
      expect(ordinary.engine.stats()[0]).toMatchObject({ profile: 'main', stepDowns: 0, note: null });
    } finally { ordinary.engine.close(); }
  });

  it('goes back to 4K when resuming from paused (returning to live from an earlier event), while keeping an explicit SD pin', async () => {
    const f = track(fixture(large, true, undefined, { health: health('live'), keepPicture: true }));
    try {
      const main = laneOf(f, 'main');
      await play(f, main);
      // Step down to sub under real decoder pressure (live stream stopped sending for 4 s, after the first 5 s).
      for (let i = 0; i < 9; i++) f.advance(1_000);
      expect(lastAsk(f)).toContain('sub');
      acceptLast(f);
      await play(f, laneOf(f, 'sub'));
      expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure' });
      acceptLast(f);
      // Leave live for an earlier event, then come back to live: asks for main again.
      f.engine.pause(0);
      acceptLast(f);
      f.engine.resume(0);
      expect(lastAsk(f)).toEqual(['main']);
      acceptLast(f);
      // An explicit SD pin ("Keep SD") stays on sub across pause and resume.
      f.engine.select(0, 'sub');
      acceptLast(f);
      f.engine.pause(0);
      acceptLast(f);
      f.engine.resume(0);
      expect(lastAsk(f)).toEqual(['sub']);
    } finally { f.engine.close(); }
  });

  const uhd = { width: 3840, height: 2160 };

  it('clears overload evidence on step-down and automatic recovery so one reset after recovery keeps main', async () => {
    let overloaded = false;
    const f = track(fixture(uhd, true, undefined, {
      health: health('live'), keepPicture: true, decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
    }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    let sequence = 0;
    // Two queue-limit resets at 0 s and 8 s step down to sub.
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    f.advance(8_000);
    overloaded = false;
    await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toContain('sub');
    acceptLast(f);
    overloaded = false;
    // Clean sub playback for 16 s triggers automatic recovery back to main (still within 30 s of the 8 s reset).
    const sub = laneOf(f, 'sub');
    f.timing(sub);
    let subSeq = 0;
    for (let s = 0; s < 17; s++) {
      await f.picture(sub, ++subSeq, { key: s === 0, pts: monotonicUs() });
      f.frame();
      f.advance(1_000);
      if (s === 0) acceptLast(f);
    }
    expect(lastAsk(f)).toContain('main');
    acceptLast(f);
    const recovered = laneOf(f, 'main');
    f.timing(recovered);
    await f.picture(recovered, 1, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    acceptLast(f);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main' });
    // One reset on recovered main (within 30 s of the second old reset) must keep main.
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(recovered, 2 + i, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toEqual(['main']);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', reason: 'size' });
  });

  it('keeps main when two queue-limit resets are more than 30 s apart', async () => {
    let overloaded = false;
    const f = track(fixture(uhd, true, undefined, {
      health: health('live'), keepPicture: true, decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
    }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    let sequence = 0;
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toEqual(['main']);
    f.advance(31_000);
    overloaded = false;
    await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toEqual(['main']);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', stepDowns: 0 });
  });

  it('counts byte-limit resets like queue resets and steps down on the second within 30 s', async () => {
    const f = track(fixture(uhd, true, undefined, { health: health('live'), keepPicture: true }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    const oversized = new Uint8Array(LIVE_BYTES_MAX + 1);
    await f.picture(main, 1, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    await f.picture(main, 2, { pts: monotonicUs() + 1, data: oversized });
    expect(lastAsk(f)).toEqual(['main']);
    f.advance(8_000);
    await f.picture(main, 3, { key: true, pts: monotonicUs() });
    f.frame();
    await f.picture(main, 4, { pts: monotonicUs() + 1, data: oversized });
    expect(lastAsk(f)).toContain('sub');
    acceptLast(f);
    f.advance(2_000);
    await play(f, laneOf(f, 'sub'));
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure', stepDowns: 1 });
  });

  it('counts queue-limit resets on an incoming main lane before its first picture', async () => {
    let overloaded = false;
    let defer = false;
    const f = track(fixture(uhd, true, undefined, {
      health: health('live'), keepPicture: true,
      decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
      deferOutput: () => defer,
    }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    let sequence = 0;
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    f.advance(2_000);
    overloaded = false;
    await f.picture(main, ++sequence, { key: true, pts: monotonicUs() });
    f.frame();
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toContain('sub');
    acceptLast(f);
    overloaded = false;
    const sub = laneOf(f, 'sub');
    f.timing(sub);
    let subSeq = 0;
    for (let s = 0; s < 17; s++) {
      await f.picture(sub, ++subSeq, { key: s === 0, pts: monotonicUs() });
      f.frame();
      f.advance(1_000);
      if (s === 0) acceptLast(f);
    }
    expect(lastAsk(f)).toContain('main');
    acceptLast(f);
    // Incoming main lane has not painted its first picture (defer decoder output so sub stays current).
    defer = true;
    const incoming = laneOf(f, 'main');
    f.timing(incoming);
    let inSeq = 0;
    await f.picture(incoming, ++inSeq, { key: true, reset: true, pts: monotonicUs() });
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(incoming, ++inSeq, { pts: monotonicUs() + 1 + i });
    overloaded = false;
    vi.advanceTimersByTime(2_000);
    await f.picture(incoming, ++inSeq, { key: true, pts: monotonicUs() });
    expect(f.engine.stats()[0].profile).toBe('sub');
    overloaded = true;
    for (let i = 0; i <= LIVE_QUEUE_MAX; i++) await f.picture(incoming, ++inSeq, { pts: monotonicUs() + 1 + i });
    expect(lastAsk(f)).toEqual(['sub']);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'sub', reason: 'decoder-pressure' });
  });

  it('does not count a server reset key as queue overflow when the discarded backlog was at the queue limit', async () => {
    let overloaded = false;
    const f = track(fixture(uhd, true, undefined, {
      health: health('live'), keepPicture: true,
      decodeQueueSize: () => overloaded ? LIVE_QUEUE_MAX : 0,
    }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    let sequence = 0;
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() });
    f.frame();
    // Fill the decoder queue to LIVE_QUEUE_MAX, then replace it with a server reset key twice.
    overloaded = true;
    for (let i = 0; i < LIVE_QUEUE_MAX; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 1 + i });
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() + 1_000 });
    for (let i = 0; i < LIVE_QUEUE_MAX - 1; i++) await f.picture(main, ++sequence, { pts: monotonicUs() + 2_000 + i });
    await f.picture(main, ++sequence, { key: true, reset: true, pts: monotonicUs() + 3_000 });
    expect(lastAsk(f)).toEqual(['main']);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', stepDowns: 0 });
  });

  it('does not count a server reset key as byte overflow when the key fits alone after discarding the backlog', async () => {
    const f = track(fixture(uhd, true, undefined, {
      health: health('live'), keepPicture: true, deferOutput: () => true,
    }));
    const main = laneOf(f, 'main');
    f.accept();
    f.timing(main);
    const twentyMib = new Uint8Array(20 * 1024 * 1024);
    const fifteenMib = new Uint8Array(15 * 1024 * 1024);
    await f.picture(main, 1, { key: true, reset: true, pts: monotonicUs(), data: twentyMib });
    // First frame alone does not trigger overflow; note waiting becomes false after pushing the key.
    await f.picture(main, 2, { key: true, reset: true, pts: monotonicUs() + 1_000, data: fifteenMib });
    await f.picture(main, 3, { key: true, reset: true, pts: monotonicUs() + 2_000, data: twentyMib });
    expect(lastAsk(f)).toEqual(['main']);
    expect(f.engine.stats()[0]).toMatchObject({ profile: 'main', stepDowns: 0 });
  });
});

describe('hearing a camera', () => {
  const block = (lane: Lane, ptsUs: number, reset = true) => ({ lane: lane.lane, epoch: 1, payload: {
    kind: 'sound' as const, end: false as const, sequence: 1, ptsUs, durationUs: 20_000, reset, codec: 'ulaw' as const, channels: 1, rate: 8_000,
    config: new Uint8Array(), data: new Uint8Array(160),
  } });

  it('asks for nothing until it is heard, then follows the picture on screen from one stream to the other, at the picture’s own delay', async () => {
    const it = fixture(undefined, true, 100_000);
    it.clock.mockReturnValue({ offsetUs: 1_000, rttUs: 0, uncertaintyUs: 0 });
    const main = it.opened[0].lanes[0];
    it.timing(main);
    await it.picture(main);
    it.advance(100);
    expect(it.channels[0].listen).not.toHaveBeenCalled();
    expect(main.sound).toBeUndefined();

    const port = { postMessage: vi.fn(), close: vi.fn() }, fault = vi.fn();
    it.engine.hear(0, port as unknown as MessagePort, 0, fault);
    expect(it.channels[0].listen).toHaveBeenLastCalledWith(main.lane);
    it.opened[0].listener.record(block(main, 5_000), 0);
    const sent = () => port.postMessage.mock.calls.map(([message]) => message);
    expect(sent()).toMatchObject([{ type: 'lag', lagUs: 1_000 - 100_000 }, { type: 'pcm', pcm: { startUs: 5_000, rate: 8_000, follows: false } }]);

    // The other stream takes over once it has a picture, and its sound with it.
    it.engine.select(0, 'sub');
    const sub = it.edits.at(-1)!.lanes.find(({ stream }) => stream === 'sub')!;
    it.accept();
    it.opened[0].listener.record(block(sub, 6_000), 0);
    expect(sent()).toHaveLength(2);
    it.timing(sub);
    await it.picture(sub);
    it.advance(3_100);
    expect(it.channels[0].listen).toHaveBeenLastCalledWith(sub.lane);
    it.opened[0].listener.record(block(sub, 7_000), 0);
    expect(sent().at(-1)).toMatchObject({ pcm: { startUs: 7_000, follows: false } });

    it.opened[0].listener.refusedSound?.('forbidden');
    expect(fault).toHaveBeenCalledWith({ code: 'forbidden' });
    it.engine.hear(0, null, 0, fault);
    expect(it.channels[0].listen).toHaveBeenLastCalledWith(null);
    expect(port.close).toHaveBeenCalledOnce();
    it.engine.close();
  });
});

it('tells the session what each stream sends and whether the server allows several connections, and its stats name the one it is on', () => {
  const measured = (bitrate_bps: number | null) => ({ state: 'live', warnings: [], probe: { codec: 'avc', width: 3840, height: 2160, fps: 20, bitrate_bps } }) as unknown as StreamHealth;
  const it = fixture(undefined, false, undefined, { health: { main: measured(1_200_000), sub: measured(null) } });
  const open = vi.spyOn(it.session, 'open');
  it.engine.setVisible(true);
  const [, [lane], listener, older] = open.mock.calls[0] as unknown as Parameters<MediaSession['open']>;
  expect(older).toBe(false);
  expect([listener.expected?.({ ...lane, stream: 'main' }), listener.expected?.({ ...lane, stream: 'sub' })]).toEqual([1_200_000, null]);
  expect(it.engine.stats()[0].connection).toBeNull();
  Object.assign(it.channels[0], { connection: 2 });
  expect(it.engine.stats()[0].connection).toBe(2);
  it.engine.close();

  info.capabilities.push('media.connections');
  try {
    const newer = vi.spyOn(MediaSession.prototype, 'open').mockReturnValue(it.channels[0] as unknown as ReturnType<MediaSession['open']>);
    const canvas = it.canvas;
    new LiveEngine(info, ['avc'], [{ cameraId: 'camera-0', canvas }], 0, new MediaSession({} as Control), true).close();
    expect(newer.mock.calls[0][3]).toBe(true);
  } finally { info.capabilities.pop(); }
});

// Over a line that loses packets, the grid's tiles went up and down between 0 and 34 pictures a second, with stops in between.
describe('a line that does not carry the grid', () => {
  const large = { width: 1920, height: 1080 };
  /** Twenty pictures a second of each view, of which only the first in every ten arrive once `bad`. */
  async function watch(f: ReturnType<typeof fixture>, seconds: number, bad: boolean, from: { sequence: number }) {
    const lanes = f.opened[0].lanes;
    for (let at = 0; at < seconds; at += 2) {
      for (let index = 0; index < 40; index++, from.sequence++) {
        f.advance(50);
        if (!bad || index % 10 === 0) for (const lane of lanes) {
          await f.picture(lane, from.sequence, { key: bad || from.sequence === 1, reset: from.sequence === 1, pts: from.sequence * 50_000 });
        }
      }
      watchLine(f.session.line, [f.engine], performance.now() / 1000, 2);
    }
  }
  const asked = (f: ReturnType<typeof fixture>) => {
    const cameras: Record<string, string> = {};
    for (const lane of f.edits.at(-1)?.lanes ?? f.opened[0].lanes) cameras[lane.camera_id] = lane.stream;
    return Object.values(cameras);
  };

  it('moves every tile to its small stream together, and they stay there', async () => {
    const f = fixture(undefined, true, undefined, { views: 3, health: health('live'), tile: { size: large, view: null, picture: large } });
    for (const lane of f.opened[0].lanes) f.timing(lane);
    const from = { sequence: 1 };
    await watch(f, 14, false, from);
    expect(asked(f)).toEqual(['main', 'main', 'main']);
    // Not one after the other, by the decoder's rule for late pictures, and not soon while they are all on one connection.
    await watch(f, 22, true, from);
    expect(asked(f)).toEqual(['main', 'main', 'main']);
    await watch(f, 2, true, from);
    // One view's change goes out at a time here; the grid has a view per tile, and `PurposeSocket` asks for them together.
    f.accept();
    expect(asked(f)).toEqual(['sub', 'sub', 'sub']);
    expect(f.engine.stats().map(({ reason }) => reason)).toEqual(['line', 'line', 'line']);
    f.engine.updateHealth(0, health('live'));
    f.advance(120_000);
    expect(asked(f)).toEqual(['sub', 'sub', 'sub']);
    f.session.line.reset();
    f.engine.lineChanged();
    expect(f.engine.stats().map(({ reason }) => reason)).toEqual(['size', 'size', 'size']);
    f.engine.close();
  });

  it('leaves an open camera on main', () => {
    const f = fixture(large, true, undefined, { health: health('live') });
    f.session.line.limited = true;
    f.engine.lineChanged();
    f.engine.updateHealth(0, health('live'));
    expect(f.edits).toEqual([]);
    f.engine.close();
  });
});

// A large key picture takes a second to come on a long line, and all that follows it waits behind it. The apps have the same
// rule, held to the same numbers (`SlowLineTests`).
describe('a line on which every large key picture comes late', () => {
  type Line = { name: string; way: number; spacing: number[]; keyEvery: number; keyBytes: number; bytes: number; keyLate: number[]; hold: number; gap: number };
  const { lines } = JSON.parse(readFileSync(new URL('../../shared-fixtures/slow-line.json', import.meta.url), 'utf8')) as { lines: Line[] };
  const DECODED = 3840 * 2160 * 1.5;

  /** Plays `seconds` of `line`, with a look every 16 ms: when each picture was drawn, and the most that was held. */
  async function play(line: Line, seconds: number, options: Parameters<typeof fixture>[3] = { keepPicture: true }) {
    const f = track(fixture(undefined, true, undefined, options));
    f.clock.mockReturnValue({ offsetUs: 0, rttUs: 2 * line.way * 1000, uncertaintyUs: 1 });
    const lane = f.opened[0].lanes[0], start = monotonicUs();
    const key = new Uint8Array(line.keyBytes), delta = new Uint8Array(line.bytes);
    f.timing(lane);
    const coming: { at: number; sequence: number; sent: number; key: boolean }[] = [];
    for (let sent = 0, last = 0, nextKey = 0, keys = 0, sequence = 1; sent < seconds * 1000; sequence++) {
      const isKey = sent >= nextKey;
      last = Math.max(last + 3, sent + (isKey ? line.keyLate[keys++ % line.keyLate.length] : line.way));
      if (isKey) nextKey += line.keyEvery;
      coming.push({ at: last, sequence, sent, key: isKey });
      sent += line.spacing[sequence % line.spacing.length];
    }
    const drawn: number[] = [], most = { us: 0, decoded: 0, waiting: 0, chunks: 0 };
    let now = 0, count = 0;
    const look = () => {
      const [stats] = f.engine.stats();
      if (stats.drawn > count) drawn.push(now);
      count = stats.drawn;
      if (stats.boxHold.lineUs !== null) most.us = Math.max(most.us, stats.boxHold.us);
      most.decoded = Math.max(most.decoded, stats.decodedBytes);
      most.waiting = Math.max(most.waiting, stats.compressedBytes);
    };
    const to = (at: number) => { vi.advanceTimersByTime(at - now); now = at; };
    for (let tick = 0; tick < seconds * 1000; tick += 16) {
      while (coming[0]?.at <= tick) {
        const next = coming.shift()!;
        to(next.at);
        await f.picture(lane, next.sequence, { key: next.key, pts: start + next.sent * 1000, data: next.key ? key : delta, bytes: DECODED });
        look();
      }
      to(tick);
      f.frame();
      look();
    }
    /** The longest the picture stood still from `from` s on. */
    const gap = (from: number) => drawn.reduce((longest, at, index) => index && drawn[index - 1] >= from * 1000 ? Math.max(longest, at - drawn[index - 1]) : longest, 0);
    return { f, gap, most, stats: f.engine.stats()[0], drawn };
  }

  it.each(lines)('plays evenly once it is known, and a good line as it always did: $name', async (line) => {
    const { f, gap, most, stats, drawn } = await play(line, 60);
    expect(gap(line.hold ? 30 : 0)).toBeLessThanOrEqual(line.gap);
    expect(most.us).toBe(line.hold * 1000);
    expect(drawn.filter((at) => at >= 30_000).length).toBeGreaterThanOrEqual(590);
    expect(most.decoded).toBeLessThanOrEqual(8 * DECODED);
    expect(most.waiting).toBeLessThan(4_000_000);
    expect(stats.reason).toBe('size');
    f.engine.close();
  });

  /** Goes on from `play` with a fresh key on `lane` that came at once, then a picture every 50 ms: after how long the first was drawn. */
  async function firstAfter(f: Fixture, lane: Lane, from: number, epoch: number) {
    const before = f.engine.stats()[0].drawn;
    for (let n = 0; n < 40; n++) {
      await f.picture(lane, from + n, { key: n === 0, reset: n === 0 && from === 1, epoch, pts: monotonicUs() - 70_000, bytes: DECODED });
      f.advance(16);
      if (f.engine.stats()[0].drawn > before) return n * 50;
      f.advance(34);
    }
    return Infinity;
  }

  it('shows the first picture at once when it resumes, though live was held', async () => {
    const { f, most } = await play(lines[0], 20);
    expect(most.us).toBeGreaterThan(1_000_000);
    f.engine.pause(0);
    acceptLast(f);
    f.engine.resume(0);
    const lane = f.edits.at(-1)!.lanes[0];
    acceptLast(f);
    f.timing(lane);
    expect(await firstAfter(f, lane, 1, 1)).toBe(0);
    f.engine.close();
  });

  it('shows the next key at once after a picture that could not be decoded, though live was held', async () => {
    let fail = false;
    const { f } = await play(lines[0], 20, { keepPicture: true, failDecode: () => fail });
    const lane = f.opened[0].lanes[0];
    fail = true;
    for (let n = 0; n < 4 && !f.engine.stats()[0].decoderErrors; n++) {
      // Keys alone, each too old to wait, so that none can be left out.
      await f.picture(lane, 900 + n, { key: true, pts: monotonicUs() - 3_000_000 });
      f.advance(16);
    }
    expect(f.engine.stats()[0].decoderErrors).toBe(1);
    fail = false;
    expect(await firstAfter(f, lane, 950, 1)).toBe(0);
    f.engine.close();
  });

  it('is never held with "Picture soonest"', async () => {
    setBoxSettings({ ...DEFAULT_BOX_SETTINGS, live: 'soonest' });
    try {
      const { f, gap, most } = await play(lines[0], 30);
      expect(most.us).toBe(0);
      expect(gap(20)).toBeGreaterThan(800);
      f.engine.close();
    } finally { setBoxSettings(DEFAULT_BOX_SETTINGS); }
  });

  // Of twenty, each has room for two decoded pictures.
  it.each([12, 20])('keeps %s 4K tiles within their decoded memory, and drops none of their pictures', async (tiles) => {
    const others = Array.from({ length: tiles - 1 }, () => { const lane = liveDecodedPool.lane(); lane.show(true); lane.pictureSize(DECODED); return lane; });
    try {
      const size = { width: 960, height: 540 };
      const { f, gap, most, stats } = await play(lines[0], 40, { tile: { size, view: null, picture: { width: 3840, height: 2160 } }, decoder: { takes: 25, holds: 0 } });
      expect(gap(30)).toBeLessThanOrEqual(lines[0].gap);
      expect(most.decoded).toBeLessThanOrEqual(3 * DECODED);
      f.engine.close();
    } finally { for (const lane of others) lane.show(false); }
  });
});
