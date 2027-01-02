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
/** Whether a fragment is sound, the second track; and how many samples it has. */
const isSound = (moof) => {
  try { return viewOf(moof, find(moof, 'tfhd')).getUint32(0) === 2; } catch { return false; }
};
function length(moof) {
  const run = viewOf(moof, find(moof, 'trun') - 4);
  const [from, step] = { 0x305: [16, 8], 0x701: [12, 12] }[run.getUint32(0) & 0xffffff] ?? [];
  if (!step) throw new Error('damaged');
  let sum = 0n;
  for (let n = 0; n < run.getUint32(4); n++) sum += BigInt(run.getUint32(from + n * step));
  return sum;
}
/** A part's opening boxes, and its pictures and sound with their times. */
function split(data) {
  const all = boxes(data);
  const first = all.findIndex(([name]) => name === 'moof');
  if (first < 0) throw new Error('damaged');
  const parts = [];
  const full = all.slice(first).filter(([name]) => name !== 'free');
  for (let i = 0; i + 1 < full.length; i += 2) {
    const bytes = data.subarray(full[i][1], full[i + 1][2]);
    parts.push({ at: viewOf(bytes, find(bytes, 'tfdt')).getBigUint64(0), sound: isSound(bytes), bytes });
  }
  const pictures = parts.filter((each) => !each.sound);
  if (!pictures.length) throw new Error('damaged');
  const init = data.subarray(0, all[first][1]);
  const sound = parts.find((each) => each.sound)?.at;
  return { init, parts, first: pictures[0].at, last: pictures.at(-1).at, sound, rate: sound === undefined ? 1n : rate(init) };
}
/** The samples a second of the second track. */
function rate(init) {
  let seen = 0;
  for (let at = 0; at + 20 <= init.length; at++) {
    if (named(init, at) === 'mdhd' && ++seen === 2) return BigInt(viewOf(init, at + (init[at + 4] === 1 ? 24 : 16)).getUint32(0) || 1);
  }
  throw new Error('damaged');
}
const same = (a, b) => a.length === b.length && a.every((byte, i) => byte === b[i]);
const order = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
/** The videos the parts make: one, or another from each place where the camera changed its format, or began or stopped giving
 *  sound. Where two parts overlap the later one wins, and of two that begin together the longer one, or the one
 *  with sound. Safari needs all numbered in one row. Players lay sound end to end, so after a part that is missing the pictures move up with their sound. */
export function join(parts) {
  const all = parts.map(split).sort((a, b) => order(a.first, b.first) || order(a.last, b.last) || (a.sound !== undefined) - (b.sound !== undefined))
    .filter((part, i, sorted) => sorted[i + 1]?.first !== part.first);
  const videos = [];
  let video = null;
  all.forEach((part, i) => {
    const next = all[i + 1];
    if (!video || !same(video.init, part.init)) {
      video = { init: part.init, zero: part.first, silent: 0n, end: 0n, last: -1n, pieces: [] };
      videos.push(video);
    }
    const until = next?.first;
    // Another film's sound says nothing of this one's.
    const soundUntil = next && (next.sound !== undefined && same(next.init, part.init) ? next.sound : until * part.rate / 90000n);
    if (part.sound !== undefined) {
      video.silent = part.sound > video.end ? part.sound - video.end : 0n;
      video.zero = video.silent * 90000n / part.rate;
      // Less sound than pictures before it, as of a part that isn't whole: the pictures never pay for that.
      const most = part.first > video.last ? part.first - video.last - 1n : 0n;
      if (video.last >= 0n && video.zero > most) [video.zero, video.silent] = [most, most * part.rate / 90000n];
    }
    for (const { at, sound, bytes } of part.parts) {
      if (next && at >= (sound ? soundUntil : until)) continue;
      let time = at - (sound ? video.silent : video.zero);
      if (time < 0n) time = 0n;
      if (sound) video.end = time + length(bytes);
      else {
        // The first is at 0, also when its sound begins a hair before it, and none is before another.
        time = video.last < 0n ? 0n : time > video.last ? time : video.last + 1n;
        video.last = time;
      }
      video.pieces.push(bytes);
      viewOf(bytes, find(bytes, 'mfhd')).setUint32(0, video.pieces.length);
      viewOf(bytes, find(bytes, 'tfdt')).setBigUint64(0, time);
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
