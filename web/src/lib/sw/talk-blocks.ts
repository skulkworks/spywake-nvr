// A voice on its way to a camera, as docs/api.md (Talk) has it: whatever rate the microphone runs at becomes 16,000 samples a
// second, one channel, 16 bits, in blocks of 320. Plain arithmetic with no browser in it, for the audio worklet. The browser
// isn't asked to do it: Firefox connects no microphone to a context of another rate.

export const TALK_RATE = 16_000;
export const TALK_BLOCK = 320;
export const TALK_BLOCK_US = 20_000;

/** Samples on each side, at the slower of the two rates, that one is worked out from: a millisecond's delay. */
const HALF = 16;
/** Places between two samples: 44,100 to 16,000 needs 160 of them. */
const PHASES = 320;
/** What is kept of the band, so that nothing above it folds back into the voice. */
const BAND = 0.92;

/** `atUs`: when its first sample was taken, from the start of the microphone's own count. `loud`: from 0 to 1, for the meter. */
export type TalkBlock = { atUs: number; samples: Int16Array<ArrayBuffer>; loud: number };

/** For each place between two samples, what the samples around it add. */
function kernel(rate: number, half: number): Float32Array {
  const taps = half * 2, table = new Float32Array((PHASES + 1) * taps);
  const band = Math.min(1, TALK_RATE / rate) * BAND;
  for (let phase = 0; phase <= PHASES; phase++) {
    let sum = 0;
    for (let i = 0; i < taps; i++) {
      const x = i - (half - 1) - phase / PHASES;
      const window = Math.abs(x) >= half ? 0 : 0.5 + 0.5 * Math.cos((Math.PI * x) / half);
      const value = (x === 0 ? band : Math.sin(Math.PI * x * band) / (Math.PI * x)) * window;
      table[phase * taps + i] = value;
      sum += value;
    }
    for (let i = 0; i < taps; i++) table[phase * taps + i] /= sum;
  }
  return table;
}

/** From −50 dBFS, a quiet room, to −10, a loud voice. */
function loudness(samples: Int16Array): number {
  let sum = 0;
  for (const sample of samples) sum += sample * sample;
  const db = 10 * Math.log10(sum / samples.length / 32_768 ** 2 + 1e-10);
  return Math.min(1, Math.max(0, (db + 50) / 40));
}

export class TalkBlocks {
  private readonly half: number;
  private readonly kernel: Float32Array;
  private readonly step: number;
  /** The microphone's count at the start of this stretch, and at the next sample to come. */
  private began = -1;
  private due = -1;
  /** Samples kept, and where the first stands in the stretch. */
  private kept = new Float32Array(0);
  private keptAt = 0;
  /** Samples made in this stretch, and those of the block being filled. */
  private made = 0;
  private filled = 0;
  private block = new Int16Array(TALK_BLOCK);

  constructor(private readonly rate: number) {
    this.step = rate / TALK_RATE;
    this.half = Math.ceil(HALF * Math.max(1, this.step));
    this.kernel = kernel(rate, this.half);
  }

  /** `frame`: the microphone's count at the first of `samples`. A count that doesn't go on from the last begins a new stretch. */
  push(samples: Float32Array, frame: number): TalkBlock[] {
    if (frame !== this.due) {
      this.began = frame;
      this.made = this.filled = 0;
      this.keptAt = 1 - this.half;
      this.kept = new Float32Array(this.half - 1);
    }
    this.due = frame + samples.length;
    const all = new Float32Array(this.kept.length + samples.length);
    all.set(this.kept);
    all.set(samples, this.kept.length);
    const taps = this.half * 2, done: TalkBlock[] = [];
    let from = 0;
    for (;; this.made++) {
      const place = this.made * this.step, whole = Math.floor(place + 1e-9);
      from = whole - this.half + 1 - this.keptAt;
      if (from + taps > all.length) break;
      const row = Math.max(0, Math.round((place - whole) * PHASES)) * taps;
      let sum = 0;
      for (let i = 0; i < taps; i++) sum += all[from + i] * this.kernel[row + i];
      this.block[this.filled++] = Math.round(Math.min(1, Math.max(-1, sum)) * 32_767);
      if (this.filled < TALK_BLOCK) continue;
      const atUs = (this.began / this.rate) * 1e6 + ((this.made + 1 - TALK_BLOCK) * 1e6) / TALK_RATE;
      done.push({ atUs, samples: this.block, loud: loudness(this.block) });
      this.block = new Int16Array(TALK_BLOCK);
      this.filled = 0;
    }
    from = Math.min(from, all.length);
    this.kept = all.slice(from);
    this.keptAt += from;
    return done;
  }
}

/** One block as the socket takes it: the time, most significant byte first, then the samples, least significant byte first. */
export function talkMessage(atUs: number, samples: Int16Array): ArrayBuffer {
  const message = new ArrayBuffer(8 + samples.length * 2), view = new DataView(message);
  view.setBigInt64(0, BigInt(Math.round(atUs)));
  samples.forEach((sample, i) => view.setInt16(8 + i * 2, sample, true));
  return message;
}
