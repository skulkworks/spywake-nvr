import { afterEach, describe, expect, it, vi } from 'vitest';
import { Decoder } from '../src/lib/sw/decoder';
import type { Picture } from '../src/lib/sw/wire';

// Carrying on past a damaged picture (LIVESTALL): a decoder that fails closes itself and takes nothing but a key next,
// as Chrome's does, so without this a live view stands still until the camera's next key.

const GOOD = 1, SILENT = 5, DAMAGED = 9;
type Options = { key?: boolean; damaged?: boolean; silent?: boolean; bytes?: number; still?: boolean;
  /** The stream's format, in its settings (sent with it, unless `bare`) and in its pictures. */
  format?: number; bare?: boolean; width?: number; hevc?: boolean };
const picture = (sequence: number, options: Options = {}): Picture => {
  const data = new Uint8Array(options.bytes ?? 4);
  const format = options.format ?? 31;
  data[0] = options.damaged ? DAMAGED : options.silent ? SILENT : GOOD;
  data[1] = format;
  return {
    kind: 'picture', sequence, ptsUs: sequence * 70_000, dtsUs: sequence * 70_000, arrivalUs: sequence * 70_000, captureUs: null, ageUs: 0,
    key: options.key ?? sequence === 1, reset: sequence === 1, still: options.still ?? false, liveEdge: !options.still,
    codec: options.hevc ? 'hevc' : 'avc', width: options.width ?? 640, height: 360,
    config: options.hevc && (sequence === 1 || (options.format && !options.bare)) ? Uint8Array.from({ length: 23 }, (_, index) => index === 0 ? 1 : index === 3 ? format : 0) : (sequence === 1 || options.format) && !options.bare ? new Uint8Array([1, 100, 0, format, 0, 0, 0]) : new Uint8Array(), data,
  };
};

/**
 * A decoder of the browser's: it takes several pictures at once, and one failing closes it, losing those still in it.
 * `outputAfter` and `errorAfter`: how many microtasks after it is given a picture is decoded or fails; with an error quicker
 * than an output, damage is told of before the good pictures ahead of it are out. `holds`: how many decoded pictures it
 * keeps until the next one is decoded or it is flushed. `fails`: which decoders (counted from 1) fail on a picture whatever it is.
 */
