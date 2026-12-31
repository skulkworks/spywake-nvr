// H.265 video parameter set, 7.3.2.1. Some cameras set vps_extension_flag in a
// single-layer VPS and follow it with version 1 vps_extension_data_flag bits.
// Chromium parses those bits as the Annex F vps_extension() and rejects the
// VPS when they run out, so the decoder reports a malformed bitstream. A
// single-layer decoder ignores the extension, so dropping it changes nothing
// about the pictures.
import { Bits, escape, join, rewriteSample, unescape } from './nal.ts';

// 7.3.3 profile_tier_level(1, maxSubLayersMinus1)
function skipProfileTierLevel(bits: Bits, maxSubLayersMinus1: number) {
  bits.read(32); bits.read(32); bits.read(32); // general profile (88 bits) and general_level_idc
  const profilePresent: number[] = [];
  const levelPresent: number[] = [];
  for (let i = 0; i < maxSubLayersMinus1; i++) { profilePresent.push(bits.read()); levelPresent.push(bits.read()); }
  if (maxSubLayersMinus1 > 0) for (let i = maxSubLayersMinus1; i < 8; i++) bits.read(2);
  for (let i = 0; i < maxSubLayersMinus1; i++) {
    if (profilePresent[i]) { bits.read(32); bits.read(32); bits.read(24); } // 88 bits
    if (levelPresent[i]) bits.read(8);
  }
}

// E.2.3 sub_layer_hrd_parameters()
function skipSubLayerHrd(bits: Bits, count: number, subPicture: number) {
  for (let i = 0; i < count; i++) {
    bits.ue(); bits.ue();
    if (subPicture) { bits.ue(); bits.ue(); }
    bits.read();
  }
}

// E.2.2 hrd_parameters(). The common part persists when cprms_present_flag is 0.
type Common = { nal: number; vcl: number; subPicture: number };
function skipHrd(bits: Bits, present: number, maxSubLayersMinus1: number, common: Common) {
  if (present) {
    common.nal = bits.read();
    common.vcl = bits.read();
    common.subPicture = 0;
    if (common.nal || common.vcl) {
      common.subPicture = bits.read();
      if (common.subPicture) bits.read(19);
      bits.read(8);
      if (common.subPicture) bits.read(4);
      bits.read(15);
    }
  }
  for (let i = 0; i <= maxSubLayersMinus1; i++) {
    let fixedWithinCvs = 1;
    if (!bits.read()) fixedWithinCvs = bits.read();
    let lowDelay = 0;
    if (fixedWithinCvs) bits.ue();
    else lowDelay = bits.read();
    let count = 1;
    if (!lowDelay) {
      count = bits.ue() + 1;
      if (count > 32) throw new Error('Invalid HEVC HRD count.');
    }
    if (common.nal) skipSubLayerHrd(bits, count, common.subPicture);
    if (common.vcl) skipSubLayerHrd(bits, count, common.subPicture);
  }
}

/** Reads a VPS up to vps_extension_flag. Returns its RBSP, header and the flag's bit offset in the RBSP. */
export function inspectHevcVps(vps: Uint8Array) {
  if (vps.length < 4 || ((vps[0] >> 1) & 63) !== 32 || vps[0] & 0x80) throw new Error('Invalid HEVC VPS header.');
  const rbsp = unescape(vps.subarray(2));
  const bits = new Bits(rbsp);
  bits.read(4); // vps_video_parameter_set_id
  bits.read(2); // vps_base_layer_internal_flag, vps_base_layer_available_flag
  const maxLayersMinus1 = bits.read(6);
  const maxSubLayersMinus1 = bits.read(3);
  if (maxSubLayersMinus1 > 6) throw new Error('Invalid HEVC sub-layer count.');
  bits.read(17); // vps_temporal_id_nesting_flag, vps_reserved_0xffff_16bits
  skipProfileTierLevel(bits, maxSubLayersMinus1);
  const ordering = bits.read();
  for (let i = ordering ? 0 : maxSubLayersMinus1; i <= maxSubLayersMinus1; i++) { bits.ue(); bits.ue(); bits.ue(); }
  const maxLayerId = bits.read(6);
  const layerSetsMinus1 = bits.ue();
  if (layerSetsMinus1 > 1023) throw new Error('Invalid HEVC layer set count.');
  for (let i = 1; i <= layerSetsMinus1; i++) bits.read(maxLayerId + 1);
  if (bits.read()) { // vps_timing_info_present_flag
    bits.read(32); bits.read(32);
    if (bits.read()) bits.ue(); // vps_num_ticks_poc_diff_one_minus1
    const hrdCount = bits.ue();
    if (hrdCount > layerSetsMinus1 + 1) throw new Error('Invalid HEVC HRD parameter count.');
    const common = { nal: 0, vcl: 0, subPicture: 0 };
    for (let i = 0; i < hrdCount; i++) {
      bits.ue(); // hrd_layer_set_idx
      skipHrd(bits, i > 0 ? bits.read() : 1, maxSubLayersMinus1, common);
    }
  }
  const extensionOffset = bits.at;
  const extension = bits.read();
  return { header: vps.subarray(0, 2), rbsp, maxLayersMinus1, extension, extensionOffset };
}

/** Clears vps_extension_flag in a single-layer VPS and drops what follows it. Anything else is returned unchanged. */
export function rewriteHevcVps(vps: Uint8Array) {
  try {
    const { header, rbsp, maxLayersMinus1, extension, extensionOffset } = inspectHevcVps(vps);
    if (!extension || maxLayersMinus1 !== 0) return vps;
    // The flag becomes 0, then rbsp_stop_one_bit and zero alignment bits.
    const stop = extensionOffset + 1;
    if ((stop >> 3) >= rbsp.length) return vps;
    const output = rbsp.slice(0, (stop >> 3) + 1);
    output[output.length - 1] = (output[output.length - 1] & ~(0xff >> (stop & 7))) | (0x80 >> (stop & 7));
    output[extensionOffset >> 3] &= ~(0x80 >> (extensionOffset & 7));
    return escape(header, output);
  } catch {
    return vps;
  }
}

/** Rewrites every VPS in an hvcC record. Returns the input itself when nothing changes. */
export function rewriteHevcDescription(config: Uint8Array) {
  if (config.length < 23 || config[0] !== 1) return config;
  let offset = 23;
  const parts = [config.subarray(0, offset)];
  let changed = false;
  for (let array = 0; array < config[22]; array++) {
    if (offset + 3 > config.length) return config;
    const type = config[offset] & 63;
    const count = config[offset + 1] * 256 + config[offset + 2];
    parts.push(config.subarray(offset, offset + 3));
    offset += 3;
    for (let unit = 0; unit < count; unit++) {
      if (offset + 2 > config.length) return config;
      const length = config[offset] * 256 + config[offset + 1];
      if (offset + 2 + length > config.length) return config;
      const original = config.subarray(offset + 2, offset + 2 + length);
      const next = type === 32 ? rewriteHevcVps(original) : original;
      if (next.length > 65535) return config;
      parts.push(Uint8Array.of(next.length >> 8, next.length & 255), next);
      changed ||= next !== original;
      offset += 2 + length;
    }
  }
  return changed ? join([...parts, config.subarray(offset)]) : config;
}

/** Rewrites every in-band VPS in a length-prefixed sample. Returns the input itself when nothing changes. */
export function rewriteHevcSample(data: Uint8Array, lengthBytes: number) {
  return rewriteSample(data, lengthBytes, (header) => ((header >> 1) & 63) === 32, rewriteHevcVps);
}
