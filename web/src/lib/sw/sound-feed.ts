// The media worker's half of a camera's sound: its blocks decoded, each with the time of its first sample, and sent on to
// the audio worklet (`sound-worklet.ts`). AAC and Opus go through the browser's own decoder; G.711 is a table.
import type { SoundFeedMessage } from './sound-worklet';
import type { SoundBlock, SoundEnd } from './wire';

/** Why no sound can be played though it comes: the browser has no decoder for it, or its decoder fails on every block. */
export type SoundFault = 'no-decoder' | 'decoder';

const ULAW = Float32Array.from({ length: 256 }, (_, code) => {
  const bits = ~code & 255;
  const size = (((bits & 15) << 3) + 132) << ((bits & 112) >> 4);
  return (bits & 128 ? 132 - size : size - 132) / 32768;
});
const ALAW = Float32Array.from({ length: 256 }, (_, code) => {
  const bits = code ^ 85;
  const step = (bits & 112) >> 4;
  const low = ((bits & 15) << 4) + 8;
  const size = step ? (low + 256) << (step - 1) : low;
  return (bits & 128 ? size : -size) / 32768;
});

/** G.711 samples, their channels mixed to one. */
export function expand(codec: 'ulaw' | 'alaw', data: Uint8Array, channels: number) {
  const table = codec === 'ulaw' ? ULAW : ALAW;
  const samples = new Float32Array(Math.floor(data.length / channels));
  for (let i = 0; i < samples.length; i++) {
    let sum = 0;
    for (let c = 0; c < channels; c++) sum += table[data[i * channels + c]];
    samples[i] = sum / channels;
  }
  return samples;
}

/** Failing on this many blocks in a row, the decoder is given up until the sound starts afresh. */
const FAILURES = 8;
/** A lag this much off the last one sent is sent again. */
const LAG_STEP_US = 1_000;

export class SoundFeed {
  private decoder: AudioDecoder | null = null;
  private format: Pick<SoundBlock, 'codec' | 'rate' | 'channels' | 'config'> | null = null;
  /**
   * The blocks in the decoder, by the time given to it. Browsers count a decoder's output on from the first time and
   * some ignore the later ones, so it is given the length of what went in before, which every one of them agrees on.
   */
  private pending: { at: number; ptsUs: number }[] = [];
  private fed = 0;
  private fresh = true;
  private failures = 0;
  private lagUs: number | null | undefined;
  /** Blocks that wait while the decoder gives out what came before a fresh start: closed at once, it would swallow that. */
  private waiting: SoundBlock[] | null = null;

  /** `baseUs`: the moment every time sent on counts from. */
  constructor(private readonly port: Pick<MessagePort, 'postMessage' | 'close'>, private readonly baseUs: number,
    private readonly fault: (fault: SoundFault) => void) {}

  /** The server time of the picture shown now less the time now (`monotonicUs`); null while a recording (`recorded`) stands still. */
  lag(us: number | null, recorded = false) {
    const last = this.lagUs;
    if (us === last || (us !== null && last != null && Math.abs(us - last) < LAG_STEP_US)) return;
    this.lagUs = us;
    this.send({ type: 'lag', lagUs: us, recorded });
  }

  receive(record: SoundBlock | SoundEnd) {
    if (record.end) return;
    if (this.waiting) { this.waiting.push(record); return; }
    if (record.reset) {
      if (this.decoder) { this.finish(this.decoder, record); return; }
      this.drop();
      this.format = record;
      this.fresh = true;
      this.failures = 0;
    }
    if (!this.format || this.failures >= FAILURES) return;
    if (record.codec === 'ulaw' || record.codec === 'alaw') {
      this.play(record.ptsUs, record.rate, expand(record.codec, record.data, record.channels));
      return;
    }
    this.decoder ??= this.open(this.format);
    if (!this.decoder) return;
    const at = Math.round((this.fed * 1e6) / record.rate);
    this.fed += Math.round((record.durationUs * record.rate) / 1e6);
    this.pending.push({ at, ptsUs: record.ptsUs });
    try {
      this.decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: at, duration: record.durationUs, data: record.data }));
    } catch {
      this.failed();
    }
  }

  /** The decoder gives out what it still has, then `next` starts afresh, and what came meanwhile follows it. */
  private finish(decoder: AudioDecoder, next: SoundBlock) {
    const waiting = this.waiting = [next];
    const go = () => {
      if (this.waiting !== waiting) return;
      this.waiting = null;
      this.drop();
      for (const record of waiting) this.receive(record);
    };
    void Promise.resolve().then(() => decoder.flush()).then(go, go);
  }

  /** A jump: nothing that came before is heard any more, and what comes next starts afresh. */
  clear() {
    this.end();
    this.send({ type: 'clear' });
  }

  /** Nothing more comes from the lane it listened to: what was sent plays out, and what comes next starts afresh. */
  end() {
    this.waiting = null;
    this.drop();
    this.format = null;
    this.fresh = true;
  }

  close() {
    this.clear();
    this.port.close();
  }

  private open({ codec, rate, channels, config }: NonNullable<SoundFeed['format']>) {
    if (typeof AudioDecoder === 'undefined') {
      this.failures = FAILURES;
      this.fault('no-decoder');
      return null;
    }
    const decoder = new AudioDecoder({
      output: (audio) => {
        if (this.decoder === decoder) this.decoded(audio);
        audio.close();
      },
      error: () => { if (this.decoder === decoder) this.failed(); },
    });
    try {
      decoder.configure({ codec: codec === 'aac' ? 'mp4a.40.2' : 'opus', sampleRate: rate, numberOfChannels: channels,
        ...(codec === 'aac' && { description: config }) });
      return decoder;
    } catch {
      this.failures = FAILURES;
      this.fault('no-decoder');
      return null;
    }
  }

  private decoded(audio: AudioData) {
    this.failures = 0;
    // The block it came from: the last one given in at or before its time.
    while (this.pending.length > 1 && this.pending[1].at <= audio.timestamp + 1_000) this.pending.shift();
    const block = this.pending[0];
    if (!block) return;
    const samples = new Float32Array(audio.numberOfFrames);
    const channel = audio.numberOfChannels > 1 ? new Float32Array(audio.numberOfFrames) : samples;
    for (let planeIndex = 0; planeIndex < audio.numberOfChannels; planeIndex++) {
      audio.copyTo(channel, { planeIndex, format: 'f32-planar' });
      if (channel !== samples) for (let i = 0; i < samples.length; i++) samples[i] += channel[i] / audio.numberOfChannels;
    }
    this.play(block.ptsUs + audio.timestamp - block.at, audio.sampleRate, samples);
  }

  private failed() {
    const { format } = this;
    this.drop();
    this.format = format;
    if (++this.failures === FAILURES) this.fault('decoder');
  }

  private drop() {
    if (this.decoder && this.decoder.state !== 'closed') this.decoder.close();
    this.decoder = null;
    this.pending = [];
    this.fed = 0;
  }

  private play(ptsUs: number, rate: number, samples: Float32Array<ArrayBuffer>) {
    this.send({ type: 'pcm', pcm: { startUs: ptsUs - this.baseUs, rate, samples, follows: !this.fresh } }, [samples.buffer]);
    this.fresh = false;
  }

  private send(message: SoundFeedMessage, transfers: Transferable[] = []) { this.port.postMessage(message, transfers); }
}
