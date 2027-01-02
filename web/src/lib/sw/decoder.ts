import type { Codec } from './api';
import { prepareAvcDescription, rewriteAvcSample } from './avc-sps';
import { rewriteHevcDescription, rewriteHevcSample } from './hevc-vps';
import { sameFields } from './same';
import type { DeviceSize } from './stream-choice';
import type { Picture } from './wire';

export const LIVE_QUEUE_MAX = 512;
export const LIVE_BYTES_MAX = 32 * 1024 * 1024;
const DECODE_AHEAD = 8;
const STALL_MS = 2_000;
const STALL_TIMER_SLIP_MS = 1_000;
const REORDER_STALL_SUBMISSIONS = 17;
/** The most a decoder keeps to carry on past a damaged picture (`Decoder.repair`): longer groups wait for the next key. */
const GROUP_PICTURES_MAX = 150;
const GROUP_BYTES_MAX = 16 * 1024 * 1024;
/** Times the pictures since the last good key are decoded again before the stream is taken as failing. */
const REPAIRS_MAX = 6;

export type FrameInfo = Omit<Picture, 'data' | 'config'> & { bitDepth?: number; receivedAtUs?: number; receipt?: number; readyAtUs?: number;
  /** How long this picture waited for a group being decoded again (`Decoder.repair`), when it did. */
  repairMs?: number };
/**
 * `settled`: its frame has come out, or a later picture's came out without it, so decoding it again (`Decoder.repair`) only
 * rebuilds what later pictures refer to. `waitedFrom`: `Decoder.replayedMs` when it
 * came.
 */
type QueuedPicture = Picture & Pick<FrameInfo, 'receivedAtUs' | 'receipt'> & { settled?: boolean; waitedFrom?: number };
type Pending = { info: FrameInfo; bytes: number; picture: QueuedPicture };
export class UnsupportedCodec extends Error {
  override name = 'UnsupportedCodec';
}
/**
 * The support check said yes and the decoder then could not be set up for the stream: `configure()` threw,
 * apart from a decoder that took its settings and failed on a picture.
 */
export class DecoderSetupError extends Error {
  override name = 'DecoderSetupError';
}

type HevcDescription = { lengthBytes: number; arrays: number; nalTypes: number[] };
type HevcChunk = { type: 'key' | 'delta'; bytes: number; nalTypes: number[] };
export type DecoderDiagnostic = {
  stage: 'support check' | 'configure' | 'decode' | 'error callback' | 'stall';
  name: string;
  message: string;
  codec: string | null;
  descriptionBytes: number;
  hevc?: HevcDescription;
  chunk?: HevcChunk;
  chunkContext?: 'initial key' | 'submission' | 'last submitted';
  firstChunk?: HevcChunk;
};

function hevcDescription(data: Uint8Array): HevcDescription | undefined {
  if (data.length < 23 || data[0] !== 1) return undefined;
  const arrays = data[22];
  const nalTypes: number[] = [];
  for (let array = 0, position = 23; array < arrays && position + 3 <= data.length; array++) {
    nalTypes.push(data[position] & 63);
    const count = data[position + 1] * 256 + data[position + 2];
    position += 3;
    for (let unit = 0; unit < count && position + 2 <= data.length; unit++) {
      position += 2 + data[position] * 256 + data[position + 1];
    }
  }
  return { lengthBytes: (data[21] & 3) + 1, arrays, nalTypes };
}

function hevcChunk(data: Uint8Array, key: boolean, lengthBytes: number): HevcChunk {
  const nalTypes: number[] = [];
  if (lengthBytes) {
    for (let position = 0; position + lengthBytes < data.length;) {
      let length = 0;
      for (let byte = 0; byte < lengthBytes; byte++) length = length * 256 + data[position++];
      if (length < 2 || position + length > data.length) break;
      if (nalTypes.length < 64) nalTypes.push((data[position] >> 1) & 63);
      position += length;
    }
  }
  return { type: key ? 'key' : 'delta', bytes: data.byteLength, nalTypes };
}