type Setup = {
  repairs?: boolean; holds?: number; outputAfter?: number; errorAfter?: number;
  fails?: (decoder: number, sequence: number) => boolean;
  /** Decoders whose set-up fails. */
  refuses?: (decoder: number) => boolean;
  /** Waited for before a decoder is set up. */
  supported?: () => Promise<void>;
  /** `flush` rejects, with no word from the error callback. */
  flushRejects?: boolean;
  /** How long each picture takes to decode, one after the other, in fake milliseconds. */
  takes?: number;
  allowReorder?: boolean;
};
function setup({ repairs = true, holds = 0, outputAfter = 1, errorAfter = 1, fails = () => false, refuses = () => false, supported, flushRejects, takes = 0, allowReorder = false }: Setup = {}) {
  const configs: VideoDecoderConfig[] = [];
  const decoded: number[] = [];
  let open = 0;
  const after = async (ticks: number) => { for (let i = 0; i < ticks; i++) await Promise.resolve(); };
  vi.stubGlobal('EncodedVideoChunk', class { constructor(chunk: EncodedVideoChunkInit) { Object.assign(this, chunk); } });
  vi.stubGlobal('VideoDecoder', class {
    static async isConfigSupported() { await supported?.(); return { supported: true }; }
    state: CodecState = 'unconfigured';
    decodeQueueSize = 0;
    ondequeue: (() => void) | null = null;
    private started = false;
    private format = 0;
    private number = 0;
    private busy: Promise<void>[] = [];
    private held: number[] = [];
    private free = 0;
    /** When the picture given now is decoded or fails. */
    private turn(bad: boolean) {
      if (!takes) return after(bad ? errorAfter : outputAfter);
      const now = performance.now();
      this.free = Math.max(now, this.free) + takes;
      return new Promise<void>((resolve) => { setTimeout(resolve, this.free - now); });
    }
    constructor(private readonly init: VideoDecoderInit) {}
    configure(config: VideoDecoderConfig) {
      configs.push(config);
      this.number = configs.length;
      if (refuses(this.number)) throw new DOMException('Configure failed', 'NotSupportedError');
      this.format = (config.description as Uint8Array)[3];
      this.state = 'configured';
    }
    decode({ type, timestamp, data }: EncodedVideoChunkInit) {
      if (!this.started && type !== 'key') throw new DOMException('A key frame is required after configure() or flush().', 'DataError');
      this.started = true;
      const [kind, format] = data as Uint8Array;
      const bad = kind === DAMAGED || format !== this.format || fails(this.number, timestamp / 70_000);
      this.decodeQueueSize++;
      this.busy.push(this.turn(bad).then(() => {
        if (this.state === 'closed') return;
        this.decodeQueueSize--;
        if (bad) {
          this.state = 'closed';
          this.init.error(new DOMException('Decoding error.', 'EncodingError'));
          return;
        }
        if (kind !== SILENT) this.held.push(timestamp);
        this.emit(holds);
        this.ondequeue?.();
      }));
    }
    private emit(keep: number) {
      while (this.held.length > keep) {
        const timestamp = this.held.shift()!;
        decoded.push(timestamp / 70_000);
        open++;
        this.init.output({ timestamp, close: () => { open--; } } as unknown as VideoFrame);
      }
    }
    async flush() {
      this.started = false;
      if (flushRejects) throw new DOMException('Flush failed', 'InvalidStateError');
      await Promise.all(this.busy);
      if (this.state === 'closed') throw new DOMException('Aborted', 'AbortError');
      this.emit(0);
    }
    close() { this.state = 'closed'; }
  });
  const shown: number[] = [];
  const held: (number | undefined)[] = [];
  const failed = vi.fn();
  const skipped: number[] = [];
  const leftOut: number[] = [];
  const repaired = vi.fn((info: { sequence: number }) => { leftOut.push(info.sequence); });
  const decoder = new Decoder((frame, info) => { shown.push(info.sequence); held.push(info.repairMs); frame.close(); }, failed, undefined, undefined, allowReorder,
    (info) => { skipped.push(info.sequence); }, false, repairs ? repaired : undefined);
  const settle = async () => { for (let i = 0; i < 4_000; i++) await Promise.resolve(); };
  const give = async (...pictures: Picture[]) => { for (const item of pictures) { decoder.push(item); await settle(); } };
  /** Pictures given in one go, as after a pause in the network. */
  const burst = async (...pictures: Picture[]) => { for (const item of pictures) decoder.push(item); await settle(); };
  return { decoder, configs, decoded, shown, held, failed, skipped, leftOut, repaired, settle, give, burst, open: () => open };
}

const good = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => picture(from + index));
const bad = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => picture(from + index, { damaged: true }));
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => from + index);

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

/**
 * A decoder that holds one picture back loses it with the damaged one after it, and the last one given is still in it:
 * `later` is for such a decoder.
 */
