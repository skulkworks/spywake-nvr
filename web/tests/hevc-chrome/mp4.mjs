// Minimal non-fragmented MP4 reader: the video track's hvcC and its samples, in memory only.
import { readFileSync } from 'node:fs';

const u32 = (d, o) => d.readUInt32BE(o);
function* boxes(d, start, end) {
  for (let o = start; o + 8 <= end;) {
    let size = u32(d, o); const type = d.toString('latin1', o + 4, o + 8); let header = 8;
    if (size === 1) { size = Number(d.readBigUInt64BE(o + 8)); header = 16; }
    if (size === 0) size = end - o;
    yield { type, start: o + header, end: o + size, box: o };
    o += size;
  }
}
const child = (d, parent, type) => { for (const b of boxes(d, parent.start, parent.end)) if (b.type === type) return b; };

export function readMp4(path) {
  const d = readFileSync(path);
  const moov = [...boxes(d, 0, d.length)].find((b) => b.type === 'moov');
  for (const trak of boxes(d, moov.start, moov.end)) {
    if (trak.type !== 'trak') continue;
    const mdia = child(d, trak, 'mdia');
    const hdlr = child(d, mdia, 'hdlr');
    if (d.toString('latin1', hdlr.start + 8, hdlr.start + 12) !== 'vide') continue;
    const stbl = child(d, child(d, mdia, 'minf'), 'stbl');
    const stsd = child(d, stbl, 'stsd');
    const entry = [...boxes(d, stsd.start + 8, stsd.end)][0];
    const width = d.readUInt16BE(entry.start + 24), height = d.readUInt16BE(entry.start + 26);
    const hvcC = child(d, { start: entry.start + 78, end: entry.end }, 'hvcC');
    const stsz = child(d, stbl, 'stsz'); const stsc = child(d, stbl, 'stsc');
    const stco = child(d, stbl, 'stco') ?? child(d, stbl, 'co64'); const co64 = stco.type === 'co64';
    const stss = child(d, stbl, 'stss');
    const count = u32(d, stsz.start + 8); const fixed = u32(d, stsz.start + 4);
    const sizes = Array.from({ length: count }, (_, i) => fixed || u32(d, stsz.start + 12 + 4 * i));
    const chunks = Array.from({ length: u32(d, stco.start + 4) }, (_, i) =>
      co64 ? Number(d.readBigUInt64BE(stco.start + 8 + 8 * i)) : u32(d, stco.start + 8 + 4 * i));
    const runs = Array.from({ length: u32(d, stsc.start + 4) }, (_, i) =>
      [u32(d, stsc.start + 8 + 12 * i), u32(d, stsc.start + 12 + 12 * i)]);
    const sync = stss ? new Set(Array.from({ length: u32(d, stss.start + 4) }, (_, i) => u32(d, stss.start + 8 + 4 * i))) : null;
    const samples = []; let n = 0;
    for (let c = 0; c < chunks.length; c++) {
      let per = 0; for (const [first, k] of runs) if (first <= c + 1) per = k;
      let o = chunks[c];
      for (let s = 0; s < per && n < count; s++, n++) {
        samples.push({ data: new Uint8Array(d.buffer, d.byteOffset + o, sizes[n]), key: sync ? sync.has(n + 1) : true });
        o += sizes[n];
      }
    }
    return { file: d, width, height, hvcC: new Uint8Array(d.buffer, d.byteOffset + hvcC.start, hvcC.end - hvcC.start), samples };
  }
  throw new Error('No video track.');
}
