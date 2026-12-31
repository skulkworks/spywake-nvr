// A voice on its way to a camera: 16,000 samples a second in blocks of 320, whatever the microphone runs at.
import { describe, expect, it } from 'vitest';
import { TALK_BLOCK, TalkBlocks, talkMessage, type TalkBlock } from '../src/lib/sw/talk-blocks';

/** A second of a note as a worklet gives it, 128 samples at a time. */
function heard(rate: number, note: number, blocks = new TalkBlocks(rate), from = 0): TalkBlock[] {
  const made: TalkBlock[] = [];
  for (let frame = from; frame < from + rate; frame += 128) {
    made.push(...blocks.push(Float32Array.from({ length: 128 }, (_, i) => 0.5 * Math.sin((2 * Math.PI * note * (frame - from + i)) / rate)), frame));
  }
  return made;
}
/** The size of a note in the blocks, but the first, where the filter starts. */
function size(made: TalkBlock[], note: number) {
  const samples = made.slice(1).flatMap(({ samples }) => [...samples]);
  const part = (wave: (x: number) => number) => samples.reduce((sum, sample, i) => sum + sample * wave((2 * Math.PI * note * i) / 16_000), 0);
  return (2 * Math.hypot(part(Math.sin), part(Math.cos))) / samples.length / 32_767;
}

describe('the blocks of a talk', () => {
  it.each([8_000, 16_000, 24_000, 44_100, 48_000, 96_000])('from %i a second: whole blocks, 20 ms apart, the voice as it was', (rate) => {
    const made = heard(rate, 1_000);
    expect(made.length).toBeGreaterThanOrEqual(49);
    made.forEach(({ atUs, samples }, i) => {
      expect(samples).toHaveLength(TALK_BLOCK);
      expect(atUs).toBeCloseTo(i * 20_000, 3);
    });
    expect(size(made, 1_000)).toBeCloseTo(0.5, 2);
    expect(made[5].loud).toBeGreaterThan(0.9);
  });

  it('lets nothing above the voice’s band fold back into it', () => {
    // 11 kHz at 48,000 would come out at 5 kHz.
    expect(size(heard(48_000, 11_000), 5_000)).toBeLessThan(0.003);
  });

  it('jumps in time only where the microphone left something out', () => {
    const blocks = new TalkBlocks(48_000);
    heard(48_000, 1_000, blocks);
    const [next] = heard(48_000, 1_000, blocks, 96_000);
    expect(next.atUs).toBeCloseTo(2_000_000, 3);
  });

  it('is written as docs/api.md has it: the time most significant byte first, the samples least', () => {
    const samples = new Int16Array(320);
    samples.set([18, 15, -8]);
    const bytes = new Uint8Array(talkMessage(5_000_000_000, samples));
    expect(bytes).toHaveLength(648);
    expect([...bytes.slice(0, 14)]).toEqual([0, 0, 0, 1, 0x2a, 0x05, 0xf2, 0, 0x12, 0, 0x0f, 0, 0xf8, 0xff]);
  });
});
