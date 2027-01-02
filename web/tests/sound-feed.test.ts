import { afterEach, expect, it, vi } from 'vitest';
import { expand, SoundFeed } from '../src/lib/sw/sound-feed';
import type { SoundBlock } from '../src/lib/sw/wire';

afterEach(() => vi.unstubAllGlobals());

const block = (n: number, more: Partial<SoundBlock> = {}): SoundBlock => ({
  kind: 'sound', end: false, sequence: n, ptsUs: 1_000_000 + n * 64_000, durationUs: 64_000, reset: n === 0, codec: 'aac', channels: 1, rate: 16_000,
  config: new Uint8Array([20, 8]), data: new Uint8Array(8), ...more,
});

/** A decoder as a browser's: its outputs count on from the first time, whatever later ones say. */
class FakeDecoder {
  static made: FakeDecoder[] = [];
  state = 'configured';
  private at: number | null = null;
  constructor(readonly init: { output: (audio: unknown) => void; error: (error: Error) => void }) { FakeDecoder.made.push(this); }
  configure() {}
  close() { this.state = 'closed'; }
  decode(chunk: { timestamp: number }) {
    this.at ??= chunk.timestamp;
    const timestamp = this.at;
    this.at += 64_000;
    this.init.output({ timestamp, numberOfFrames: 1024, numberOfChannels: 1, sampleRate: 16_000, copyTo: (to: Float32Array) => to.fill(0.5), close: vi.fn() });
  }
}

function feed() {
  FakeDecoder.made = [];
  vi.stubGlobal('AudioDecoder', FakeDecoder);
  vi.stubGlobal('EncodedAudioChunk', class { constructor(init: object) { Object.assign(this, init); } });
  const sent: { type: string; pcm?: { startUs: number; follows: boolean; samples: Float32Array }; lagUs?: number }[] = [];
  const fault = vi.fn();
  return { sent, fault, feed: new SoundFeed({ postMessage: (message: never) => { sent.push(message); }, close: vi.fn() }, 1_000_000, fault) };
}

it('gives each block its own time, whatever the decoder counts, also after a lost block', () => {
  const { sent, feed: it } = feed();
  for (const n of [0, 1, 3]) it.receive(block(n));
  expect(sent.map(({ pcm }) => [pcm!.startUs, pcm!.follows])).toEqual([[0, false], [64_000, true], [192_000, true]]);
});

it('starts afresh with a new format, after the lane it heard has gone, and only then', () => {
  const { sent, feed: it } = feed();
  it.receive(block(0));
  it.end();
  it.receive(block(1));
  it.receive(block(0, { sequence: 5, reset: true }));
  expect(sent.map(({ pcm }) => pcm!.follows)).toEqual([false, false]);
  expect(FakeDecoder.made.map(({ state }) => state)).toEqual(['closed', 'configured']);
});

it('says once that this browser can’t play it, and plays G.711 without a decoder', () => {
  const { sent, fault, feed: it } = feed();
  vi.stubGlobal('AudioDecoder', undefined);
  it.receive(block(0));
  it.receive(block(1));
  expect(fault.mock.calls).toEqual([['no-decoder']]);
  it.receive(block(0, { reset: true, codec: 'ulaw', rate: 8_000, data: new Uint8Array(160).fill(0xff) }));
  expect(sent).toHaveLength(1);
});

it('knows G.711', () => {
  // The loudest, the quietest and one in between, from the standard's tables.
  expect([...expand('ulaw', Uint8Array.of(0x00, 0x80, 0xff, 0x7f, 0xaa), 1)].map((v) => v * 32768)).toEqual([-32124, 32124, 0, 0, 5372 - 0]);
  expect([...expand('alaw', Uint8Array.of(0x2a, 0xaa, 0xd5, 0x55), 1)].map((v) => v * 32768)).toEqual([-32256, 32256, 8, -8]);
  expect(expand('ulaw', Uint8Array.of(0x00, 0x80, 0xff, 0xff), 2)).toEqual(new Float32Array([0, 0]));
});

it('lets the decoder give out what came before a fresh start, and takes what follows after it', async () => {
  const { sent, feed: it } = feed();
  let give = () => {};
  Object.assign(FakeDecoder.prototype, { flush: () => new Promise<void>((done) => { give = done; }) });
  it.receive(block(0));
  const late = FakeDecoder.made[0].init.output;
  it.receive(block(30, { reset: true }));
  it.receive(block(31));
  await Promise.resolve();
  late({ timestamp: 64_000, numberOfFrames: 1024, numberOfChannels: 1, sampleRate: 16_000, copyTo: () => {}, close: vi.fn() });
  give();
  await new Promise((done) => setTimeout(done));
  expect(sent.map(({ pcm }) => [pcm!.startUs, pcm!.follows])).toEqual([[0, false], [64_000, true], [1_920_000, false], [1_984_000, true]]);
  // A jump meanwhile: nothing of it is played.
  it.receive(block(60, { reset: true }));
  it.clear();
  give();
  await new Promise((done) => setTimeout(done));
  expect(sent.at(-1)).toEqual({ type: 'clear' });
});
