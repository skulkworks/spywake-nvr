import { describe, expect, it } from 'vitest';
import { FADE_S, SoundPlayer } from '../src/lib/sw/sound-player';

const OUT = 48_000;
const RUN = 128;
/** A steady tone as a camera hears it: the value at a server time. */
const tone = (us: number) => 0.5 * Math.sin((2 * Math.PI * 440 * us) / 1e6);
const block = (startUs: number, rate = 16_000, length = 1024) =>
  Float32Array.from({ length }, (_, i) => tone(startUs + (i * 1e6) / rate));

/** Play `seconds`, the speaker's clock running `ppm` off, `feed` being called before each run with the time due. */
function play(player: SoundPlayer, seconds: number, dueAt: (us: number) => number, feed: (us: number) => void, begin = 0) {
  const out: { us: number; value: number }[] = [];
  const buffer = new Float32Array(RUN);
  for (let frame = 0; frame < seconds * OUT; frame += RUN) {
    const us = begin + (frame * 1e6) / OUT;
    feed(us);
    player.render(buffer, dueAt(us));
    buffer.forEach((value, i) => out.push({ us: dueAt(us) + (i * 1e6) / OUT, value }));
  }
  return out;
}
/** The largest step from one sample to the next: a 440 Hz tone at half volume makes none over 0.03. */
const step = (out: { value: number }[]) => out.reduce((most, { value }, i) => Math.max(most, i ? Math.abs(value - out[i - 1].value) : 0), 0);

/** Blocks of 64 ms, each pushed 200 ms before it is due, their times off by `wobble`. */
function camera(player: SoundPlayer, wobble: (n: number) => number = () => 0, skip: (n: number) => boolean = () => false) {
  let n = 0;
  let missed = true;
  return (us: number) => {
    while (n * 64_000 < us + 200_000) {
      if (skip(n)) missed = true;
      else {
        player.push({ startUs: n * 64_000 + wobble(n), rate: 16_000, samples: block(n * 64_000), follows: !missed });
        missed = false;
      }
      n++;
    }
  };
}

describe('the sound of a camera laid out in time', () => {
  it('plays each sample when it is due, whole and without a step between blocks', () => {
    const player = new SoundPlayer(OUT);
    const out = play(player, 2, (us) => us, camera(player));
    const settled = out.filter(({ us }) => us > 50_000);
    for (const { us, value } of settled) expect(Math.abs(value - tone(us))).toBeLessThan(0.002);
    expect(step(out)).toBeLessThan(0.031);
    expect(player.jumps).toBe(0);
  });

  it('plays blocks that follow one another as one, though their times wobble by a millisecond', () => {
    const player = new SoundPlayer(OUT);
    const out = play(player, 3, (us) => us, camera(player, (n) => (n % 2 ? 1_200 : -1_200)));
    expect(step(out)).toBeLessThan(0.031);
    expect(player.jumps).toBe(0);
  });

  it('follows a speaker clock 0.13% off, as one was measured, for a minute without a jump', () => {
    const player = new SoundPlayer(OUT);
    const feed = camera(player);
    const pace = 1.0013;
    play(player, 60, (us) => us * pace, (us) => feed(us * pace));
    expect(player.jumps).toBe(0);
    // 0.13% of the two seconds an error takes to be played away.
    expect(Math.abs(player.offUs)).toBeLessThan(3_000);
  });

  it('moves once when the time due moves far, and fades around it', () => {
    const player = new SoundPlayer(OUT);
    const out = play(player, 3, (us) => (us < 1_500_000 ? us : us - 150_000), camera(player));
    expect(player.jumps).toBe(1);
    expect(step(out)).toBeLessThan(0.031);
    const last = out.at(-1)!;
    expect(Math.abs(last.value - tone(last.us))).toBeLessThan(0.002);
  });

  it('is silent in a gap and goes on after it at the right time, without a click', () => {
    const player = new SoundPlayer(OUT);
    const out = play(player, 3, (us) => us, camera(player, undefined, (n) => n >= 10 && n < 20));
    const inGap = out.filter(({ us }) => us > 641_000 && us < 1_279_000);
    expect(inGap.every(({ value }) => value === 0)).toBe(true);
    const after = out.filter(({ us }) => us > 1_280_000 + FADE_S * 1e6 + 1_000);
    for (const { us, value } of after) expect(Math.abs(value - tone(us))).toBeLessThan(0.002);
    expect(step(out)).toBeLessThan(0.035);
  });

  it('goes over to another stream within a fade, with no silence worth hearing', () => {
    const player = new SoundPlayer(OUT);
    const first = camera(player, undefined, (n) => n >= 20);
    // The full stream's sound at another rate, from a little before the small one's ends.
    let pushed = false;
    const out = play(player, 3, (us) => us, (us) => {
      first(us);
      if (us > 1_000_000 && !pushed) {
        pushed = true;
        player.push({ startUs: 1_216_000, rate: 8_000, samples: block(1_216_000, 8_000, 8_000), follows: false });
      }
    });
    const quiet = out.filter(({ us, value }) => us > 100_000 && us < 2_200_000 && value === 0).length;
    expect((quiet / OUT) * 1000).toBeLessThan(5);
    expect(step(out)).toBeLessThan(0.04);
  });

  it('keeps no more than it needs, and nothing once cleared', () => {
    const player = new SoundPlayer(OUT);
    for (let n = 0; n < 1000; n++) player.push({ startUs: n * 64_000, rate: 16_000, samples: block(0), follows: n > 0 });
    const buffer = new Float32Array(RUN);
    player.render(buffer, 0);
    expect(buffer.every((value) => value === 0)).toBe(true);
    player.render(buffer, 63_000_000);
    player.render(buffer, 63_010_000);
    expect(buffer.some((value) => value !== 0)).toBe(true);
    player.clear();
    player.render(buffer, 63_020_000);
    expect(buffer.every((value) => value === 0)).toBe(true);
  });
});
