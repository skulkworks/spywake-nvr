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

  it('takes the file that replaced one the bucket held on to', () => {
    const names = ['details-2-2.json.age', 'details-1.json.age', 'details-2.json.age', 'close-up-9.webp.age'];
    expect(newest(names, 'details')).toBe('details-2-2.json.age');
    expect(newest(['picture-10.webp.age', 'picture-9-2.webp.age'], 'picture')).toBe('picture-10.webp.age');
    expect(newest(names, 'picture')).toBeUndefined();
  });
});
