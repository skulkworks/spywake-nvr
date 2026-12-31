import { afterEach, expect, it, vi } from 'vitest';
import { Decoder, decodersAlive } from '../src/lib/sw/decoder';
import { prepareAvcDescription } from '../src/lib/sw/avc-sps';
import type { Picture } from '../src/lib/sw/wire';

const picture = (sequence: number, ptsUs: number): Picture => ({
  kind: 'picture', sequence, ptsUs, dtsUs: ptsUs, arrivalUs: ptsUs, captureUs: null, ageUs: 0,
  key: sequence === 1, reset: sequence === 1, still: false, liveEdge: true,
  codec: 'avc', width: 640, height: 360, config: new Uint8Array([1, 100, 0, 31, 0, 0, 0]), data: new Uint8Array([1, 2, 3]),
});

function mockDecoder(configureThrows = false, holdsInputs = false) {
  const sent: number[] = [];
  const configs: VideoDecoderConfig[] = [];
  const samples: AllowSharedBufferSource[] = [];
  const disposed = vi.fn();
  let initialization: VideoDecoderInit | undefined;
  class FakeDecoder {
    static async isConfigSupported() { return { supported: true }; }
    state: CodecState = 'unconfigured';
    decodeQueueSize = 0;
    constructor(init: VideoDecoderInit) { initialization = init; }
    configure(config: VideoDecoderConfig) {
      if (configureThrows) throw new Error('Invalid configuration');
      configs.push(config);
      this.state = 'configured';
    }
    decode(chunk: EncodedVideoChunkInit) {
      sent.push(chunk.timestamp);
      samples.push(chunk.data);
      if (holdsInputs) this.decodeQueueSize++;
    }
    async flush() {}
    close() { this.state = 'closed'; disposed(); }
  }
  vi.stubGlobal('VideoDecoder', FakeDecoder);
  vi.stubGlobal('EncodedVideoChunk', class {
    constructor(chunk: EncodedVideoChunkInit) { Object.assign(this, chunk); }
  });
  return { sent, configs, samples, disposed, emit: (timestamp: number) => initialization?.output({ timestamp, close: vi.fn() } as unknown as VideoFrame) };
}

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

it('uses PTS, discards submissions with no output and retains duplicate PTS order', async () => {
  const fake = mockDecoder();
  const shown = vi.fn();
  const decoder = new Decoder(shown, vi.fn());
  decoder.push(picture(1, 50_000));
  decoder.push(picture(2, 100_000));
  decoder.push(picture(3, 100_000));
  await vi.waitFor(() => expect(fake.sent).toEqual([50_000, 100_000, 100_000]));
  fake.emit(100_000);
  expect(decoder.length).toBe(1);
  expect(decoder.retainedBytes).toBe(3);
  expect(shown.mock.lastCall?.[1].sequence).toBe(2);
  fake.emit(100_000);
  expect(shown.mock.lastCall?.[1].sequence).toBe(3);
  expect(decoder.retainedBytes).toBe(0);
  decoder.clear();
});

it('closes a failed candidate without assigning it as the current decoder', async () => {
  const fake = mockDecoder(true);
  const fail = vi.fn();
  const decoder = new Decoder(vi.fn(), fail);
  decoder.push(picture(1, 50_000));
  await vi.waitFor(() => expect(fail).toHaveBeenCalledOnce());
  expect(fake.disposed).toHaveBeenCalledOnce();
  expect(fake.sent).toEqual([]);
  decoder.clear();
  expect(fake.disposed).toHaveBeenCalledOnce();
});

it('recognizes a configured key-only decoder across epochs until its parameters change', async () => {
  const fake = mockDecoder();
  const decoder = new Decoder(vi.fn(), vi.fn());
  const key = picture(1, 50_000);
  decoder.push(key);
  await vi.waitFor(() => expect(fake.sent).toHaveLength(1));
  await decoder.drain();
  expect(decoder.matches({ ...key, ptsUs: 100_000 })).toBe(true);
  expect(decoder.matches({ ...key, width: 1280 })).toBe(false);
  const updated = key.config.slice();
  updated[3]++;
  expect(decoder.matches({ ...key, config: updated })).toBe(false);
  decoder.clear();
});

it.each([false, true])('handles both AVC inputs with allow_reorder=%s', async (allowReorder) => {
  const fake = mockDecoder();
  const decoder = new Decoder(vi.fn(), vi.fn(), undefined, undefined, allowReorder);
  const config = Uint8Array.from(Buffer.from('01640033ffe1000b27640033ac56803c0043e401000428ee3cb0fdf8f800', 'hex'));
  const data = Uint8Array.from([0, 0, 0, 11, ...config.subarray(8, 19)]);
  decoder.push({ ...picture(1, 50_000), config, data });
  await vi.waitFor(() => expect(fake.sent).toHaveLength(1));
  expect(fake.configs[0].description === config).toBe(allowReorder);
  expect(fake.samples[0] === data).toBe(allowReorder);
  decoder.clear();
});