describe.each([['puts each picture out at once', 0], ['holds one picture back', 1]])('a damaged live picture, with a decoder that %s', (_which, holds) => {
  const later = holds === 1;
  const start = (options: Setup = {}) => setup({ holds, ...options });

  it('is left out, and the pictures after it are shown without waiting for a key', async () => {
    const f = start();
    await f.give(...good(1, 3), ...bad(4, 4), ...good(5, 7));
    expect(f.shown).toEqual(later ? [1, 2, 5, 6] : [1, 2, 3, 5, 6, 7]);
    expect(f.leftOut).toEqual(later ? [3, 4] : [4]);
    expect(f.skipped).toEqual([]);
    expect(f.failed).not.toHaveBeenCalled();
    // The new decoder is set up as the first was, though only the first key carried the settings.
    expect(f.configs).toHaveLength(2);
    expect(f.configs[1]).toEqual(f.configs[0]);
    // Pictures decoded again are not shown again, nor kept.
    expect(f.decoded).toEqual(later ? [1, 2, 1, 2, 5, 6] : [1, 2, 3, 1, 2, 3, 5, 6, 7]);
    expect(f.open()).toBe(0);
    expect(f.decoder.length).toBe(holds);
    expect(f.decoder.retainedBytes).toBe(4 * holds);
  });

  it('is left out when it is the key: the pictures after it follow the ones before it', async () => {
    const f = start();
    await f.give(...good(1, 3), picture(4, { key: true, damaged: true }), ...good(5, 6), picture(7, { key: true }), ...good(8, 9),
      ...bad(10, 10), ...good(11, 12));
    expect(f.shown).toEqual(later ? [1, 2, 5, 6, 7, 8, 11] : [1, 2, 3, 5, 6, 7, 8, 9, 11, 12]);
    expect(f.leftOut).toEqual(later ? [3, 4, 9, 10] : [4, 10]);
    // After the good key, only its own group is decoded again.
    expect(f.decoded.slice(later ? 8 : 11)).toEqual(later ? [7, 8, 11] : [7, 8, 9, 11, 12]);
    expect(f.failed).not.toHaveBeenCalled();
  });

  it('takes with it every picture in the decoder that is not out yet, and none that waits outside it', async () => {
    const f = start({ outputAfter: 30, errorAfter: 2 });
    await f.give(...good(1, 3));
    // The decoder takes eight at a time.
    await f.burst(picture(4), ...bad(5, 5), ...good(6, 14));
    await f.give(picture(15));
    expect(f.shown).toEqual(later ? [1, 2, 12, 13, 14] : [1, 2, 3, 12, 13, 14, 15]);
    expect(f.leftOut).toEqual(later ? range(3, 11) : range(4, 11));
    expect(f.configs).toHaveLength(2);
    expect(f.skipped).toEqual([]);
    expect(f.failed).not.toHaveBeenCalled();
    expect(f.open()).toBe(0);
  });

  it('does not stop the pictures that came while the decoder was set up again, one of them damaged too', async () => {
    let release: (() => void) | undefined;
    const f = start({ supported: () => new Promise<void>((resolve) => { release = resolve; }) });
    const ready = async () => { release?.(); await f.settle(); };
    await f.give(picture(1)); await ready();
    await f.give(...good(2, 3), ...bad(4, 4), picture(5), picture(6)); await ready();
    expect(f.shown).toEqual(later ? [1, 2, 5] : [1, 2, 3, 5, 6]);
    await f.give(...bad(7, 7)); await ready();
    await f.give(...good(8, 9));
    expect(f.shown).toEqual(later ? [1, 2, 5, 8] : [1, 2, 3, 5, 6, 8, 9]);
    expect(f.leftOut).toEqual(later ? [3, 4, 6, 7] : [4, 7]);
    expect(f.failed).not.toHaveBeenCalled();
  });

  it('fails the stream when no picture came out before it, to go on from', async () => {
    const f = start();
    await f.give(...later ? [picture(1), ...bad(2, 2)] : bad(1, 1));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.repaired).not.toHaveBeenCalled();
  });

  it('fails the stream after six repairs between two good keys, and counts again from the next good key', async () => {
    const f = start();
    // A decoder that holds one back needs a good picture between, for the last of the group to come out again.
    const six = (from: number) => later ? range(0, 5).flatMap((n) => [picture(from + 2 * n), ...bad(from + 2 * n + 1, from + 2 * n + 1)]) : bad(from, from + 5);
    await f.give(...good(1, 3), ...six(4), picture(20, { key: true }), ...good(21, 22), ...six(23));
    expect(f.failed).not.toHaveBeenCalled();
    // The first six, now that a picture has come out after them; the next six have had none.
    expect(f.leftOut).toEqual(later ? range(4, 15) : range(4, 9));
    const told = f.leftOut.length;
    await f.give(...later ? good(40, 40) : [], ...bad(41, 41));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.leftOut).toHaveLength(told);
  });

  it.each([
    ['pictures', 151, 4],
    ['bytes', 5, 4 * 1024 * 1024],
  ])('fails the stream in a group with too many %s to decode again, until the next key', async (_what, count, bytes) => {
    const long = start();
    await long.give(...good(1, count).map((_, index) => picture(index + 1, { bytes })), picture(count + 1, { damaged: true }));
    expect(long.failed).toHaveBeenCalledOnce();
    expect(long.repaired).not.toHaveBeenCalled();
    vi.unstubAllGlobals();

    const next = start();
    await next.give(...good(1, count).map((_, index) => picture(index + 1, { bytes })), picture(count + 1, { key: true }),
      ...good(count + 2, count + 3), ...bad(count + 4, count + 4), ...good(count + 5, count + 6));
    expect(next.failed).not.toHaveBeenCalled();
    expect(next.shown.slice(count)).toEqual((later ? [1, 2, 5] : [1, 2, 3, 5, 6]).map((index) => count + index));
  });

  it('fails an H.265 stream at once: its decoders take no picture that refers to one left out', async () => {
    const f = start();
    await f.give(...range(1, 3).map((sequence) => picture(sequence, { hevc: true })), picture(4, { hevc: true, damaged: true }));
    expect(f.shown).toEqual(later ? [1, 2] : [1, 2, 3]);
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.configs).toHaveLength(1);
    expect(f.decoder.keptBytes).toBe(0);
  });

  it('fails the stream for a decoder not asked to carry on (recorded playback)', async () => {
    const f = start({ repairs: false });
    await f.give(...good(1, 3), ...bad(4, 4));
    expect(f.failed).toHaveBeenCalledOnce();
  });

  it('counts a picture passed over without an output once, and never shows it after a later one', async () => {
    // Decoded again, the second decoder does put out the picture the first passed over.
    const f = start();
    const passed = picture(2, { silent: true });
    await f.give(picture(1), passed, ...good(3, 4));
    expect(f.skipped).toEqual([2]);
    passed.data[0] = GOOD;
    await f.give(...bad(5, 5), ...good(6, 7));
    expect(f.shown).toEqual(later ? [1, 3, 6] : [1, 3, 4, 6, 7]);
    expect(f.skipped).toEqual([2]);
    passed.data[0] = SILENT;
    await f.give(...bad(8, 8), ...good(9, 10));
    expect(f.shown).toEqual(later ? [1, 3, 6, 9] : [1, 3, 4, 6, 7, 9, 10]);
    expect(f.skipped).toEqual([2]);
  });

  it('is never decoded on from a retained still', async () => {
    const f = start();
    await f.give(picture(1, { still: true }), picture(2, { key: true, damaged: true }));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.repaired).not.toHaveBeenCalled();
    vi.unstubAllGlobals();

    const next = start();
    await next.give(picture(1, { still: true }), picture(2, { key: true }), ...good(3, 4), ...bad(5, 5), ...good(6, 7));
    expect(next.failed).not.toHaveBeenCalled();
    expect(next.shown).toEqual(later ? [1, 2, 3, 6] : [1, 2, 3, 4, 6, 7]);
    expect(next.decoded.filter((sequence) => sequence === 1)).toHaveLength(1);
    vi.unstubAllGlobals();

    // Nor from a still in other settings, though the decoder starts again at it.
    const other = start();
    await other.give(...good(1, 2), picture(3, { key: true, still: true, format: 40 }), picture(4, { key: true, format: 40, bare: true }),
      picture(5, { format: 40, bare: true, damaged: true }));
    expect(other.failed).toHaveBeenCalledTimes(later ? 1 : 0);
    expect(other.decoder.keptBytes).toBe(later ? 0 : 4);
    vi.unstubAllGlobals();

    const first = start();
    await first.give(...good(1, 2), picture(3, { key: true, still: true, format: 40 }), picture(4, { key: true, format: 40, bare: true, damaged: true }));
    expect(first.failed).toHaveBeenCalledOnce();
  });

  it('keeps nothing after a key that decodes with more behind it than may be decoded again', async () => {
    const f = start({ outputAfter: 5, errorAfter: 5 });
    const bytes = 3 * 1024 * 1024;
    await f.burst(...range(1, 6).map((sequence) => picture(sequence, { bytes })), picture(7, { key: true, bytes }),
      ...range(8, 14).map((sequence) => picture(sequence, { bytes })), picture(15, { damaged: true }));
    expect(f.shown).toEqual(range(1, 14 - holds));
    expect(f.decoder.keptBytes).toBe(0);
    expect(f.repaired).not.toHaveBeenCalled();
    expect(f.failed).toHaveBeenCalledOnce();
  });

  it.each([['one at a time', false], ['in one go', true]])('sets the decoder up again at a key with other settings, %s, and carries on in those', async (_how, together) => {
    const f = start({ outputAfter: 5, errorAfter: 5 });
    const same = { format: 40, bare: true };
    const stream = [...good(1, 2), picture(3, { key: true, format: 40 }), picture(4, same), picture(5, same), picture(6, { ...same, damaged: true })];
    if (together) await f.burst(...stream);
    else await f.give(...stream);
    await f.give(picture(7, same), picture(8, same));
    expect(f.shown).toEqual(later ? [1, 2, 3, 4, 7] : [1, 2, 3, 4, 5, 7, 8]);
    expect(f.leftOut).toEqual(later ? [5, 6] : [6]);
    expect(f.failed).not.toHaveBeenCalled();
    expect(f.configs.map(({ codec }) => codec)).toEqual(['avc1.64001F', 'avc1.640028', 'avc1.640028']);
  });

  it.each([
    ['is damaged', { key: true, format: 40, damaged: true }],
    ['came without its settings', { key: true, format: 40, bare: true, width: 1280 }],
  ])('never goes on in the old settings when a key with other ones %s', async (_what, options) => {
    const f = start();
    await f.give(...good(1, 3), picture(4, options));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.leftOut).toEqual([]);
  });

  it('goes on at a key with other settings though the old decoder cannot be emptied', async () => {
    const f = start({ flushRejects: true });
    await f.give(...good(1, 2), picture(3, { key: true, format: 40 }), picture(4, { format: 40, bare: true }), picture(5, { format: 40, bare: true }));
    expect(f.shown).toEqual(later ? [1, 3, 4] : [1, 2, 3, 4, 5]);
    expect(f.skipped).toEqual(later ? [2] : []);
    expect(f.failed).not.toHaveBeenCalled();
  });

  it('is counted as passed over when a key with other settings comes before any picture after it', async () => {
    const f = start();
    const same = { format: 40, bare: true };
    await f.give(...good(1, 3), ...bad(4, 4), picture(5, { key: true, format: 40 }), picture(6, same), picture(7, { ...same, damaged: true }), picture(8, same), picture(9, same));
    expect(f.shown).toEqual(later ? [1, 2, 5, 8] : [1, 2, 3, 5, 6, 8, 9]);
    expect(f.skipped).toEqual(later ? [3, 4] : [4]);
    expect(f.leftOut).toEqual(later ? [6, 7] : [7]);
  });

  it('is never a picture that came out before: a decoder failing on one of those fails the stream', async () => {
    const f = start({ outputAfter: 30, errorAfter: 2, fails: (decoder, sequence) => decoder > 1 && sequence === 2 });
    await f.give(...good(1, 4), ...bad(5, 5));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.configs).toHaveLength(2);
    expect(f.leftOut).toEqual([]);
  });

  it('is not looked for behind one that came out before: any failure while those are in the decoder is the decoder’s', async () => {
    // Decoder 2 fails on 2, which came out of decoder 1, with a good new picture right behind it.
    let release: (() => void) | undefined;
    const f = start({ outputAfter: 30, errorAfter: 2, fails: (decoder, sequence) => decoder > 1 && sequence === 2,
      supported: () => new Promise<void>((resolve) => { release = resolve; }) });
    await f.give(picture(1)); release?.(); await f.settle();
    await f.give(...good(2, 4), ...bad(5, 5), picture(6)); release?.(); await f.settle();
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.configs).toHaveLength(2);
    expect(f.leftOut).toEqual([]);
    // 6 was not left out: it is dropped with the stream.
    const dropped: number[] = [];
    f.decoder.clear((info) => { dropped.push((info as Picture).sequence); });
    expect(dropped).toEqual(later ? [4, 5, 6] : [5, 6]);
  });

  it.each([
    ['H.264 in other settings', {}],
    ['H.265', { hevc: true }],
  ])('does not hold up a change to %s: the old decoder may fail, it is done with', async (_what, codec) => {
    const f = start({ outputAfter: 5, errorAfter: 5 });
    await f.give(...good(1, 3));
    const same = { ...codec, format: 40, bare: true };
    // The damaged one is in the old decoder when the key comes: it fails, and its flush rejects after that.
    await f.burst(...bad(4, 4), picture(5, { ...codec, key: true, format: 40 }), picture(6, same), picture(7, same));
    expect(f.failed).not.toHaveBeenCalled();
    expect(f.configs).toHaveLength(2);
    expect(f.shown).toEqual(later ? [1, 2, 5, 6] : [1, 2, 3, 5, 6, 7]);
    expect(f.skipped).toEqual(later ? [3, 4] : [4]);
    expect(f.leftOut).toEqual([]);
    expect(f.decoder.keptBytes).toBe('hevc' in codec ? 0 : 12);
  });

  it('changes from H.265 to H.264 too, and can go on past a damaged picture from there', async () => {
    const f = start();
    const avc = { format: 40, bare: true };
    await f.give(picture(1, { hevc: true }), picture(2, { hevc: true }), picture(3, { key: true, format: 40 }), picture(4, avc), picture(5, avc),
      picture(6, { ...avc, damaged: true }), picture(7, avc), picture(8, avc));
    expect(f.shown).toEqual(later ? [1, 2, 3, 4, 7] : [1, 2, 3, 4, 5, 7, 8]);
    expect(f.leftOut).toEqual(later ? [5, 6] : [6]);
    expect(f.failed).not.toHaveBeenCalled();
  });

  it('fails a stream that may be out of order, of which nothing is kept', async () => {
    const f = start({ allowReorder: true });
    await f.give(...good(1, 3));
    expect(f.decoder.keptBytes).toBe(0);
    await f.give(picture(4, { key: true, format: 40 }));
    expect(f.decoder.keptBytes).toBe(0);
    expect(f.configs).toHaveLength(1);
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.leftOut).toEqual([]);
  });

  it('keeps nothing after a key with a retained still behind it already', async () => {
    const f = start({ outputAfter: 5, errorAfter: 5 });
    // The first still leaves nothing kept; the second comes before the key ahead of it is out.
    await f.give(picture(1, { still: true }));
    await f.burst(picture(2, { key: true }), picture(3), picture(4, { key: true, still: true }), picture(5));
    expect(f.decoder.keptBytes).toBe(0);
    await f.give(...bad(6, 6));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.repaired).not.toHaveBeenCalled();
  });

  it(`may be followed by another at once${later ? ', but then waits for the next key: the decoder still holds one that came out before' : ''}`, async () => {
    const f = start();
    await f.give(...good(1, 3), ...bad(4, 5), ...good(6, 7));
    expect(f.failed).toHaveBeenCalledTimes(later ? 1 : 0);
    if (!later) expect(f.shown).toEqual([1, 2, 3, 6, 7]);
    expect(f.leftOut).toEqual(later ? [] : [4, 5]);
  });

  it('is counted as left out only once a new picture has come out after it, and as dropped if none does', async () => {
    const f = start({ refuses: (decoder) => decoder > 1 });
    await f.give(...good(1, 3), ...bad(4, 4));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.leftOut).toEqual([]);
    const dropped: number[] = [];
    f.decoder.clear((info) => { dropped.push((info as Picture).sequence); });
    expect(dropped).toEqual(later ? [3, 4] : [4]);
    vi.unstubAllGlobals();

    const next = start();
    await next.give(...good(1, 3), ...bad(4, 4));
    expect(next.leftOut).toEqual([]);
    await next.give(...good(5, 5 + holds));
    expect(next.leftOut).toEqual(later ? [3, 4] : [4]);
  });

  it('waits for the next key when the first picture after a damaged key fails too', async () => {
    const f = start();
    await f.give(...good(1, 3), picture(4, { key: true, damaged: true }), ...bad(5, 5));
    expect(f.failed).toHaveBeenCalledOnce();
    expect(f.configs).toHaveLength(2);
    expect(f.leftOut).toEqual([]);
  });

  // Each picture takes 20 ms to decode here, and setting a decoder up as long as `gate` says.
  function timed() {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
    let gate = 0;
    const f = start({ takes: 20, supported: () => new Promise<void>((resolve) => { setTimeout(resolve, gate); }) });
    const run = async (ms: number) => { for (let t = 0; t < ms; t += 5) { vi.advanceTimersByTime(5); await f.settle(); } };
    return { f, run, gate: (ms: number) => { gate = ms; } };
  }

  it('tells each picture how long it waited for the group to be decoded again, not how long it took to come out', async () => {
    const { f, run, gate } = timed();
    f.decoder.push(picture(1)); await run(100);
    for (const item of good(2, 3)) { f.decoder.push(item); await run(100); }
    gate(100);
    f.decoder.push(picture(4, { damaged: true })); await run(20);
    // The new decoder is ready 100 ms after the failure, and takes 20 ms for each picture before 4 that had come out.
    await run(40); f.decoder.push(picture(5));
    await run(30); f.decoder.push(picture(6));
    await run(30);
    // Those are in the decoder when 7 comes, and it waits for them too.
    f.decoder.push(picture(7)); await run(300);
    // The decoder is long done with the group, whatever it still holds.
    for (const item of good(8, 10)) { f.decoder.push(item); await run(100); }
    expect(f.shown).toEqual(later ? [1, 2, ...range(5, 9)] : [1, 2, 3, ...range(5, 10)]);
    expect(f.held).toEqual(f.shown.map((sequence) => sequence < 5 || sequence > 7 ? undefined : (later ? 100 : 120) - 30 * (sequence - 5)));
  });

  it('tells a picture nothing of a wait that was over when it came, though one decoded again is still held back', async () => {
    const { f, run } = timed();
    for (const item of [...good(1, 3), ...bad(4, 4)]) { f.decoder.push(item); await run(100); }
    for (const item of good(5, 7)) { f.decoder.push(item); await run(100); }
    expect(f.held.every((held) => held === undefined)).toBe(true);
  });

  it('adds up the waits of a picture that waited twice, without the time between them', async () => {
    const { f, run, gate } = timed();
    f.decoder.push(picture(1)); await run(100);
    f.decoder.push(picture(2)); await run(100);
    gate(50);
    // More than the decoder takes at once, so the last of them wait outside it past both failures.
    for (const item of [...bad(3, 3), ...good(4, 14), ...bad(15, 15), ...good(16, 26)]) f.decoder.push(item);
    await run(3_000);
    expect(f.leftOut.length).toBeGreaterThan(8);
    expect(f.failed).not.toHaveBeenCalled();
    const last = f.held[f.shown.indexOf(25)]!;
    // Two set-ups, and decoding 1 and 2, then those and 11 to 14, again. A decoder that holds one back had lost 2 and 14 with
    // the damaged ones, and does not say when the last of a group is decoded.
    const again = later ? 0 + 4 : 2 + 6;
    expect(last).toBeGreaterThanOrEqual(100 + again * 20 - 5);
    expect(last).toBeLessThanOrEqual(100 + again * 20 + 5);
  });
});

it('says how much a live decoder keeps to go on past a damaged picture', async () => {
  const f = setup();
  await f.give(picture(1, { bytes: 100 }), picture(2, { bytes: 20 }));
  expect(f.decoder.keptBytes).toBe(120);
  expect(f.decoder.retainedBytes).toBe(0);
  await f.give(picture(3, { key: true, bytes: 50 }));
  expect(f.decoder.keptBytes).toBe(50);
  f.decoder.clear();
  expect(f.decoder.keptBytes).toBe(0);
});
