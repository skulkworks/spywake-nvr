// Lays a camera's sound out in time, sample by sample, for the audio worklet. Plain arithmetic
// with no browser in it, so every rule is tested alone. The apps have the same rules (`SoundPlayer.swift`).
//
// - Each block says when its first sample was heard on the server's clock; the page says which server time is due at the
//   speaker. The player reads on through the blocks and keeps the two together by playing a hair faster or slower (at
//   most 0.5%), because the speaker's clock, the camera's and the server's all run a little apart.
// - Further off than `JUMP_US` it moves there at once, quietly: out and in again over 10 ms.
// - Blocks that follow one another play as one, however their times wobble. Between two that don't (a gap, another
//   stream, a fresh start) the old one is left and the new one taken up over the same 10 ms.
// - With nothing to play it is silent, and takes up again where the sound does.
// - A recording's clock may stand still (paused, sought, another speed): it goes quiet over the same 10 ms and keeps what it has.

/** How far the sound may be off before it moves at once. */
export const JUMP_US = 60_000;
/** The most it plays faster or slower: half a percent, which nobody hears. */
export const RATE_LIMIT = 0.005;
/** How long an error takes to be played away, at rates below the limit. */
const SETTLE_US = 2_000_000;
/** In and out: 10 ms. */
export const FADE_S = 0.01;
/** The most that is kept: what comes on top pushes the oldest out. */
export const KEPT_US = 5_000_000;
/** A block this far from where the one before it ended does not follow it. */
const APART_US = 80_000;
/** What a block's own time counts beside those before it. Some cameras stamp each block a few milliseconds early and make up for
 * it with one step of 56 ms a second. That is no gap: only the average of their times says when they were heard. */
const TIME_SHARE = 0.05;

/** One decoded block. `startUs` counts from any time the page chose; `follows`: it goes on from the block before. */
export type SoundPcm = { startUs: number; rate: number; samples: Float32Array; follows: boolean };

/** Samples on each side of a place that its value is worked out from. */
const HALF = 8;
const PHASES = 64;
/** A windowed sinc: what a place between two samples takes from the 16 around it, in steps of 1/64. */
const KERNEL = (() => {
  const table = new Float32Array((PHASES + 1) * HALF * 2);
  for (let phase = 0; phase <= PHASES; phase++) {
    let sum = 0;
    for (let i = 0; i < HALF * 2; i++) {
      const x = i - (HALF - 1) - phase / PHASES;
      const window = 0.5 + 0.5 * Math.cos((Math.PI * x) / HALF);
      const value = Math.abs(x) >= HALF ? 0 : (x === 0 ? 1 : Math.sin(Math.PI * x) / (Math.PI * x)) * window;
      table[phase * HALF * 2 + i] = value;
      sum += value;
    }
    for (let i = 0; i < HALF * 2; i++) table[phase * HALF * 2 + i] /= sum;
  }
  return table;
})();

/** Blocks that follow one another, as one stretch of samples. */
class Stretch {
  private readonly blocks: { startUs: number; at: number; samples: Float32Array }[] = [];
  private length = 0;
  private pushed = 0;

  constructor(readonly rate: number) {}

  /** Samples pushed so far, and the first still kept. */
  get end() { return this.length; }
  get first() { return this.blocks[0]?.at ?? this.length; }
  get startUs() { return this.blocks[0]?.startUs ?? Infinity; }
  get endUs() {
    const last = this.blocks.at(-1);
    return last ? last.startUs + (last.samples.length * 1e6) / this.rate : -Infinity;
  }

  push(ownUs: number, samples: Float32Array) {
    const endUs = this.endUs;
    const startUs = this.pushed ? endUs + (ownUs - endUs) * Math.max(TIME_SHARE, 1 / (this.pushed + 1)) : ownUs;
    this.pushed++;
    this.blocks.push({ startUs, at: this.length, samples });
    this.length += samples.length;
    while (this.blocks.length > 1 && this.endUs - this.blocks[1].startUs > KEPT_US) this.blocks.shift();
  }

  /** Let go of what lies before sample `at` (but what its neighbours still need). */
  drop(at: number) {
    while (this.blocks.length > 1 && this.blocks[1].at + HALF <= at) this.blocks.shift();
  }

  private block(at: number) {
    let index = 0;
    while (index + 1 < this.blocks.length && this.blocks[index + 1].at <= at) index++;
    return this.blocks[index];
  }

  /** Server time of a place among the samples, and the place of a server time. */
  timeOf(at: number) {
    const block = this.block(at);
    return block ? block.startUs + ((at - block.at) * 1e6) / this.rate : -Infinity;
  }
  placeOf(us: number) {
    let index = 0;
    while (index + 1 < this.blocks.length && this.blocks[index + 1].startUs <= us) index++;
    const block = this.blocks[index];
    return block ? Math.max(block.at, block.at + ((us - block.startUs) * this.rate) / 1e6) : this.length;
  }

  private sample(at: number) {
    if (at < this.first || at >= this.length) return 0;
    const block = this.block(at);
    return block.samples[at - block.at];
  }
  value(at: number) {
    const whole = Math.floor(at);
    const row = Math.round((at - whole) * PHASES) * HALF * 2;
    let sum = 0;
    for (let i = 0; i < HALF * 2; i++) sum += KERNEL[row + i] * this.sample(whole - (HALF - 1) + i);
    return sum;
  }
}