it('clears a single-layer HEVC vps_extension_flag in the description and in-band before Chrome sees it', async () => {
  // A synthetic single-layer Main VPS ending in vps_extension_flag, written as bits.
  const fields = '0000' + '11' + '000000' + '000' + '1' + '1'.repeat(16) +
    '00000001' + '01100000' + '0'.repeat(72) + '10010110' + '1' + '011' + '1' + '1' + '000000' + '1' + '0';
  const vps = (ending: string) => {
    const bits = fields + ending;
    const bytes = [0x40, 0x01];
    for (let i = 0, zeroes = 0; i < bits.length; i += 8) {
      const byte = parseInt(bits.slice(i, i + 8).padEnd(8, '0'), 2);
      if (zeroes === 2 && byte < 4) { bytes.push(3); zeroes = 0; } // emulation prevention
      bytes.push(byte);
      zeroes = byte === 0 ? zeroes + 1 : 0;
    }
    return Uint8Array.from(bytes);
  };
  const camera = vps('1' + '0' + '1'); // flag, one extension data bit, rbsp_stop_one_bit
  const cleared = vps('0' + '1');
  const description = (unit: Uint8Array) => Uint8Array.from([1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 150, 0xf0, 0, 0xfc, 0xfd,
    0xf8, 0xf8, 0, 0, 0x0f, 1, 0xa0, 0, 1, 0, unit.length, ...unit]);
  const sample = (unit: Uint8Array) => Uint8Array.from([0, 0, 0, unit.length, ...unit, 0, 0, 0, 3, 0x26, 0x01, 0xaf]);
  const fake = mockDecoder();
  const decoder = new Decoder(vi.fn(), vi.fn());
  const hevc = { ...picture(1, 50_000), codec: 'hevc' as const, config: description(camera), data: sample(camera) };
  decoder.push(hevc);
  decoder.push({ ...picture(2, 100_000), codec: 'hevc', config: hevc.config, data: Uint8Array.from([0, 0, 0, 3, 0x02, 0x01, 0xd0]) });
  await vi.waitFor(() => expect(fake.sent).toHaveLength(2));
  expect(fake.configs[0].description).toEqual(description(cleared));
  expect(fake.samples[0]).toEqual(sample(cleared));
  expect(decoder.matches(hevc)).toBe(true);
  decoder.clear();

  const plain = mockDecoder();
  const untouched = new Decoder(vi.fn(), vi.fn());
  const config = description(cleared);
  const data = sample(cleared);
  untouched.push({ ...hevc, config, data });
  await vi.waitFor(() => expect(plain.sent).toHaveLength(1));
  expect(plain.configs[0].description).toBe(config);
  expect(plain.samples[0]).toBe(data);
  untouched.clear();
});

const inOrderAvc = (sequence: number) => ({
  ...picture(sequence, sequence * 50_000),
  config: Uint8Array.from(Buffer.from('01640033ffe1000b27640033ac56803c0043e401000428ee3cb0fdf8f800', 'hex')),
});

it.each([4, 16])('reports an in-order decoder with %i pictures offered and no output', async (count) => {
  vi.useFakeTimers();
  const fake = mockDecoder(false, true);
  const failure = vi.fn();
  const decoder = new Decoder(vi.fn(), failure, undefined, undefined, false, undefined, true);
  for (let i = 1; i <= count; i++) decoder.push(inOrderAvc(i));
  await vi.advanceTimersByTimeAsync(0);
  expect(fake.sent).toHaveLength(Math.min(count, 8));
  await vi.advanceTimersByTimeAsync(1_999);
  expect(failure).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(failure).toHaveBeenCalledWith(expect.any(Error), expect.objectContaining({
    stage: 'stall', codec: 'avc1.640033', message: 'The decoder produced no pictures for two seconds.',
  }));
  await vi.advanceTimersByTimeAsync(2_000);
  expect(failure).toHaveBeenCalledOnce();
  decoder.clear();
});

it.each([true, false])('uses a higher threshold for reordered or unrewritten AVC (%s)', async (allowReorder) => {
  vi.useFakeTimers();
  const failure = vi.fn();
  mockDecoder();
  const decoder = new Decoder(vi.fn(), failure, undefined, undefined, allowReorder, undefined, true);
  const input = allowReorder ? inOrderAvc : (i: number) => picture(i, i * 50_000);
  for (let i = 1; i <= 8; i++) decoder.push(input(i));
  await vi.advanceTimersByTimeAsync(5_000);
  expect(failure).not.toHaveBeenCalled();
  for (let i = 9; i <= 17; i++) decoder.push(input(i));
  await vi.advanceTimersByTimeAsync(1_999);
  expect(failure).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(failure).toHaveBeenCalledOnce();
  decoder.clear();
});

