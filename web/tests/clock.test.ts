import { expect, it } from 'vitest';
import { ClockEstimate, clockSample } from '../src/lib/sw/clock';
import { codecString } from '../src/lib/sw/decoder';

it('subtracts server service time and rejects backwards or negative intervals', () => {
  expect(clockSample(0, 100, 105, 25)).toEqual({ rttUs: 20, offsetUs: 90 });
  expect(clockSample(0, 100, 125, 20)).toBeNull();
  expect(clockSample(1, 1, 0, 2)).toBeNull();
  expect(clockSample(1, 1, 2, 0)).toBeNull();
});

it('goes by the quickest round trip, at 10 ms a second once it has settled', () => {
  const clock = new ClockEstimate();
  expect(clock.read(0)).toBeNull();
  clock.add({ offsetUs: 100, rttUs: 20 }, 1_000);
  clock.add({ offsetUs: 80, rttUs: 10 }, 1_000);
  clock.add({ offsetUs: 95, rttUs: 15 }, 1_000);
  expect(clock.read(1_000)).toEqual({ offsetUs: 80, rttUs: 10, uncertaintyUs: 5 });
  clock.add({ offsetUs: 10_080, rttUs: 9 }, 3_000_000);
  expect(clock.read(3_500_000)?.offsetUs).toBe(5_080);
});

// Nine cameras of 4K over 140 ms: every probe of the first burst waited for the pictures before it (2026-12-29).
it('is not led astray by a busy line, and no picture comes from the future meanwhile', () => {
  const clock = new ClockEstimate();
  // The true offset is 0, and the answers are held up 560 ms on their way here.
  for (let n = 0; n < 5; n++) clock.add({ offsetUs: -280_000 - n, rttUs: 700_000 + 2 * n }, n * 200_000);
  expect(clock.read(1_000_000)?.offsetUs).toBe(-280_000);
  // A picture the server got 70 ms ago.
  clock.came(1_000_000 - 70_000, 1_000_000);
  expect(clock.read(1_000_000)?.offsetUs).toBe(-70_000);
  // The first quick answer is better, not a clock that was set: no jump, and right within 7 s.
  expect(clock.add({ offsetUs: 0, rttUs: 140_000 }, 3_500_000)).toBe(false);
  expect(clock.read(3_500_000)?.offsetUs).toBe(-70_000);
  expect(clock.read(4_500_000)?.offsetUs).toBe(-60_000);
  expect(clock.read(10_500_000)).toEqual({ offsetUs: 0, rttUs: 140_000, uncertaintyUs: 70_000 });
  // The line is busy again for a while: nothing better is known, and nothing changes.
  for (let n = 0; n < 20; n++) expect(clock.add({ offsetUs: -150_000, rttUs: 440_000 }, 11_000_000 + n * 2_500_000)).toBe(false);
  expect(clock.read(61_000_000)?.offsetUs).toBe(0);
});

it('derives codec identifiers from AVC and HEVC configuration records', () => {
  expect(codecString('avc', new Uint8Array([1, 100, 0, 31, 0, 0, 0]))).toBe('avc1.64001F');
  const hevc = new Uint8Array(23);
  hevc.set([1, 1, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 93]);
  expect(codecString('hevc', hevc)).toBe('hvc1.1.6.L93.B0');
});

it('keeps a constraint component in an HEVC string when all flags are zero', () => {
  const hvcC = new Uint8Array(23);
  hvcC.set([1, 1, 0x60]);
  hvcC[12] = 93;
  expect(codecString('hevc', hvcC)).toBe('hvc1.1.6.L93.0');
});