function hexadecimal(bytes: Uint8Array) {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export function compressedBitDepth(codec: Codec, config: Uint8Array) {
  if (codec === 'hevc' && config.length >= 23) return 8 + (config[17] & 7);
  // These AVC profiles permit samples wider than eight bits. Opaque frames from
  // them are budgeted conservatively when allocationSize cannot inspect them.
  return codec === 'avc' && [110, 122, 244].includes(config[1]) ? 10 : 8;
}

export function codecString(codec: Codec, description: Uint8Array) {
  if (codec === 'avc' && description.length >= 7 && description[0] === 1) {
    return 'avc1.' + hexadecimal(description.subarray(1, 4)).toUpperCase();
  }
  if (codec === 'hevc' && description.length >= 23 && description[0] === 1) {
    const profile = description[1];
    const space = ['', 'A', 'B', 'C'][profile >> 6];
    const tier = profile & 0x20 ? 'H' : 'L';
    let compatibility = 0;
    for (let bit = 0; bit < 32; bit++) {
      compatibility = (compatibility * 2 + ((description[5 - (bit >> 3)] >> (bit % 8)) & 1)) >>> 0;
    }
    const constraints = [...description.subarray(6, 12)];
    while (constraints.length > 1 && constraints.at(-1) === 0) constraints.pop();
    const suffix = constraints.map((value) => '.' + value.toString(16).toUpperCase()).join('');
    return `hvc1.${space}${profile & 31}.${compatibility.toString(16).toUpperCase()}.${tier}${description[12]}${suffix}`;
  }
  throw new Error('Invalid decoder configuration record.');
}

async function supported(config: VideoDecoderConfig) {
  try { return (await VideoDecoder.isConfigSupported(config)).supported === true; }
  catch { return false; }
}

export async function availableCodecs(): Promise<Codec[]> {
  if (typeof VideoDecoder === 'undefined') return [];
  const variants: Record<Codec, string[]> = {
    avc: ['avc1.42001E', 'avc1.640028'],
    hevc: ['hvc1.1.6.L93.B0', 'hvc1.2.4.L120.B0'],
  };
  const checks = await Promise.all((Object.keys(variants) as Codec[]).map(async (codec) =>
    (await Promise.all(variants[codec].map((variant) => supported({ codec: variant })))).some(Boolean) ? codec : null));
  return checks.filter((codec): codec is Codec => codec !== null);
}

/**
 * Whether live pictures can go on from `picture` once one after it is left out (`Decoder.repair`). Not from a retained
 * still, and not in H.265: Chrome's and WebKit's decoders fail on every picture that refers to a missing one, up to the
 * next key, where their H.264 decoders decode it from what they have.
 */
function canGoOn(picture: Picture) { return !picture.still && picture.codec === 'avc'; }

// Every VideoDecoder made here, until it is seen closed: what `decodersAlive` counts.
const made = new Set<VideoDecoder>();

/** How many video decoders this context has made and not yet closed (a decoder that failed closes itself). */
export function decodersAlive() {
  if (!__SW_TEST_HOOKS__) return 0;
  for (const decoder of made) if (decoder.state === 'closed') made.delete(decoder);
  return made.size;
}

export class Decoder {
  private decoder?: VideoDecoder;
  private queue: QueuedPicture[] = [];
  private pending = new Map<number, Pending[]>();
  private pendingCount = 0;
  private bytes = 0;
  private generation = 0;
  private configuring = false;
  /** Waiting for the last pictures in the old settings (`change`). */
  private changing = false;
  private avcLengthBytes = 0;
  private hevcLengthBytes = 0;
  private configuration?: { codec: Codec; width: number; height: number; bytes: Uint8Array<ArrayBuffer> };
  private onIdle?: () => void;
  private stall?: ReturnType<typeof setTimeout>;
  private submissionsSinceOutput = 0;
  private owesOutputSince?: number;
  private stallSubmissions = 1;
  private diagnosticConfig?: Pick<DecoderDiagnostic, 'codec' | 'descriptionBytes' | 'hevc'>;
  private firstChunk?: HevcChunk;
  private recentChunk?: HevcChunk;
  /**
   * With `repaired`: the pictures given since the last key that decoded, that key first, or null when there are too many
   * to keep (until the next key decodes).
   */
  private group: QueuedPicture[] | null = [];
  private groupBytes = 0;
  /** Times the group was decoded again since the last key that decoded. */
  private repairs = 0;
  /** Pictures left out since a new one last came out, told of when the next does. */
  private leftOut: FrameInfo[] = [];
  /** A key is among those left out last. */
  private keyLeftOut = false;
  /**
   * For how long, all told, decoding groups again kept the decoder from later pictures: from each repair until its group
   * is through the new decoder, all but as many pictures as that holds back. A picture waited for as much of it as passed
   * between coming and coming out.
   */
  private replayed = 0;
  private replayingSince?: number;
  /** How many pictures the decoder holds back until it has more: the fewest left in it when one came out. */
  private holdsBack = Infinity;

  /**
   * `repaired`: carries on past a damaged picture (`repair`), called with each picture left out for it once a new one
   * has come out after it. Those are not among the `skipped`. For in-order live H.264.
   */
  constructor(private readonly output: (frame: VideoFrame, info: FrameInfo) => void,
    private readonly failure: (error: Error, diagnostic?: DecoderDiagnostic) => void,
    private readonly spent: (ms: number) => void = () => {}, private readonly canFeed: (submitted: number, next: Picture) => boolean = () => true,
    private readonly allowReorder = false, private readonly skipped?: (info: FrameInfo) => void,
    private readonly diagnostics = false, private readonly repaired?: (leftOut: FrameInfo) => void) {}

  get length() { return this.queue.length + this.pendingCount; }
  get retainedBytes() { return this.bytes; }
  /** The first picture that can go on waiting when those not yet given to the decoder are more than `limit` bytes: the ones before it are due now. */
  staysWithin(limit: number): Picture | undefined {
    let left = this.queue.reduce((sum, { data }) => sum + data.buffer.byteLength, 0);
    if (left <= limit) return undefined;
    for (const picture of this.queue) {
      if (left <= limit) return picture;
      left -= picture.data.buffer.byteLength;
    }
    return this.queue.at(-1);
  }
  /** Bytes of the pictures kept for `repair`; those still to be decoded are in `retainedBytes` too. */
  get keptBytes() { return this.groupBytes; }

  visitPending(visit: (info: FrameInfo) => void) {
    if (!__SW_TEST_HOOKS__) return;
    for (const info of this.leftOut) visit(info);
    for (const picture of this.queue) if (!picture.settled) visit(picture);
    for (const batch of this.pending.values()) for (const { info, picture } of batch) if (!picture.settled) visit(info);
  }

  clear(discard?: (info: Pick<FrameInfo, 'still' | 'receipt'>) => void) {
    this.generation++;
    this.cancelStall();
    const dropped = this.length;
    if (discard) {
      // Left out for nothing: no picture came out after them.
      for (const info of this.leftOut) discard(info);
      for (const item of this.queue) if (!item.settled) discard(item);
      for (const batch of this.pending.values()) for (const item of batch) if (!item.picture.settled) discard(item.info);
    }
    if (this.decoder && this.decoder.state !== 'closed') this.decoder.close();
    this.decoder = undefined;
    this.configuration = undefined;
    this.avcLengthBytes = 0;
    this.hevcLengthBytes = 0;
    this.diagnosticConfig = undefined;
    this.firstChunk = this.recentChunk = undefined;
    this.queue = [];
    this.pending.clear();
    this.pendingCount = 0;
    this.bytes = 0;
    this.group = [];
    this.groupBytes = this.repairs = 0;
    this.leftOut = [];
    this.keyLeftOut = false;
    this.replayingSince = undefined;
    this.holdsBack = Infinity;
    this.configuring = this.changing = false;
    const resolve = this.onIdle;
    this.onIdle = undefined;
    resolve?.();
    return dropped;
  }

  matches(picture: Picture) {
    const config = this.configuration;
    return !!config && config.codec === picture.codec && config.width === picture.width && config.height === picture.height &&
      config.bytes.length === picture.config.length && config.bytes.every((byte, index) => byte === picture.config[index]);
  }

  push(picture: QueuedPicture) {
    picture.waitedFrom = this.replayedMs;
    this.bytes += picture.data.buffer.byteLength;
    this.queue.push(picture);
    this.keep(picture);
    if (!this.decoder && !this.configuring) {
      this.configuring = true;
      void this.configure(picture, this.generation);
    } else this.pump();
  }

  /** Keeps `picture` in case a later one is damaged (`repair`), while the group is small enough to decode again. */
  private keep(picture: QueuedPicture) {
    if (!this.repaired || this.allowReorder || !this.group) return;
    if (!canGoOn(picture)) {
      this.group = null;
      this.groupBytes = 0;
      return;
    }
    this.group.push(picture);
    this.groupBytes += picture.data.buffer.byteLength;
    this.capGroup();
  }

  private capGroup() {
    if (!this.group || (this.group.length <= GROUP_PICTURES_MAX && this.groupBytes <= GROUP_BYTES_MAX)) return;
    this.group = null;
    this.groupBytes = 0;
  }

  /** A key decoded: nothing before it is needed again. */
  private keyDecoded(key: QueuedPicture) {
    if (!this.repaired || this.allowReorder || !canGoOn(key)) return;
    this.repairs = 0;
    this.startGroup(key);
  }

  private startGroup(key: QueuedPicture) {
    // Pictures after the key not yet decoded were given to the decoder or wait in the queue: with those, the group is whole again.
    const kept = this.group ?? [...[...this.pending.values()].flat().map(({ picture }) => picture), ...this.queue];
    const at = kept.indexOf(key);
    const group = at < 0 ? [key, ...kept] : kept.slice(at);
    // One of them no use (`keep`), and those after it are not for the ones before it: nothing until the next key.
    if (!group.every(canGoOn)) {
      this.group = null;
      this.groupBytes = 0;
      return;
    }
    this.group = group;
    this.groupBytes = group.reduce((sum, { data }) => sum + data.buffer.byteLength, 0);
    this.capGroup();
  }

  /**
   * Carries on past a picture the decoder failed on, when it can: a decoder that fails is closed, and a new one starts
   * only at a key, seconds away on many cameras. The error does not say which picture failed, so every one in the decoder
   * that had not come out is left out: usually the damaged one alone, up to DECODE_AHEAD and what the decoder holds back
   * after a pause in the network. The pictures since the last good key that did come out are decoded again, only to
   * rebuild what later ones refer to, and the ones waiting follow. Until the next key those refer to pictures that are
   * missing (a key among them, perhaps): a little wrong where the picture changed, rather than no picture at all. H.264
   * only (`canGoOn`).
   *
   * New pictures follow the ones decoded again directly. Nothing waits for those to come out: a decoder may hold one back
   * until it is given the next, and one flushed takes nothing but a key.
   *
   * False, and the stream waits for its next key, when there is nothing to decode again, after REPAIRS_MAX since the last
   * good key, when a picture that came out before is still in the decoder (it may be the decoder that fails, not the
   * stream), and when a key was left out and nothing has come out since (what follows it needed it).
   */
  private repair() {
    const { group, configuration } = this;
    if (!this.repaired || !group?.[0]?.key || !group[0].settled || !configuration) return false;
    if (this.repairs >= REPAIRS_MAX || this.keyLeftOut) return false;
    const lost = [...this.pending.values()].flat();
    // A key in other settings than the decoder's is not a damaged one, and what follows it is not for this decoder.
    if (!lost.length || lost.some(({ picture }) => picture.settled || !this.fits(picture))) return false;
    this.repairs++;
    this.leftOut.push(...lost.map(({ info }) => info));
    this.keyLeftOut = lost.some(({ info }) => info.key);
    this.generation++;
    this.cancelStall();
    if (this.decoder && this.decoder.state !== 'closed') this.decoder.close();
    this.decoder = undefined;
    this.pending.clear();
    this.pendingCount = 0;
    const gone = new Set(lost.map(({ picture }) => picture));
    this.group = group.filter((picture) => !gone.has(picture));
    this.queue = [...this.group];
    this.groupBytes = this.bytes = this.group.reduce((sum, { data }) => sum + data.buffer.byteLength, 0);
    this.replayingSince = performance.now();
    this.configuring = true;
    const [first] = this.group;
    void this.configure({ ...first, config: first.config.length ? first.config : configuration.bytes }, this.generation);
    return true;
  }

  /** Ends the time counted for a replay (`replayed`) once its group is through the decoder. */
  private checkReplay() {
    if (this.replayingSince === undefined || this.queue[0]?.settled) return;
    const left = [...this.pending.values()].flat().filter(({ picture }) => picture.settled).length;
    if (left > this.holdsBack) return;
    this.replayed = this.replayedMs;
    this.replayingSince = undefined;
  }

  private get replayedMs() {
    return this.replayed + (this.replayingSince === undefined ? 0 : performance.now() - this.replayingSince);
  }

  /** Whether `picture` can go to the decoder as it is set up: a key without settings of its own keeps to those sent before. */
  private fits(picture: Picture) {
    const config = this.configuration;
    return !!config && (picture.config.length ? this.matches(picture) :
      config.codec === picture.codec && config.width === picture.width && config.height === picture.height);
  }

  /** A live key with other settings: once the pictures before it are out, a decoder set up for it takes over, starting at it. */
  private async change(key: QueuedPicture) {
    const { decoder, generation } = this;
    if (!decoder) return;
    this.changing = true;
    // The old decoder is done with once this ends, also when it fails: its error callback is not listened to any more, and
    // a picture it still owes is passed over.
    try { await decoder.flush(); } catch { /* The new decoder starts at the key all the same. */ }
    if (generation !== this.generation) return;
    this.releaseBefore(Infinity);
    // No picture came out after those left out: they were left out for nothing.
    for (const info of this.leftOut.splice(0)) this.skipped?.(info);
    this.keyLeftOut = false;
    this.repairs = 0;
    this.holdsBack = Infinity;
    this.cancelStall();
    this.generation++;
    this.changing = false;
    if (decoder.state !== 'closed') decoder.close();
    this.decoder = undefined;
    // Nothing decoded in the old settings is of use to pictures in the new ones.
    this.startGroup(key);
    this.configuring = true;
    void this.configure(key, this.generation);
  }

  /** Finish an archive epoch before configuring the next decoder. */
  async drain() {
    if (this.queue.length || this.configuring) {
      await new Promise<void>((resolve) => { this.onIdle = resolve; });
    }
    const decoder = this.decoder;
    if (decoder?.state === 'configured') {
      await decoder.flush();
      if (decoder === this.decoder) {
        this.releaseBefore(Infinity);
        this.cancelStall();
      }
    }
  }

  private releaseBefore(timestamp: number) {
    // v0 clients here offer in-order streams. A later output completes older submissions
    // even when one of them was metadata or a non-output unit.
    for (const [time, batch] of this.pending) {
      if (time >= timestamp) break;
      for (const pending of batch) {
        this.bytes -= pending.bytes;
        if (pending.picture.settled) continue;
        pending.picture.settled = true;
        this.skipped?.(pending.info);
      }
      this.pendingCount -= batch.length;
      this.pending.delete(time);
    }
  }

  private cancelStall() {
    if (this.stall !== undefined) clearTimeout(this.stall);
    this.stall = undefined;
    this.submissionsSinceOutput = 0;
    this.owesOutputSince = undefined;
  }

  private owesOutput() {
    return this.pendingCount > 0 && (this.submissionsSinceOutput >= this.stallSubmissions ||
      (this.decoder?.decodeQueueSize ?? 0) >= DECODE_AHEAD);
  }

  private watchOutput(now: number) {
    if (!this.owesOutput()) {
      this.owesOutputSince = undefined;
      return;
    }
    this.owesOutputSince ??= now;
    if (this.stall !== undefined) return;
    const dueAt = this.owesOutputSince + STALL_MS;
    this.stall = setTimeout(() => {
      this.stall = undefined;
      const firedAt = performance.now();
      if (!this.owesOutput()) {
        this.owesOutputSince = undefined;
        return;
      }
      if (firedAt - dueAt > STALL_TIMER_SLIP_MS) this.owesOutputSince = firedAt;
      if (firedAt - (this.owesOutputSince ?? firedAt) >= STALL_MS) {
        this.report(new Error('The decoder produced no pictures for two seconds.'), 'stall');
      } else this.watchOutput(firedAt);
    }, Math.max(0, dueAt - now));
  }

  private report(error: Error, stage: DecoderDiagnostic['stage']) {
    this.cancelStall();
    if (!this.diagnosticConfig) { this.failure(error); return; }
    const detail = error.cause instanceof Error ? error.cause : error;
    const chunkContext = !this.recentChunk ? undefined : stage === 'error callback' || stage === 'stall' ? 'last submitted' :
      stage === 'decode' ? 'submission' : 'initial key';
    this.failure(error, { ...this.diagnosticConfig, stage, name: detail.name, message: detail.message,
      chunk: this.recentChunk, chunkContext, firstChunk: this.firstChunk });
  }

  private async configure(picture: Picture, generation: number) {
    let created: VideoDecoder | undefined;
    let stage: DecoderDiagnostic['stage'] = 'configure';
    if (this.diagnostics) {
      const hevc = picture.codec === 'hevc' ? hevcDescription(picture.config) : undefined;
      this.diagnosticConfig = { codec: null, descriptionBytes: picture.config.byteLength, hevc };
      if (hevc) this.firstChunk = this.recentChunk = hevcChunk(picture.data, picture.key, hevc.lengthBytes);
    }
    try {
      const inOrderAvc = picture.codec === 'avc' && !this.allowReorder;
      const bitDepth = compressedBitDepth(picture.codec, picture.config);
      // Chromium reads a set vps_extension_flag as the start of an Annex F vps_extension() and fails when a
      // single-layer camera VPS has only version 1 extension data after it. The flag is cleared in the
      // description here and in every in-band VPS in pump().
      const avc = inOrderAvc ? prepareAvcDescription(picture.config) : undefined;
      const description = avc?.description ?? (picture.codec === 'hevc' ? rewriteHevcDescription(picture.config) : picture.config);
      const config: VideoDecoderConfig = {
        codec: codecString(picture.codec, picture.config), codedWidth: picture.width, codedHeight: picture.height,
        description, optimizeForLatency: true,
      };
      if (this.diagnosticConfig) {
        this.diagnosticConfig.codec = config.codec;
        this.diagnosticConfig.descriptionBytes = (config.description as Uint8Array | undefined)?.byteLength ?? 0;
      }
      stage = 'support check';
      const unsupported = `This browser cannot decode ${config.codec} at ${picture.width}×${picture.height}.`;
      let supported: boolean | undefined;
      try { supported = (await VideoDecoder.isConfigSupported(config)).supported; }
      catch (cause) { throw new UnsupportedCodec(unsupported, { cause }); }
      if (!supported) throw new UnsupportedCodec(unsupported);
      if (generation !== this.generation) return;
      stage = 'configure';
      const decoder = created = new VideoDecoder({
        output: (frame) => {
          if (generation !== this.generation) { frame.close(); return; }
          this.submissionsSinceOutput = 0;
          this.owesOutputSince = undefined;
          if (!this.allowReorder) this.releaseBefore(frame.timestamp);
          const batch = this.pending.get(frame.timestamp);
          const pending = batch?.shift();
          if (!pending) {
            frame.close();
            if (this.owesOutput()) this.watchOutput(performance.now());
            return;
          }
          if (!batch?.length) this.pending.delete(frame.timestamp);
          this.pendingCount--;
          this.bytes -= pending.bytes;
          this.holdsBack = Math.min(this.holdsBack, this.pendingCount);
          this.checkReplay();
          if (pending.picture.settled) frame.close();
          else {
            pending.picture.settled = true;
            if (pending.info.key) this.keyDecoded(pending.picture);
            pending.info.bitDepth = bitDepth;
            const waitedMs = this.replayedMs - (pending.picture.waitedFrom ?? 0);
            if (waitedMs > 0) pending.info.repairMs = waitedMs;
            this.output(frame, pending.info);
            // The repairs so far have worked.
            this.keyLeftOut = false;
            for (const info of this.leftOut.splice(0)) this.repaired?.(info);
          }
          this.pump();
        },
        error: (error) => { if (generation === this.generation && !this.changing && !this.repair()) this.report(error, 'error callback'); },
      });
      if (__SW_TEST_HOOKS__) made.add(decoder);
      decoder.configure(config);
      if (generation !== this.generation) { if (decoder.state !== 'closed') decoder.close(); return; }
      this.decoder = decoder;
      this.stallSubmissions = this.allowReorder || (avc && !avc.inOrder) ? REORDER_STALL_SUBMISSIONS : 1;
      this.avcLengthBytes = inOrderAvc && picture.config.length >= 7 ? (picture.config[4] & 3) + 1 : 0;
      this.hevcLengthBytes = picture.codec === 'hevc' && picture.config.length >= 23 ? (picture.config[21] & 3) + 1 : 0;
      this.configuration = { codec: picture.codec, width: picture.width, height: picture.height, bytes: picture.config.slice() };
      decoder.ondequeue = () => this.pump();
      this.configuring = false;
      this.pump();
    } catch (error) {
      if (created && created.state !== 'closed') created.close();
      if (generation === this.generation) {
        this.configuring = false;
        const failure = error instanceof Error ? error : new Error('Video configuration failed.');
        this.report(stage === 'configure' && !(failure instanceof UnsupportedCodec)
          ? new DecoderSetupError(failure.message, { cause: failure }) : failure, stage);
      }
    }
  }

  resume() { this.pump(); }

  private pump() {
    const decoder = this.decoder;
    if (!decoder || decoder.state !== 'configured' || this.changing) return;
    if (this.owesOutputSince !== undefined || this.owesOutput()) this.watchOutput(performance.now());
    try {
      while (this.queue.length && decoder.decodeQueueSize < DECODE_AHEAD && this.canFeed(this.pendingCount, this.queue[0])) {
        const started = performance.now();
        if (this.pendingCount >= 64) throw new Error('The decoder is retaining inputs without producing pictures.');
        const next = this.queue[0];
        if (this.repaired && !this.allowReorder && next.key && next.config.length && !this.matches(next)) {
          void this.change(next);
          return;
        }
        const picture = this.queue.shift()!;
        const { data, config: _config, settled: _settled, waitedFrom: _waitedFrom, ...info } = picture;
        const timestamp = info.ptsUs;
        let batch = this.pending.get(timestamp);
        if (!batch) this.pending.set(timestamp, batch = []);
        batch.push({ info, bytes: data.buffer.byteLength, picture });
        this.pendingCount++;
        this.checkReplay();
        this.submissionsSinceOutput++;
        const sample = this.avcLengthBytes ? rewriteAvcSample(data, this.avcLengthBytes) :
          this.hevcLengthBytes ? rewriteHevcSample(data, this.hevcLengthBytes) : data;
        const hevc = this.diagnosticConfig?.hevc;
        if (hevc) this.recentChunk = hevcChunk(sample, info.key, hevc.lengthBytes);
        decoder.decode(new EncodedVideoChunk({ type: info.key ? 'key' : 'delta', timestamp, data: sample }));
        const finished = performance.now();
        this.watchOutput(finished);
        this.spent(finished - started);
      }
    } catch (error) {
      this.report(error instanceof Error ? error : new Error('Video decode failed.'), 'decode');
    }
    if (!this.queue.length && this.onIdle) {
      const resolve = this.onIdle;
      this.onIdle = undefined;
      resolve();
    }
  }
}

export type CanvasContext = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

/**
 * The part of a picture to draw, as fractions of the picture (left and top edges, width and height): a zoomed camera
 * picture. Null or absent: the whole picture.
 */
export type PictureView = { readonly x: number; readonly y: number; readonly w: number; readonly h: number };

/** Whether two views draw the same part. */
export function sameView(a: PictureView | null, b: PictureView | null): boolean {
  return a === b || (!!a && !!b && a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h);
}

/**
 * What the canvas of a grid tile or an open camera holds, worked out in one place and sent as one message, so that no
 * picture is ever drawn with the part of one size and the canvas of another: the canvas's size, the part of the picture
 * drawn on it (null: all of it), and the size in device pixels the whole picture has there, which its stream is chosen for.
 */
export type TilePlace = {
  readonly size: DeviceSize;
  readonly view: PictureView | null;
  readonly picture: DeviceSize;
  /** An open camera in Fill: the canvas's edges mark the moving objects the crop leaves out, as a cropped tile's always do. A zoom, which the person chose, doesn't. */
  readonly marks?: boolean;
};

/** Whether two places ask the same of a canvas: the same one isn't sent again, since each message draws the picture again. */
export function samePlace(a: TilePlace, b: TilePlace): boolean {
  const same = (x: DeviceSize, y: DeviceSize) => x.width === y.width && x.height === y.height && x.ratio === y.ratio && sameFields(x.css, y.css);
  return a === b || (same(a.size, b.size) && same(a.picture, b.picture) && sameView(a.view, b.view) && !a.marks === !b.marks);
}

/** The height over the width of the whole picture a canvas shows the part `view` of. */
export function pictureRatio({ canvas }: CanvasContext, view: PictureView | null): number | undefined {
  return canvas.width > 0 ? (canvas.height / (view?.h ?? 1)) / (canvas.width / (view?.w ?? 1)) : undefined;
}

/** The width over the height of the whole picture a canvas shows the part `view` of: the camera's proportions, whichever stream it plays. */
export function pictureAspectOf(context: CanvasContext, view: PictureView | null): number | undefined {
  const ratio = pictureRatio(context, view);
  return ratio ? 1 / ratio : undefined;
}

/**
 * Draws the picture into the whole canvas, or only the part `view` names, taken from the decoded picture at its full
 * size, so a zoomed picture shows the stream's own detail and the canvas keeps its size.
 */
export function paint(context: CanvasContext, frame: VideoFrame, view: PictureView | null = null) {
  const { width, height } = context.canvas;
  if (!view) {
    context.drawImage(frame, 0, 0, width, height);
    return;
  }
  // The whole picture, scaled and moved so the view's part fills the canvas, which clips the rest. Never the
  // source-rectangle form: WebKit (Safari, every iOS browser) ignores the source rectangle for a VideoFrame and draws
  // the whole picture, so a zoom showed its level and Reset but never a zoomed picture.
  const scaleX = width / view.w, scaleY = height / view.h;
  context.drawImage(frame, -view.x * scaleX, -view.y * scaleY, scaleX, scaleY);
}

/**
 * The canvas as drawn now, copied onto `into` (reused while its size still matches) or onto a new canvas of its size:
 * what a grid tile keeps of its picture under its boxes, at the tile's own size rather than the decoded picture's.
 * Null where there is no canvas to copy onto.
 */
export function copyCanvas(from: CanvasContext, into?: CanvasContext): CanvasContext | null {
  const { width, height } = from.canvas;
  if (typeof OffscreenCanvas === 'undefined' || width <= 0 || height <= 0) return null;
  try {
    const context = into && into.canvas.width === width && into.canvas.height === height ? into
      : new OffscreenCanvas(width, height).getContext('2d', { alpha: false });
    if (!context) return null;
    context.drawImage(from.canvas, 0, 0);
    return context;
  } catch {
    return null;
  }
}

/** What `canvas` holds, no longer than `side` pixels either way, as a picture that can go to the page; null when it can't be made. */
export function reducedPicture(canvas: CanvasContext['canvas'], side: number): ImageBitmap | null {
  const scale = Math.min(1, side / Math.max(canvas.width, canvas.height));
  try {
    const small = new OffscreenCanvas(Math.max(1, Math.round(canvas.width * scale)), Math.max(1, Math.round(canvas.height * scale)));
    const context = small.getContext('2d', { alpha: false });
    if (!context) return null;
    context.drawImage(canvas, 0, 0, small.width, small.height);
    return small.transferToImageBitmap();
  } catch {
    return null;
  }
}

/**
 * Draws `held`, a canvas drawn through `from`, onto `context` as `to` has it: what it holds goes where it belongs in the
 * picture, at the new scale, and the rest is black.
 */
export function redrawHeld(context: CanvasContext, held: CanvasContext, from: PictureView | null, to: PictureView | null) {
  const { width, height } = context.canvas;
  if (sameView(from, to) && held.canvas.width === width && held.canvas.height === height) {
    context.drawImage(held.canvas, 0, 0);
    return;
  }
  const a = from ?? WHOLE, b = to ?? WHOLE;
  context.fillStyle = '#000';
  context.fillRect(0, 0, width, height);
  context.drawImage(held.canvas, (a.x - b.x) / b.w * width, (a.y - b.y) / b.h * height, a.w / b.w * width, a.h / b.h * height);
}
export const WHOLE: PictureView = { x: 0, y: 0, w: 1, h: 1 };

/** For tests: `held` drawn as `redrawHeld` does on a canvas of its own at `width` × `height`, with nothing over it. */
export function heldAlone(held: CanvasContext, from: PictureView | null, to: PictureView | null, width: number, height: number): CanvasContext | null {
  if (typeof OffscreenCanvas === 'undefined' || width <= 0 || height <= 0) return null;
  const context = new OffscreenCanvas(width, height).getContext('2d', { alpha: false });
  if (context) redrawHeld(context, held, from, to);
  return context;
}

/**
 * For tests: `frame` drawn through `view` on a canvas of its own at `width` × `height`, with nothing over it (the
 * picture under a canvas's boxes, for `probeBoxes`); null where there is no canvas to draw it on.
 */
export function pictureAlone(frame: VideoFrame, view: PictureView | null, width: number, height: number): CanvasContext | null {
  if (typeof OffscreenCanvas === 'undefined' || width <= 0 || height <= 0) return null;
  try {
    const context = new OffscreenCanvas(width, height).getContext('2d', { alpha: false });
    if (!context) return null;
    paint(context, frame, view);
    return context;
  } catch {
    return null;
  }
}
