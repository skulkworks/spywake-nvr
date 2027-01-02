// The page that opens copies with no server puts an event's files together again (crates/sw-backup/page/parts.js).
import { describe, expect, it } from 'vitest';
// @ts-expect-error plain JavaScript, built into the page by its own build
import { join, newest } from '../../crates/sw-backup/page/parts.js';

const u32 = (n: number) => [n >>> 24, (n >>> 16) & 255, (n >>> 8) & 255, n & 255];
const box = (name: string, inside: number[]) => [...u32(inside.length + 8), ...[...name].map((c) => c.charCodeAt(0)), ...inside];
/** A part as the server cuts one: a picture for each tenth of a second from `from` to `to`, named by its last byte. */
const part = (from: number, to: number) => {
  const out = box('ftyp', [1]);
  for (let at = from; at < to; at++) {
    const moof = [...box('mfhd', [0, 0, 0, 0, ...u32(1)]), ...box('traf', box('tfdt', [1, 0, 0, 0, ...u32(0), ...u32(at * 9000)]))];
    out.push(...box('moof', moof), ...box('mdat', [at]));
  }
  return new Uint8Array(out);
};
const pictures = async (video: Blob) => {
  const bytes = [...new Uint8Array(await video.arrayBuffer())];
  return bytes.flatMap((_, i) => (String.fromCharCode(...bytes.slice(i, i + 4)) === 'mdat' ? [bytes[i + 4]] : []));
};

describe('an event opened with no server', () => {
  it('has every picture, also when two parts begin at the same one', async () => {
    for (const parts of [[part(0, 3), part(0, 8), part(8, 10)], [part(0, 8), part(8, 10), part(0, 3)]]) {
      const videos = join(parts);
      expect(videos).toHaveLength(1);
      expect(await pictures(videos[0])).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }
  });

  it('has the sound end to end, and after a missing part its pictures move up with it', async () => {
    // Sound of 1,000 samples a second in fragments of one block of 64, named by its last byte.
    const mdhd = (rate: number) => box('mdhd', [...Array(12).fill(0), ...u32(rate)]);
    const sound = (n: number) => {
      const inside = [...box('tfhd', [0, 0, 0, 0, ...u32(2)]), ...box('tfdt', [1, 0, 0, 0, ...u32(0), ...u32(n * 64)]),
        ...box('trun', [0, 0, 3, 5, ...u32(1), ...u32(0), ...u32(0), ...u32(64), ...u32(1)])];
      return [...box('moof', [...box('mfhd', [0, 0, 0, 0, ...u32(1)]), ...box('traf', inside)]), ...box('mdat', [100 + n])];
    };
    const heard = (from: number, to: number, first: number, last: number) => {
      const blocks = Array.from({ length: last - first + 1 }, (_, n) => sound(first + n));
      return new Uint8Array([...box('moov', [...mdhd(90_000), ...mdhd(1_000)]), ...part(from, to).subarray(9), ...blocks.flat(), ...box('free', [0])]);
    };
    const parts = () => [heard(0, 5, 0, 6), heard(3, 10, 4, 14), heard(10, 12, 15, 17)];
    const range = (from: number, to: number) => Array.from({ length: to - from }, (_, n) => from + n);
    const whole = join(parts());
    expect(whole).toHaveLength(1);
    expect(await pictures(whole[0])).toEqual([...range(0, 3), ...range(100, 104), ...range(3, 10), ...range(104, 115), 10, 11, ...range(115, 118)]);
    const [first, , third] = parts();
    const [without] = join([first, third]);
    const bytes = new DataView(await without.arrayBuffer());
    const times = range(0, bytes.byteLength - 20).filter((at) => bytes.getUint32(at) === 0x74666474).map((at) => bytes.getUint32(at + 12));
    // Pictures at 0 to 0.4 s, seven blocks; then a picture 40 ms after the sound that goes on at 0.448 s.
    expect(times).toEqual([0, 9000, 18000, 27000, 36000, ...range(0, 7).map((n) => n * 64), 488 * 90, 588 * 90, 448, 512, 576]);

    // A part sent before there was sound, and again with it: two films, each picture once, and none of sound alone.
    for (const again of [[part(3, 10), heard(3, 10, 4, 14)], [heard(3, 10, 4, 14), part(3, 10)]]) {
      const films = join([part(0, 3), ...again, parts()[2]]);
      expect(films).toHaveLength(2);
      expect(await pictures(films[0])).toEqual([0, 1, 2]);
      expect((await pictures(films[1])).filter((n) => n < 100)).toEqual(range(3, 12));
    }
    // Sound that stops ends with its pictures.
    expect(await pictures(join([parts()[0], part(3, 10)])[0])).toEqual([0, 1, 2, ...range(100, 105)]);
  });

  it('takes the file that replaced one the bucket held on to', () => {
    const names = ['details-2-2.json.age', 'details-1.json.age', 'details-2.json.age', 'close-up-9.webp.age'];
    expect(newest(names, 'details')).toBe('details-2-2.json.age');
    expect(newest(['picture-10.webp.age', 'picture-9-2.webp.age'], 'picture')).toBe('picture-10.webp.age');
    expect(newest(names, 'picture')).toBeUndefined();
  });
});
