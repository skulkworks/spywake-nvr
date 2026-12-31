import { expect, it } from 'vitest';
import { inspectAvcSps, prepareAvcDescription, rewriteAvcSample, rewriteAvcSps } from '../src/lib/sw/avc-sps';

const u = (value: number, width: number) => value.toString(2).padStart(width, '0');
const ue = (value: number) => {
  const digits = (value + 1).toString(2);
  return '0'.repeat(digits.length - 1) + digits;
};
const restriction = '11' + [2, 1, 16, 16, 0, 1].map(ue).join('');
const annex = (payload: string) => {
  const bytes = [0x67];
  let consecutiveZeroes = 0;
  const bits = payload + '1';
  for (let i = 0; i < bits.length; i += 8) {
    const byte = parseInt(bits.slice(i, i + 8).padEnd(8, '0'), 2);
    if (consecutiveZeroes === 2 && byte < 4) { bytes.push(3); consecutiveZeroes = 0; }
    bytes.push(byte);
    consecutiveZeroes = byte === 0 ? consecutiveZeroes + 1 : 0;
  }
  return Uint8Array.from(bytes);
};

const camera = (sub: boolean, high = '', highProfile = false) =>
  u(highProfile ? 100 : 77, 8) + '00000000' + u(sub ? 30 : 51, 8) + ue(0) + high +
  [0, 0, 0, 1].map(ue).join('') + '0' + ue(sub ? 39 : 239) + ue(sub ? 22 : 134) +
  '11' + (sub ? '1' + [0, 0, 0, 4].map(ue).join('') : '0');

const hrd = ue(0) + '00000000' + ue(0) + ue(0) + '1' + '0'.repeat(20);
const timingVui = '00001' + u(1, 32) + u(40, 32) + '1' + '1' + hrd + '001';
const high = ue(1) + ue(0) + ue(0) + '0';

it.each([
  ['main with timing and HRD', camera(false), timingVui],
  ['sub with cropping', camera(true), '00000000'],
  ['main without VUI', camera(false), null],
  ['High without a scaling list', camera(false, high + '0', true), null],
  ['High with a 4×4 scaling list', camera(false, high + '11' + ue(0).repeat(16) + '0000000', true), timingVui],
] as const)('adds only the restriction for %s', (_name, prefix, vui) => {
  const before = annex(prefix + (vui === null ? '0' : '1' + vui + '0'));
  const expected = annex(prefix + '1' + (vui ?? '00000000') + restriction);
  const after = rewriteAvcSps(before);
  expect(after).toEqual(expected);
  expect(rewriteAvcSps(after)).toBe(after);
  // Timing and HRD exercise emulation-prevention bytes in the input and output.
  if (vui === timingVui) {
    expect(Buffer.from(before).includes(Buffer.from([0, 0, 3]))).toBe(true);
    expect(Buffer.from(after).includes(Buffer.from([0, 0, 3]))).toBe(true);
  }
});

it.each([
  '01640033ffe1000b27640033ac56803c0043e401000428ee3cb0fdf8f800',
  '0164001effe1000b2764001eac56240a02ff9501000428ee3cb0fdf8f800',
])('rewrites fixture SPS in avcC and in every in-band occurrence', (hex) => {
  const config = Uint8Array.from(Buffer.from(hex, 'hex'));
  const rewritten = prepareAvcDescription(config).description;
  const sps = config.subarray(8, 19);
  const next = rewriteAvcSps(sps);
  expect(next).not.toEqual(sps);
  expect(rewritten.subarray(8, 8 + next.length)).toEqual(next);
  expect(rewritten.subarray(8 + next.length)).toEqual(config.subarray(19));
  expect(prepareAvcDescription(rewritten).description).toBe(rewritten);
  const sample = Uint8Array.from([0, 0, 0, 11, ...sps, 0, 0, 0, 1, 0x65, 0, 0, 0, 11, ...sps]);
  expect(rewriteAvcSample(sample, 4)).toEqual(Uint8Array.from([
    0, 0, 0, next.length, ...next, 0, 0, 0, 1, 0x65, 0, 0, 0, next.length, ...next,
  ]));
  expect(rewriteAvcSample(sample.subarray(0, -1), 4)).toEqual(sample.subarray(0, -1));
});

it('leaves truncated headers and invalid escaping byte-identical', () => {
  const input = annex(camera(false) + '1' + timingVui + '0');
  for (let length = 0; length < input.length; length++) {
    const truncated = input.subarray(0, length);
    expect(rewriteAvcSps(truncated)).toBe(truncated);
  }
  const malformed = new Uint8Array([...input, 0, 0, 3, 4]);
  expect(rewriteAvcSps(malformed)).toBe(malformed);
});

