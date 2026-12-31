import { expect, it } from 'vitest';
import { inspectHevcVps, rewriteHevcDescription, rewriteHevcSample, rewriteHevcVps } from '../src/lib/sw/hevc-vps';

// Every parameter set here is built bit by bit from the syntax in H.265 7.3.2.1, 7.3.3 and E.2.2.
const u = (value: number, width: number) => value.toString(2).padStart(width, '0');
const ue = (value: number) => {
  const digits = (value + 1).toString(2);
  return '0'.repeat(digits.length - 1) + digits;
};
// NAL header for type 32 followed by the escaped RBSP, which ends with rbsp_stop_one_bit and zero alignment.
const nal = (payload: string, trailing = '1') => {
  const bytes = [0x40, 0x01];
  let zeroes = 0;
  const bits = payload + trailing;
  for (let i = 0; i < bits.length; i += 8) {
    const byte = parseInt(bits.slice(i, i + 8).padEnd(8, '0'), 2);
    if (zeroes === 2 && byte < 4) { bytes.push(3); zeroes = 0; }
    bytes.push(byte);
    zeroes = byte === 0 ? zeroes + 1 : 0;
  }
  return Uint8Array.from(bytes);
};

// Main profile, level 5.0: profile_space, tier, idc, compatibility, four source flags, 43 + 1 reserved bits, level.
const general = '00000001' + '01100000' + '0'.repeat(24) + '0000' + '0'.repeat(44) + u(150, 8);
const profileTierLevel = (subLayers: number) => {
  let bits = general;
  const present = Array.from({ length: subLayers }, (_, i) => [i % 2, 1]);
  for (const [profile, level] of present) bits += `${profile}${level}`;
  if (subLayers > 0) for (let i = subLayers; i < 8; i++) bits += '00';
  for (const [profile, level] of present) bits += (profile ? '00000001' + '0'.repeat(80) : '') + (level ? u(120, 8) : '');
  return bits;
};
const subLayerHrd = (count: number, subPicture: boolean) =>
  Array.from({ length: count }, () => ue(5000) + ue(9000) + (subPicture ? ue(10) + ue(20) : '') + '1').join('');
const hrd = (subLayers: number, nalHrd: boolean, vclHrd: boolean, subPicture: boolean, commonPresent: boolean) => {
  let bits = '';
  if (commonPresent) {
    bits += `${+nalHrd}${+vclHrd}`;
    if (nalHrd || vclHrd) bits += `${+subPicture}` + (subPicture ? u(23, 8) + u(4, 5) + '1' + u(4, 5) : '') + u(3, 4) + u(5, 4) + (subPicture ? u(2, 4) : '') + u(23, 5) + u(23, 5) + u(23, 5);
  }
  for (let i = 0; i <= subLayers; i++) {
    // Alternate fixed rate, fixed within the CVS and low delay so every branch is read.
    if (i % 3 === 0) bits += '1' + ue(0) + ue(1);
    else if (i % 3 === 1) bits += '01' + ue(0) + ue(0);
    else bits += '00' + '1';
    const count = i % 3 === 0 ? 2 : 1;
    if (nalHrd) bits += subLayerHrd(count, subPicture);
    if (vclHrd) bits += subLayerHrd(count, subPicture);
  }
  return bits;
};

type Options = { layers?: number; subLayers?: number; timing?: boolean; hrdSets?: number; layerSets?: number; inheritHrd?: boolean };
// The fields of a VPS that come before vps_extension_flag.
const vpsBody = ({ layers = 1, subLayers = 0, timing = true, hrdSets = 0, layerSets = 0, inheritHrd = false }: Options = {}) => {
  let bits = u(0, 4) + '11' + u(layers - 1, 6) + u(subLayers, 3) + '1' + '1'.repeat(16) + profileTierLevel(subLayers);
  bits += '1';
  for (let i = 0; i <= subLayers; i++) bits += ue(2 + i) + ue(0) + ue(0);
  bits += u(layers - 1, 6) + ue(layerSets);
  for (let i = 1; i <= layerSets; i++) bits += '1'.repeat(layers);
  bits += timing ? '1' : '0';
  if (timing) {
    // 1000 / 20000 put 0x000003 sequences in the escaped VPS.
    bits += u(1000, 32) + u(20000, 32) + '1' + ue(0) + ue(hrdSets);
    for (let i = 0; i < hrdSets; i++) {
      const commonPresent = i === 0 || !inheritHrd;
      const vclAndSubPicture = i === 0 || inheritHrd;
      bits += ue(i) + (i > 0 ? String(+commonPresent) : '') +
        hrd(subLayers, true, vclAndSubPicture, vclAndSubPicture, commonPresent);
    }
  }
  return bits;
};

