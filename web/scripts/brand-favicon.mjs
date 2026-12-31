// The web client's favicon.ico: the small mark's 16 px picture (brand/Small/Web/, for screens that are not Retina) with
// the full icon's 32 and 48 px ones (brand/Web/), each stored as the PNG file it is, byte for byte, so nothing is re-encoded. Run from anywhere:
// node web/scripts/brand-favicon.mjs (writes web/src/assets/brand/favicon.ico).
import { readFile, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const SOURCES = ['brand/Small/Web/favicon-16.png', 'brand/Web/favicon-32.png', 'brand/Web/favicon-48.png'];
const OUT = 'web/src/assets/brand/favicon.ico';

const images = await Promise.all(SOURCES.map(async (path) => {
  const png = await readFile(root + path);
  if (png.readUInt32BE(0) !== 0x89504e47) throw new Error(`${path} is not a PNG`);
  return { png, width: png.readUInt32BE(16), height: png.readUInt32BE(20) };
}));

// ICONDIR (6 bytes), one ICONDIRENTRY (16 bytes) per picture, then the pictures.
const header = Buffer.alloc(6 + 16 * images.length);
header.writeUInt16LE(0, 0);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(images.length, 4);
let offset = header.length;
images.forEach(({ png, width, height }, i) => {
  const at = 6 + 16 * i;
  header.writeUInt8(width >= 256 ? 0 : width, at);
  header.writeUInt8(height >= 256 ? 0 : height, at + 1);
  header.writeUInt16LE(1, at + 4);   // colour planes
  header.writeUInt16LE(32, at + 6);  // bits per pixel
  header.writeUInt32LE(png.length, at + 8);
  header.writeUInt32LE(offset, at + 12);
  offset += png.length;
});
await writeFile(root + OUT, Buffer.concat([header, ...images.map(({ png }) => png)]));
console.log(`${OUT}: ${images.map(({ width }) => `${width} px`).join(', ')}, ${offset} bytes`);
