// What the H.264 and H.265 parameter set readers share: bits, emulation prevention, and length-prefixed samples.

export class Bits {
  at = 0;
  private readonly bytes: Uint8Array;

  constructor(bytes: Uint8Array) { this.bytes = bytes; }

  read(width = 1) {
    if (this.at + width > this.bytes.length * 8) throw new Error('Truncated parameter set.');
    let value = 0;
    for (let i = 0; i < width; i++, this.at++) {
      value = value * 2 + ((this.bytes[this.at >> 3] >> (7 - (this.at & 7))) & 1);
    }
    return value;
  }

  ue() {
    let leading = 0;
    while (!this.read()) if (++leading > 31) throw new Error('Invalid Exp-Golomb value.');
    return 2 ** leading - 1 + this.read(leading);
  }
}

export function unescape(data: Uint8Array) {
  const bytes = new Uint8Array(data.length);
  let zeroes = 0;
  let size = 0;
  for (let index = 0; index < data.length; index++) {
    const value = data[index];
    if (zeroes === 2 && value <= 3) {
      if (value !== 3 || index + 1 === data.length || data[index + 1] > 3) throw new Error('Invalid escaping.');
      zeroes = 0;
      continue;
    }
    bytes[size++] = value;
    zeroes = value === 0 ? zeroes + 1 : 0;
  }
  return bytes.subarray(0, size);
}

export function escape(header: Uint8Array, rbsp: Iterable<number>) {
  const output = [...header];
  let zeroes = 0;
  for (const byte of rbsp) {
    if (zeroes === 2 && byte <= 3) { output.push(3); zeroes = 0; }
    output.push(byte);
    zeroes = byte === 0 ? zeroes + 1 : 0;
  }
  return Uint8Array.from(output);
}

export function join(parts: Uint8Array[]) {
  const output = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let offset = 0;
  for (const part of parts) { output.set(part, offset); offset += part.length; }
  return output;
}

/** Puts every unit whose first byte is `chosen` through `rewrite` in a length-prefixed sample. The input itself when nothing changes. */
export function rewriteSample(data: Uint8Array, lengthBytes: number, chosen: (header: number) => boolean, rewrite: (unit: Uint8Array) => Uint8Array) {
  if (lengthBytes < 1 || lengthBytes > 4) return data;
  let parts: Uint8Array[] | undefined;
  let last = 0;
  let offset = 0;
  while (offset + lengthBytes < data.length) {
    let length = 0;
    for (let i = 0; i < lengthBytes; i++) length = length * 256 + data[offset + i];
    const start = offset + lengthBytes;
    const end = start + length;
    if (!length || end > data.length) return data;
    if (chosen(data[start])) {
      const original = data.subarray(start, end);
      const next = rewrite(original);
      if (next !== original && next.length < 256 ** lengthBytes) {
        const prefix = new Uint8Array(lengthBytes);
        for (let i = 0; i < lengthBytes; i++) prefix[lengthBytes - i - 1] = next.length >>> (8 * i);
        (parts ??= []).push(data.subarray(last, offset), prefix, next);
        last = end;
      }
    }
    offset = end;
  }
  return parts && offset === data.length ? join([...parts, data.subarray(last)]) : data;
}
