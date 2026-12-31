// A small QR decoder for the tests, written for them from the QR standard (ISO/IEC 18004) and independent of the
// vendored encoder: it reads a clean module matrix (no camera, no perspective), finds the format by its BCH code,
// removes the mask, reads the codewords in the standard's zigzag, takes the blocks apart, checks each block's
// Reed–Solomon codewords by computing them again, and reads Byte-mode segments as UTF-8. It knows the block tables of
// error-correction level M up to version 20, which covers the pairing payload many times over.

type Level = 'L' | 'M' | 'Q' | 'H';
/** The two format bits of each level. */
const LEVEL_BITS: Readonly<Record<Level, number>> = { L: 1, M: 0, Q: 3, H: 2 };
/** Level M: error-correction codewords per block and number of blocks, by version (index 0 unused). */
const M_ECC_PER_BLOCK = [-1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26];
const M_BLOCKS = [-1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16];

const bit = (value: number, i: number) => ((value >>> i) & 1) !== 0;

/** The 15 format bits for a level and mask: BCH(15,5) with generator 0x537, then XOR 0x5412. */
function formatBits(level: Level, mask: number): number {
  const data = (LEVEL_BITS[level] << 3) | mask;
  let rem = data;
  for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  return ((data << 10) | rem) ^ 0x5412;
}

/** Where the alignment patterns' centres are along each axis. */
function alignment(version: number): number[] {
  if (version === 1) return [];
  const count = Math.floor(version / 7) + 2;
  const size = version * 4 + 17;
  const step = version === 32 ? 26 : Math.ceil((version * 4 + 4) / (count * 2 - 2)) * 2;
  const positions = [6];
  for (let at = size - 7; positions.length < count; at -= step) positions.splice(1, 0, at);
  return positions;
}

/** Which modules belong to the function patterns (finders, separators, timing, alignment, format and version). */
function functionModules(version: number): boolean[][] {
  const size = version * 4 + 17;
  const fn = Array.from({ length: size }, () => new Array<boolean>(size).fill(false));
  const mark = (row: number, col: number, rows: number, cols: number) => {
    for (let r = row; r < row + rows; r++) for (let c = col; c < col + cols; c++) if (r >= 0 && c >= 0 && r < size && c < size) fn[r][c] = true;
  };
  // Finders with their separators and the format areas beside them.
  mark(0, 0, 9, 9);
  mark(0, size - 8, 9, 8);
  mark(size - 8, 0, 8, 9);
  // Timing.
  mark(6, 0, 1, size);
  mark(0, 6, size, 1);
  // Alignment, except where it would cover a finder.
  const centres = alignment(version);
  for (const [i, row] of centres.entries()) {
    for (const [j, col] of centres.entries()) {
      const last = centres.length - 1;
      if ((i === 0 && j === 0) || (i === 0 && j === last) || (i === last && j === 0)) continue;
      mark(row - 2, col - 2, 5, 5);
    }
  }
  // Version information from version 7.
  if (version >= 7) {
    mark(size - 11, 0, 3, 6);
    mark(0, size - 11, 6, 3);
  }
  return fn;
}

const MASKS: readonly ((row: number, col: number) => boolean)[] = [
  (y, x) => (x + y) % 2 === 0,
  (y) => y % 2 === 0,
  (_, x) => x % 3 === 0,
  (y, x) => (x + y) % 3 === 0,
  (y, x) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
  (y, x) => ((x * y) % 2) + ((x * y) % 3) === 0,
  (y, x) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
  (y, x) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
];

/** GF(256) multiplication with the QR polynomial 0x11D. */
function multiply(x: number, y: number): number {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z & 0xff;
}

/** The Reed–Solomon codewords of `data` for a code with `degree` of them. */
export function reedSolomon(data: readonly number[], degree: number): number[] {
  const divisor = new Array<number>(degree).fill(0);
  divisor[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < degree; j++) {
      divisor[j] = multiply(divisor[j], root);
      if (j + 1 < degree) divisor[j] ^= divisor[j + 1];
    }
    root = multiply(root, 0x02);
  }
  const result = new Array<number>(degree).fill(0);
  for (const byte of data) {
    const factor = byte ^ (result.shift() as number);
    result.push(0);
    for (let i = 0; i < degree; i++) result[i] ^= multiply(divisor[i], factor);
  }
  return result;
}

export type Decoded = { readonly version: number; readonly level: Level; readonly mask: number; readonly text: string };