it('detects a full decode queue before a reordering lane reaches seventeen submissions', async () => {
  vi.useFakeTimers();
  const fake = mockDecoder(false, true);
  const failure = vi.fn();
  const decoder = new Decoder(vi.fn(), failure, undefined, undefined, true);
  decoder.push(inOrderAvc(1));
  await vi.advanceTimersByTimeAsync(0);
  await vi.advanceTimersByTimeAsync(1_000);
  for (let i = 2; i <= 9; i++) decoder.push(inOrderAvc(i));
  expect(fake.sent).toHaveLength(8);
  await vi.advanceTimersByTimeAsync(1_999);
  expect(failure).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(failure).toHaveBeenCalledOnce();
  decoder.clear();
});

it.each([true, false])('gives a 5 fps reordering decoder two seconds from submission 17 (returns a frame: %s)', async (returnsFrame) => {
  vi.useFakeTimers();
  const fake = mockDecoder();
  const failure = vi.fn();
  const decoder = new Decoder(vi.fn(), failure, undefined, undefined, true);
  try {
    decoder.push(picture(1, 200_000));
    await vi.advanceTimersByTimeAsync(0);
    for (let i = 2; i <= 17; i++) {
      await vi.advanceTimersByTimeAsync(200);
      decoder.push(picture(i, i * 200_000));
    }
    await vi.advanceTimersByTimeAsync(1);
    expect(failure).not.toHaveBeenCalled();
    if (returnsFrame) fake.emit(200_000);
    await vi.advanceTimersByTimeAsync(1_998);
    expect(failure).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(failure).toHaveBeenCalledTimes(returnsFrame ? 0 : 1);
  } finally { decoder.clear(); }
});

it('uses threshold one for an already restricted AVC description', async () => {
  vi.useFakeTimers();
  const fake = mockDecoder();
  const failure = vi.fn();
  const decoder = new Decoder(vi.fn(), failure);
  const input = inOrderAvc(1);
  const config = Uint8Array.from(prepareAvcDescription(input.config).description);
  expect(config).not.toBe(input.config);
  expect(prepareAvcDescription(config).description).toBe(config);
  decoder.push({ ...input, config });
  await vi.advanceTimersByTimeAsync(0);
  expect(fake.configs[0].description).toBe(config);
  await vi.advanceTimersByTimeAsync(1_999);
  expect(failure).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(failure).toHaveBeenCalledOnce();
  decoder.clear();
});

it('keeps one watchdog through output and ignores a retained picture without more submissions', async () => {
  vi.useFakeTimers();
  const fake = mockDecoder();
  const failure = vi.fn();
  const decoder = new Decoder(vi.fn(), failure);
  decoder.push(inOrderAvc(1));
  decoder.push(inOrderAvc(2));
  await vi.advanceTimersByTimeAsync(1_000);
  expect(vi.getTimerCount()).toBe(1);
  fake.emit(50_000);
  expect(vi.getTimerCount()).toBe(1);
  await vi.advanceTimersByTimeAsync(5_000);
  expect(failure).not.toHaveBeenCalled();
  expect(decoder.length).toBe(1);
  decoder.clear();
});

it('restarts the waiting period if a full-queue watchdog timer wakes more than one second late', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  let time = 0;
  const now = vi.spyOn(performance, 'now').mockImplementation(() => time);
  const failure = vi.fn();
  const fake = mockDecoder(false, true);
  const decoder = new Decoder(vi.fn(), failure, undefined, undefined, true);
  try {
    for (let i = 1; i <= 8; i++) decoder.push(inOrderAvc(i));
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.sent).toHaveLength(8);
    time = 3_100;
    await vi.advanceTimersByTimeAsync(2_000);
    expect(failure).not.toHaveBeenCalled();
    time = 5_099;
    await vi.advanceTimersByTimeAsync(1_999);
    expect(failure).not.toHaveBeenCalled();
    time = 5_100;
    await vi.advanceTimersByTimeAsync(1);
    expect(failure).toHaveBeenCalledOnce();
  } finally { decoder.clear(); now.mockRestore(); }
});

it('counts a decoder alive from its configuration until it is closed, by clearing or by failing', async () => {
  mockDecoder();
  const before = decodersAlive();
  const decoder = new Decoder(vi.fn(), vi.fn());
  expect(decodersAlive()).toBe(before);
  decoder.push(picture(1, 50_000));
  await vi.waitFor(() => expect(decodersAlive()).toBe(before + 1));
  decoder.clear();
  expect(decodersAlive()).toBe(before);
  const failing = new Decoder(vi.fn(), vi.fn());
  failing.push(picture(1, 50_000));
  await vi.waitFor(() => expect(decodersAlive()).toBe(before + 1));
  // As a decoder that fails: it closes itself.
  (failing as unknown as { decoder: VideoDecoder }).decoder.close();
  expect(decodersAlive()).toBe(before);
  failing.clear();
});
