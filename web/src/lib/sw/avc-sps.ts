// H.264 SPS VUI, Annex E. The SPS consists of a NAL header and escaped RBSP.
import { Bits, escape, join, rewriteSample, unescape } from './nal';

function se(bits: Bits) {
  const value = bits.ue();
  return value & 1 ? (value + 1) / 2 : -value / 2;
}

function skipUE(bits: Bits, count: number) { while (count-- > 0) bits.ue(); }

function packed(bits: number[]) {
  const bytes: number[] = [];
  for (let index = 0; index < bits.length; index += 8) {
    let byte = 0;
    for (let bit = 0; bit < 8; bit++) byte = (byte << 1) | (bits[index + bit] ?? 0);
    bytes.push(byte);
  }
  return bytes;
}

const extendedProfiles = new Set([44, 83, 86, 100, 110, 118, 122, 128, 134, 135, 138, 139, 144, 244]);

function skipScalingList(bits: Bits, length: number) {
  let last = 8;
  let next = 8;
  for (let index = 0; index < length; index++) {
    if (next) next = (last + se(bits)) & 255;
    if (next) last = next;
  }
}

function skipHrd(bits: Bits) {
  const cpbCount = bits.ue() + 1;
  if (cpbCount > 32) throw new Error('Invalid AVC HRD count.');
  bits.read(8);
  for (let i = 0; i < cpbCount; i++) { skipUE(bits, 2); bits.read(); }
  bits.read(20);
}

function skipVui(bits: Bits) {
  if (bits.read() && bits.read(8) === 255) bits.read(32);
  if (bits.read()) bits.read();
  if (bits.read()) {
    bits.read(4);
    if (bits.read()) bits.read(24);
  }
  if (bits.read()) skipUE(bits, 2);
  if (bits.read()) { bits.read(32); bits.read(32); bits.read(); }
  const nalHrd = bits.read();
  if (nalHrd) skipHrd(bits);
  const vclHrd = bits.read();
  if (vclHrd) skipHrd(bits);
  if (nalHrd || vclHrd) bits.read();
  bits.read(); // pic_struct_present_flag
}

export function inspectAvcSps(sps: Uint8Array) {
  if (sps.length < 5 || (sps[0] & 0x9f) !== 7) throw new Error('Invalid AVC SPS header.');
  const rbsp = unescape(sps.subarray(1));
  const bits = new Bits(rbsp);
  const profile = bits.read(8);
  if (![66, 77, 88].includes(profile) && !extendedProfiles.has(profile)) throw new Error('Unknown AVC profile.');
  const constraints = bits.read(8);
  if (constraints & 3) throw new Error('Invalid AVC constraint flags.');
  const level = bits.read(8);
  if (bits.ue() > 31) throw new Error('Invalid AVC SPS ID.');
  if (extendedProfiles.has(profile)) {
    const chroma = bits.ue();
    if (chroma > 3) throw new Error('Invalid AVC chroma format.');
    if (chroma === 3) bits.read();
    skipUE(bits, 2);
    bits.read();
    if (bits.read()) {
      for (let i = 0; i < (chroma === 3 ? 12 : 8); i++) {
        if (bits.read()) skipScalingList(bits, i < 6 ? 16 : 64);
      }
    }
  }
  bits.ue(); // log2_max_frame_num_minus4
  const order = bits.ue();
  if (order === 0) bits.ue();
  else if (order === 1) {
    bits.read();
    se(bits);
    se(bits);
    const cycle = bits.ue();
    if (cycle > 255) throw new Error('Invalid AVC picture order cycle.');
    for (let i = 0; i < cycle; i++) se(bits);
  } else if (order !== 2) throw new Error('Invalid AVC picture order type.');
  const references = bits.ue();
  if (references > 16) throw new Error('Invalid AVC reference count.');
  bits.read();
  skipUE(bits, 2);
  if (!bits.read()) bits.read();
  bits.read();
  if (bits.read()) skipUE(bits, 4);
  const vuiOffset = bits.at;
  const vui = bits.read();
  if (vui) skipVui(bits);
  const restrictionOffset = bits.at;
  const restricted = vui ? bits.read() : 0;
  let restriction;
  if (restricted) restriction = {
    motionVectorsAcrossBoundaries: !!bits.read(), maxBytesPerPictureDenom: bits.ue(), maxBitsPerMbDenom: bits.ue(),
    maxMvLengthHorizontal: bits.ue(), maxMvLengthVertical: bits.ue(),
    maxNumReorderFrames: bits.ue(), maxDecFrameBuffering: bits.ue(),
  };
  if (!bits.read() || bits.at + 7 < rbsp.length * 8) throw new Error('Invalid AVC trailing bits.');
  while (bits.at < rbsp.length * 8) if (bits.read()) throw new Error('Invalid AVC padding.');
  return { profile, constraints, level, order, rbsp, vui, vuiOffset, restrictionOffset, restricted, references, restriction };
}

function appendUE(output: number[], value: number) {
  const code = (value + 1).toString(2);
  for (let i = 1; i < code.length; i++) output.push(0);
  for (const bit of code) output.push(Number(bit));
}

function prepareAvcSps(sps: Uint8Array) {
  try {
    const fields = inspectAvcSps(sps);
    if (fields.restriction) return { sps, inOrder: fields.restriction.maxNumReorderFrames === 0 };
    const reader = new Bits(fields.rbsp);
    const output: number[] = [];
    const prefix = fields.vui ? fields.restrictionOffset : fields.vuiOffset;
    while (reader.at < prefix) output.push(reader.read());
    if (!fields.vui) output.push(1, 0, 0, 0, 0, 0, 0, 0, 0);
    output.push(1, 1); // bitstream_restriction_flag, motion_vectors_over_pic_boundaries_flag
    for (const value of [2, 1, 16, 16, 0, Math.max(1, fields.references)]) appendUE(output, value);
    output.push(1); // rbsp_stop_one_bit
    return { sps: escape(sps.subarray(0, 1), packed(output)), inOrder: true };
  } catch {
    return { sps, inOrder: false };
  }
}

export function rewriteAvcSps(sps: Uint8Array) { return prepareAvcSps(sps).sps; }

export function prepareAvcDescription(config: Uint8Array) {
  const unknown = { description: config, inOrder: false };
  if (config.length < 7 || config[0] !== 1) return unknown;
  let offset = 6;
  const parts = [config.subarray(0, offset)];
  const count = config[5] & 31;
  let inOrder = count > 0;
  let changed = false;
  for (let index = 0; index < count; index++) {
    const length = config[offset] * 256 + config[offset + 1];
    if (!length || offset + 2 + length >= config.length) return unknown;
    const original = config.subarray(offset + 2, offset + 2 + length);
    const { sps: next, inOrder: known } = prepareAvcSps(original);
    if (next.length > 65535) return unknown;
    parts.push(Uint8Array.of(next.length >> 8, next.length & 255), next);
    inOrder &&= known;
    changed ||= original !== next;
    offset += 2 + length;
  }
  return { description: changed ? join([...parts, config.subarray(offset)]) : config, inOrder };
}

export function rewriteAvcSample(data: Uint8Array, lengthBytes: number) {
  return rewriteSample(data, lengthBytes, (header) => (header & 31) === 7, rewriteAvcSps);
}