const ownerHeaders = [
  { sps: '674d0033e900780087d0800001f480004e3402', level: 51 },
  { sps: '674d001ee901407b42000007d2000138d008', level: 30 },
];
const pps = Uint8Array.from(Buffer.from('68ea8f20', 'hex'));
const nalLength = (data: Uint8Array) => [data.length >> 8, data.length & 255, ...data];
const prefixBits = (bytes: Uint8Array, end: number) =>
  [...bytes].map((byte) => u(byte, 8)).join('').slice(0, end);

it.each(ownerHeaders)('preserves every pre-restriction bit of the Main level $level camera SPS', ({ sps, level }) => {
  const input = Uint8Array.from(Buffer.from(sps, 'hex'));
  const before = inspectAvcSps(input);
  const output = rewriteAvcSps(input);
  const after = inspectAvcSps(output);
  expect(before).toMatchObject({ profile: 77, level, constraints: 0, order: 0, references: 1, vui: 1, restricted: 0 });
  expect(after).toMatchObject({ profile: 77, level, constraints: 0, order: 0, references: 1, vui: 1, restricted: 1 });
  expect(after.restrictionOffset).toBe(before.restrictionOffset);
  expect(prefixBits(after.rbsp, after.restrictionOffset)).toBe(prefixBits(before.rbsp, before.restrictionOffset));
  expect(after.restriction).toEqual({
    motionVectorsAcrossBoundaries: true, maxBytesPerPictureDenom: 2, maxBitsPerMbDenom: 1,
    maxMvLengthHorizontal: 16, maxMvLengthVertical: 16, maxNumReorderFrames: 0, maxDecFrameBuffering: 1,
  });
  const header = [1, 77, 0, level, 255, 0xe1];
  expect(prepareAvcDescription(Uint8Array.from([...header, ...nalLength(input), 1, ...nalLength(pps)])).description)
    .toEqual(Uint8Array.from([...header, ...nalLength(output), 1, ...nalLength(pps)]));
});

it('rewrites each SPS length in a multi-SPS record and preserves its PPS', () => {
  const sets = ownerHeaders.map(({ sps }) => Uint8Array.from(Buffer.from(sps, 'hex')));
  const header = [1, 77, 0, 51, 255, 0xe2];
  const tail = [1, ...nalLength(pps)];
  const input = Uint8Array.from([...header, ...sets.flatMap(nalLength), ...tail]);
  expect(prepareAvcDescription(input).description).toEqual(Uint8Array.from([
    ...header, ...sets.map(rewriteAvcSps).flatMap(nalLength), ...tail,
  ]));
});

const complexVui = '1' + u(255, 8) + u(16, 16) + u(9, 16) + '0' +
  '1' + u(5, 3) + '11' + u(1, 8) + u(1, 8) + u(1, 8) +
  '1' + ue(2) + ue(3) + '0' + '01' + hrd + '01';
const baseMain = u(77, 8) + u(0, 8) + u(51, 8) + ue(0) + ue(0);
const orderOne = ue(1) + '0' + ue(2) + ue(1) + ue(2) + ue(0) + ue(4);
const dimensions = '0' + ue(39) + ue(14);

it.each([0, 4])('keeps POC type 1, interlace and extended VUI at %i decoded references', (references) => {
  const header = baseMain + orderOne + ue(references) + dimensions + '0100';
  const before = annex(header + '1' + complexVui + '0');
  const expected = annex(header + '1' + complexVui + '11' + [2, 1, 16, 16, 0, Math.max(1, references)].map(ue).join(''));
  const after = rewriteAvcSps(before);
  expect(after).toEqual(expected);
  expect(inspectAvcSps(after)).toMatchObject({ order: 1, references, restriction: { maxNumReorderFrames: 0, maxDecFrameBuffering: Math.max(1, references) } });
});

it('keeps POC type 2 and 8×8 scaling lists with a negative delta early stop', () => {
  const first8x8 = '1' + ue(16); // delta_scale = -8, so no further deltas follow.
  const second8x8 = '1' + ue(0).repeat(64);
  const prefix = u(100, 8) + u(0, 8) + u(51, 8) + ue(0) + high + '1' + '000000' +
    first8x8 + second8x8 + ue(0) + ue(2) + ue(1) + dimensions + '110';
  const input = annex(prefix + '0');
  const after = rewriteAvcSps(input);
  expect(after).toEqual(annex(prefix + '1' + '00000000' + restriction));
  expect(inspectAvcSps(after)).toMatchObject({ order: 2, restriction: { maxNumReorderFrames: 0 } });
});
