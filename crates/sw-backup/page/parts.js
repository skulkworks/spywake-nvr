// An event's files put together again, as crates/sw-backup/src/mp4.rs and fetch.rs do. Tested in web/tests/open-a-backup.test.ts.
const named = (data, at) => String.fromCharCode(...data.subarray(at, at + 4));
const viewOf = (data, at) => new DataView(data.buffer, data.byteOffset + at);

/** An MP4's boxes, one after another, as [name, start, end]. */
function boxes(data) {
  const out = [];
  for (let at = 0; at < data.length;) {
    const size = at + 8 <= data.length ? viewOf(data, at).getUint32(0) : 0;
    if (size < 8 || at + size > data.length) throw new Error('damaged');
    out.push([named(data, at + 4), at, at + size]);
    at += size;
  }
  return out;
}
function find(data, name) {
  for (let at = 0; at + 4 <= Math.min(data.length, 400); at++) if (named(data, at) === name) return at + 8;
  throw new Error('damaged');
}
/** A part's opening boxes, and each picture with its time. */
function split(data) {
  const all = boxes(data);
  const first = all.findIndex(([name]) => name === 'moof');
  if (first < 0) throw new Error('damaged');
  const pictures = [];
  for (let i = first; i + 1 < all.length; i += 2) {
    const picture = data.subarray(all[i][1], all[i + 1][2]);
    pictures.push([viewOf(picture, find(picture, 'tfdt')).getBigUint64(0), picture]);
  }
  return { init: data.subarray(0, all[first][1]), pictures };
}
const same = (a, b) => a.length === b.length && a.every((byte, i) => byte === b[i]);
const order = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
/** The videos the parts make: one, or another from each place where the camera changed its format. Where two parts
 *  overlap the later one wins, and of two that begin together the longer one. Safari needs the pictures numbered in one row. */
export function join(parts) {
  const all = parts.map(split).sort((a, b) => order(a.pictures[0][0], b.pictures[0][0]) || order(a.pictures.at(-1)[0], b.pictures.at(-1)[0]));
  const videos = [];
  let last = null;
  all.forEach((part, i) => {
    if (!last || !same(last.init, part.init)) {
      last = { init: part.init, zero: part.pictures[0][0], pieces: [] };
      videos.push(last);
    }
    for (const [time, picture] of part.pictures) {
      if (all[i + 1] && time >= all[i + 1].pictures[0][0]) continue;
      last.pieces.push(picture);
      viewOf(picture, find(picture, 'mfhd')).setUint32(0, last.pieces.length);
      viewOf(picture, find(picture, 'tfdt')).setBigUint64(0, time - last.zero);
    }
  });
  return videos.map(({ init, pieces }) => new Blob([init, ...pieces], { type: 'video/mp4' }));
}

/** The newest of the files `details-1.json.age`, `details-2.json.age`, `details-2-2.json.age` and so on: that one took the
 *  place of the second, which the bucket's lock held on to. */
export function newest(names, what) {
  const number = (name) => {
    const [, n, again] = name.slice(what.length).match(/^-(\d+)(?:-(\d+))?\./) ?? [];
    return n ? Number(n) * 1000 + Number(again ?? 1) : -1;
  };
  return names.filter((name) => name.startsWith(`${what}-`) && number(name) >= 0).sort((a, b) => number(a) - number(b)).at(-1);
}
