// Strip only the restriction from the synthetic Main-profile clip. The remaining
// SPS and the slices are generated together by the encoder.
import { readFileSync, writeFileSync } from 'node:fs';
import { inspectAvcSps } from '../../src/lib/sw/avc-sps.ts';

const [, , input, output] = process.argv;
const source = readFileSync(input);
const starts = [...source.toString('latin1').matchAll(/\x00\x00(?:\x00)?\x01/g)];
let updated = 0;
const parts = starts.map((marker, index) => {
  const end = starts[index + 1]?.index ?? source.length;
  const nal = source.subarray(marker.index + marker[0].length, end);
  if ((nal[0] & 31) !== 7) return source.subarray(marker.index, end);
  const { profile, vui, restricted, restrictionOffset, rbsp } = inspectAvcSps(nal);
  if (profile !== 77 || !vui || !restricted) throw new Error('Expected a restricted Main-profile SPS with VUI.');
  const bytes = new Uint8Array(Math.ceil((restrictionOffset + 2) / 8));
  bytes.set(rbsp.subarray(0, bytes.length));
  // Preserve the entire prefix before the restriction, then write its zero
  // flag followed by the RBSP stop bit and padding.
  const restrictionByte = restrictionOffset >> 3;
  const shift = 7 - (restrictionOffset & 7);
  bytes[restrictionByte] &= ~((1 << (shift + 1)) - 1);
  const stop = restrictionOffset + 1;
  bytes[stop >> 3] &= ~((1 << (8 - (stop & 7))) - 1);
  bytes[stop >> 3] |= 1 << (7 - (stop & 7));
  const escaped = [nal[0]];
  let zeroes = 0;
  for (const byte of bytes) {
    if (zeroes === 2 && byte <= 3) { escaped.push(3); zeroes = 0; }
    escaped.push(byte);
    zeroes = byte === 0 ? zeroes + 1 : 0;
  }
  const patched = Buffer.from(escaped);
  if (inspectAvcSps(patched).restricted) throw new Error('The synthetic SPS still has a restriction.');
  updated++;
  return Buffer.concat([source.subarray(marker.index, marker.index + marker[0].length), patched]);
});
if (!updated) throw new Error('No synthetic SPS was updated.');
writeFileSync(output, Buffer.concat(parts));