it.each([
  ['a camera VPS with timing information', {}],
  ['no timing information', { timing: false }],
  ['three sub-layers with sub-layer profiles and levels', { subLayers: 2 }],
  ['HRD parameters for NAL and VCL with sub-picture parameters', { subLayers: 2, hrdSets: 2, layerSets: 1 }],
  ['HRD inheriting common parameters with cprms_present_flag = 0', { subLayers: 2, hrdSets: 2, layerSets: 1, inheritHrd: true }],
] as const)('clears a single-layer vps_extension_flag and its data for %s', (_name, options: Options) => {
  const body = vpsBody(options);
  // Version 1 vps_extension_data_flag bits after the flag, as the camera sends them.
  const before = nal(body + '1' + '0');
  const expected = nal(body + '0');
  expect(inspectHevcVps(before)).toMatchObject({ extension: 1, extensionOffset: body.length, maxLayersMinus1: 0 });
  const after = rewriteHevcVps(before);
  expect(after).toEqual(expected);
  expect(inspectHevcVps(after).extension).toBe(0);
  expect(rewriteHevcVps(after)).toBe(after);
  if (options.timing !== false) expect(Buffer.from(before).includes(Buffer.from([0, 0, 3]))).toBe(true);
});

it.each([0, 1, 6, 7])('places the stop bit correctly when the flag sits at bit %i of a byte', (position) => {
  // Each extra one-bit layer set moves the flag along.
  let layerSets = 0;
  while ((vpsBody({ timing: false, layerSets }).length & 7) !== position) layerSets++;
  const body = vpsBody({ timing: false, layerSets });
  const after = rewriteHevcVps(nal(body + '1' + '0110100111'));
  expect(after).toEqual(nal(body + '0'));
});

it('leaves the VPS unchanged when its extension flag is the final bit', () => {
  let layerSets = 0;
  while ((vpsBody({ timing: false, layerSets }).length & 7) !== 7) layerSets++;
  const malformed = nal(vpsBody({ timing: false, layerSets }) + '1', '');
  const { extension, extensionOffset, rbsp } = inspectHevcVps(malformed);
  expect(extension).toBe(1);
  expect(extensionOffset + 1).toBe(rbsp.length * 8);
  expect(rewriteHevcVps(malformed)).toBe(malformed);
});

it('leaves a VPS without the extension flag, a multi-layer VPS and invalid input unchanged', () => {
  const plain = nal(vpsBody() + '0');
  expect(rewriteHevcVps(plain)).toBe(plain);
  const layered = nal(vpsBody({ layers: 2, layerSets: 1 }) + '1' + '0');
  expect(rewriteHevcVps(layered)).toBe(layered);
  const truncated = nal(vpsBody()).subarray(0, 12);
  expect(rewriteHevcVps(truncated)).toBe(truncated);
  const sps = Uint8Array.from([0x42, 0x01, 0x01, 0x01, 0x60]);
  expect(rewriteHevcVps(sps)).toBe(sps);
});

const sps = Uint8Array.from([0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90]);
const pps = Uint8Array.from([0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40]);
const hvcC = (vps: Uint8Array, lengthBytes = 4) => {
  const header = [1, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 150, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0x0c | (lengthBytes - 1), 3];
  const array = (type: number, unit: Uint8Array) => [0x80 | type, 0, 1, unit.length >> 8, unit.length & 255, ...unit];
  return Uint8Array.from([...header, ...array(32, vps), ...array(33, sps), ...array(34, pps)]);
};
const sample = (units: Uint8Array[], lengthBytes = 4) => Uint8Array.from(units.flatMap((unit) => [
  ...Array.from({ length: lengthBytes }, (_, i) => (unit.length >>> (8 * (lengthBytes - 1 - i))) & 255), ...unit]));
const idr = Uint8Array.from([0x26, 0x01, 0xaf, 0x10, 0x20, 0x30, 0x40]);
const trail = Uint8Array.from([0x02, 0x01, 0xd0, 0x11, 0x22]);

it('rewrites the VPS in an hvcC record and keeps every other byte', () => {
  const body = vpsBody();
  // Sixteen extension data bits make the VPS two bytes shorter after the rewrite.
  const before = nal(body + '1' + '0101010101010101');
  const config = hvcC(before);
  const rewritten = rewriteHevcDescription(config);
  const vps = rewriteHevcVps(before);
  expect(vps.length).toBe(before.length - 2);
  expect(rewritten).toEqual(hvcC(vps));
  expect(rewriteHevcDescription(rewritten)).toBe(rewritten);
  const plain = hvcC(nal(body + '0'));
  expect(rewriteHevcDescription(plain)).toBe(plain);
  const truncated = config.subarray(0, config.length - 3);
  expect(rewriteHevcDescription(truncated)).toBe(truncated);
});

it.each([4, 2])('rewrites in-band VPS in a sample with %i-byte lengths and leaves other samples alone', (lengthBytes) => {
  const body = vpsBody({ subLayers: 1 });
  const before = nal(body + '1' + '0');
  const key = sample([before, sps, pps, idr], lengthBytes);
  const rewritten = rewriteHevcSample(key, lengthBytes);
  expect(rewritten).toEqual(sample([nal(body + '0'), sps, pps, idr], lengthBytes));
  expect(rewriteHevcSample(rewritten, lengthBytes)).toBe(rewritten);
  const delta = sample([trail], lengthBytes);
  expect(rewriteHevcSample(delta, lengthBytes)).toBe(delta);
  const broken = key.slice(0, key.length - 2);
  expect(rewriteHevcSample(broken, lengthBytes)).toBe(broken);
});