export class SoundPlayer {
  private readonly stretches: Stretch[] = [];
  /** The stretch being played and the place in it, or null in silence. */
  private playing: { stretch: Stretch; at: number } | null = null;
  /** What is played is no longer wanted (`clear`): it only fades out. */
  private leaving = false;
  /** How loud it is now, on its way to `on ? 1 : 0`. */
  private gain = 0;
  /** Times it moved at once, and samples of silence since the sound began. */
  jumps = 0;
  silent = 0;
  /** How far the sound is off its time, µs: positive when it is late. */
  offUs = 0;

  constructor(private readonly outRate: number) {}

  push({ startUs, rate, samples, follows }: SoundPcm) {
    if (!samples.length) return;
    let last = this.stretches.at(-1);
    if (!last || !follows || last.rate !== rate || Math.abs(startUs - last.endUs) > APART_US) {
      last = new Stretch(rate);
      this.stretches.push(last);
    }
    last.push(startUs, samples);
  }

  /** Let go of everything. What sounds now fades out; what is pushed from here on comes after it. */
  clear() {
    this.stretches.length = 0;
    this.leaving = this.playing !== null;
  }

  /** Something is heard, if only its end. */
  get sounding() { return this.playing !== null; }

  /** The newest stretch that has begun at `us` and has something left to play. */
  private due(us: number) {
    for (let i = this.stretches.length - 1; i >= 0; i--) {
      const stretch = this.stretches[i];
      if (stretch.startUs <= us && stretch.endUs > us) return stretch;
    }
    return null;
  }

  /** Fill `out`, whose first sample is heard when the server time `dueUs` is due; null while none is. */
  render(out: Float32Array, dueUs: number | null) {
    const step = 1e6 / this.outRate;
    const fade = 1 / (FADE_S * this.outRate);
    // Where it should be is looked at once for each short run; within one the pace is steady.
    const due = dueUs === null ? null : this.due(dueUs);
    let far = false;
    let leave = false;
    let pace = 0;
    if (this.playing) {
      const { stretch, at } = this.playing;
      const over = dueUs === null || this.leaving;
      this.offUs = over ? 0 : dueUs - stretch.timeOf(at);
      far = Math.abs(this.offUs) > JUMP_US;
      leave = over || far || (due !== null && due !== stretch);
      const rate = 1 + Math.max(-RATE_LIMIT, Math.min(RATE_LIMIT, this.offUs / SETTLE_US));
      pace = (stretch.rate / this.outRate) * rate;
    }
    for (let i = 0; i < out.length; i++) {
      if (this.playing && (this.playing.at >= this.playing.stretch.end || (leave && this.gain <= 0))) {
        if (leave && far) this.jumps++;
        this.playing = null;
        this.gain = 0;
        leave = this.leaving = false;
      }
      if (!this.playing && due && dueUs !== null) {
        const at = due.placeOf(dueUs + i * step);
        if (at < due.end) {
          this.playing = { stretch: due, at };
          this.offUs = 0;
          pace = due.rate / this.outRate;
        }
      }
      if (!this.playing) { out[i] = 0; this.silent++; continue; }
      const { stretch } = this.playing;
      // Out before the end as well, so that running dry is no click.
      const left = (stretch.end - this.playing.at) / stretch.rate;
      const going = leave || left < FADE_S;
      this.gain = Math.max(0, Math.min(1, this.gain + (going ? -fade : fade)));
      out[i] = stretch.value(this.playing.at) * this.gain;
      this.playing.at += pace;
    }
    if (dueUs !== null) this.tidy(dueUs);
  }

  private tidy(dueUs: number) {
    const { playing } = this;
    playing?.stretch.drop(Math.floor(playing.at) - HALF);
    while (this.stretches.length && this.stretches[0] !== playing?.stretch && (this.stretches[0].endUs <= dueUs || this.stretches.length > 8)) this.stretches.shift();
  }
}

/** How early a block has to be at the player before its first sample is due. */
const MARGIN_US = 25_000;
/** Blocks looked at for how late they come: some 8 s of a camera's usual ones. */
const LOOKED_AT = 128;
/** One in this many may come too late: a single hiccup in the line doesn't move the sound. */
const LATE_SHARE = 0.03;
/** The most the sound may be behind the picture, however late its blocks are. */
export const BEHIND_US = 1_000_000;
/** What a block's time may be off by while its lag is worked out: a smaller change is left alone. */
const STEADY_US = 8_000;

/**
 * Which server time is due now. The sound goes with the picture, whose pace is never changed for it. Only where the
 * blocks come too late for that, as with a line, a decoder or headphones that take longer, is it behind by what they need.
 * Times here count from one moment the page chose; `lag`: server time less the time at the ear, so a smaller lag is later.
 */
export class SoundTiming {
  private readonly room: number[] = [];
  private need = Infinity;
  /** What the picture on screen is at, or null before the media worker has said, and while a recording stands still. */
  picture: number | null = null;
  /**
   * A recording: its blocks come ahead of their pictures, so the sound keeps to the picture exactly, and a block that came
   * too late is left out rather than played behind it.
   */
  recorded = false;

  /** A block whose first sample is of `startUs` came, when what is rendered next is heard at `heardUs`. */
  arrived(startUs: number, heardUs: number) {
    this.room.push(startUs - heardUs - MARGIN_US);
    if (this.room.length > LOOKED_AT) this.room.shift();
    const need = [...this.room].sort((a, b) => a - b)[Math.floor(this.room.length * LATE_SHARE)];
    if (Math.abs(need - this.need) > STEADY_US) this.need = need;
  }

  /** The blocks to come are another stream's, or come another way. */
  restart() { this.room.length = 0; this.need = Infinity; }

  lag(): number | null {
    if (this.picture === null || this.recorded) return this.picture;
    return Math.max(this.picture - BEHIND_US, Math.min(this.picture, this.need));
  }
}