/** Decodes a clean QR matrix (true for dark), or throws saying what didn't fit. */
export function decodeQr(matrix: readonly (readonly boolean[])[]): Decoded {
  const size = matrix.length;
  const version = (size - 17) / 4;
  if (!Number.isInteger(version) || version < 1 || matrix.some((row) => row.length !== size)) throw new Error(`Not a QR matrix: ${size} modules.`);
  const at = (row: number, col: number) => matrix[row][col];

  // The two copies of the format, read where the standard puts them; both must agree with one level and mask.
  let first = 0;
  let second = 0;
  for (let i = 0; i <= 5; i++) if (at(i, 8)) first |= 1 << i;
  if (at(7, 8)) first |= 1 << 6;
  if (at(8, 8)) first |= 1 << 7;
  if (at(8, 7)) first |= 1 << 8;
  for (let i = 9; i < 15; i++) if (at(8, 14 - i)) first |= 1 << i;
  for (let i = 0; i < 8; i++) if (at(8, size - 1 - i)) second |= 1 << i;
  for (let i = 8; i < 15; i++) if (at(size - 15 + i, 8)) second |= 1 << i;
  if (!at(size - 8, 8)) throw new Error('The dark module is missing.');
  let level: Level | null = null;
  let mask = -1;
  for (const each of ['L', 'M', 'Q', 'H'] as const) {
    for (let m = 0; m < 8; m++) {
      if (formatBits(each, m) === first && first === second) {
        level = each;
        mask = m;
      }
    }
  }
  if (!level) throw new Error('The format information does not decode.');
  if (level !== 'M') throw new Error(`Only level M is known to this decoder, not ${level}.`);
  if (version >= M_BLOCKS.length) throw new Error(`Version ${version} is past this decoder's tables.`);

  // The codewords, in the zigzag from the bottom right, with the mask removed.
  const fn = functionModules(version);
  const bits: boolean[] = [];
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let vert = 0; vert < size; vert++) {
      for (let j = 0; j < 2; j++) {
        const col = right - j;
        const upward = ((right + 1) & 2) === 0;
        const row = upward ? size - 1 - vert : vert;
        if (fn[row][col]) continue;
        bits.push(at(row, col) !== MASKS[mask](row, col));
      }
    }
  }
  const raw = Math.floor(bits.length / 8);
  const codewords = Array.from({ length: raw }, (_, i) => bits.slice(i * 8, i * 8 + 8).reduce((byte, b) => (byte << 1) | (b ? 1 : 0), 0));

  // The blocks: the short ones first; data interleaved, then error correction interleaved.
  const blocks = M_BLOCKS[version];
  const ecc = M_ECC_PER_BLOCK[version];
  const shortLength = Math.floor(raw / blocks);
  const shortBlocks = blocks - (raw % blocks);
  const dataLength = (b: number) => shortLength - ecc + (b < shortBlocks ? 0 : 1);
  const data: number[][] = Array.from({ length: blocks }, () => []);
  const check: number[][] = Array.from({ length: blocks }, () => []);
  let k = 0;
  for (let i = 0; i < shortLength - ecc + 1; i++) {
    for (let b = 0; b < blocks; b++) if (i < dataLength(b)) data[b].push(codewords[k++]);
  }
  for (let i = 0; i < ecc; i++) for (let b = 0; b < blocks; b++) check[b].push(codewords[k++]);
  if (k !== raw) throw new Error(`The block table does not fit version ${version}: ${k} of ${raw} codewords used.`);
  data.forEach((block, b) => {
    const expected = reedSolomon(block, ecc);
    if (expected.some((byte, i) => byte !== check[b][i])) throw new Error(`Block ${b}'s error correction does not match its data.`);
  });

  // The segments: Byte mode only (the pairing text), up to the terminator.
  const stream = data.flat().flatMap((byte) => Array.from({ length: 8 }, (_, i) => bit(byte, 7 - i)));
  let p = 0;
  const read = (n: number) => {
    let value = 0;
    for (let i = 0; i < n; i++) value = (value << 1) | (stream[p++] ? 1 : 0);
    return value;
  };
  const bytes: number[] = [];
  while (p + 4 <= stream.length) {
    const mode = read(4);
    if (mode === 0) break;
    if (mode !== 0b0100) throw new Error(`Mode ${mode} is not Byte mode.`);
    const count = read(version <= 9 ? 8 : 16);
    for (let i = 0; i < count; i++) bytes.push(read(8));
  }
  const text = new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array(bytes));
  return { version, level, mask, text };
}
