import { describe, expect, it } from 'vitest';
import type { SnapshotRef } from '../src/lib/sw/api';
import { MAX_THUMBS, snapshotFetcher, ThumbnailCache, thumbChoice, thumbKey, thumbWidth, type ThumbPicture, type ThumbReply } from '../src/ui/events/thumbs';

describe('the width asked for', () => {
  // The server stores 320 and 640 (crates/sw-analysis/src/outputs/images.rs); a 640 × 360 source stores both.
  it.each([
    ['96 px row at 1x', [320, 640], 96, 1, 320],
    ['96 px row at 2x', [320, 640], 96, 2, 320],
    ['96 px row at 3x', [320, 640], 96, 3, 320],
    ['80 px phone row at 3x', [320, 640], 80, 3, 320],
    ['172 px card at 2x', [320, 640], 172, 2, 640],
    ['a drawn width past every stored one takes the largest', [320, 640], 400, 2, 640],
    ['a source narrower than 320 stores its own width', [240], 96, 2, 240],
    ['widths in any order', [640, 320], 96, 1.5, 320],
    ['an exact fit', [320, 640], 160, 2, 320],
    ['one device pixel over', [320, 640], 160.5, 2, 640],
    ['no widths listed: the drawn width in device pixels', [], 96, 2, 192],
    ['a ratio under 1 counts as 1', [], 96, 0.5, 96],
  ])('%s', (_name, widths, drawn, ratio, expected) => {
    expect(thumbWidth(widths, drawn, ratio)).toBe(expected);
  });
});

class Picture implements ThumbPicture {
  closed = false;
  constructor(readonly width: number, readonly height: number, readonly key: string) {}
  close() { this.closed = true; }
}

function setup(max = 3) {
  const made: Picture[] = [];
  const deferred: (() => void)[] = [];
  const calls: { id: string; width: number; answer: (reply: ThumbReply | 'network') => void }[] = [];
  const cache = new ThumbnailCache({
    max,
    defer: (run) => { deferred.push(run); },
    fetch: (id, width) => new Promise((resolve, reject) => {
      calls.push({ id, width, answer: (reply) => (reply === 'network' ? reject(new Error('offline')) : resolve(reply)) });
    }),
    decode: async (blob) => {
      const text = await blob.text();
      if (text === 'broken') throw new Error('bad image');
      const [w, h, key] = text.split(' ');
      const picture = new Picture(Number(w), Number(h), key);
      made.push(picture);
      return picture;
    },
  });
  const ok = (index: number, key = `${calls[index].id}@${calls[index].width}`) =>
    calls[index].answer({ ok: true, blob: new Blob([`${calls[index].width} ${calls[index].width * 9 / 16} ${key}`]) });
  /** Runs what the cache put off to a later task (closing pictures it let go). */
  const later = () => { for (const run of deferred.splice(0)) run(); };
  return { cache, calls, ok, made, later };
}

describe('the cache, by snapshot ID and width', () => {
  it('asks once for a key however many rows ask, and answers later asks from the cache', async () => {
    const s = setup();
    const a = s.cache.get('s1', 320);
    const b = s.cache.get('s1', 320);
    expect(s.calls).toHaveLength(1);
    expect(s.cache.peek('s1', 320)).toBeNull();
    s.ok(0);
    const [pa, pb] = await Promise.all([a, b]);
    expect(pa).toBe(pb);
    expect((pa as Picture).key).toBe('s1@320');
    expect(await s.cache.get('s1', 320)).toBe(pa);
    expect(s.cache.peek('s1', 320)).toBe(pa);
    expect(s.calls).toHaveLength(1);
    expect(s.cache.stats).toEqual({ requested: [thumbKey('s1', 320)], hits: 2 });
  });

  it('keeps each width apart', async () => {
    const s = setup();
    const small = s.cache.get('s1', 320);
    const large = s.cache.get('s1', 640);
    expect(s.calls.map((call) => call.width)).toEqual([320, 640]);
    s.ok(0);
    s.ok(1);
    expect((await small)!.width).toBe(320);
    expect((await large)!.width).toBe(640);
  });

  it('lets the least recently used picture go past the bound, and closes it in a later task', async () => {
    const s = setup(2);
    const got: Picture[] = [];
    for (const [index, id] of ['a', 'b'].entries()) {
      const pending = s.cache.get(id, 320);
      s.ok(index);
      got.push((await pending) as Picture);
    }
    // `a` used again: `b` is now the least recent.
    expect(s.cache.peek('a', 320)).toBe(got[0]);
    const c = s.cache.get('c', 320);
    s.ok(2);
    await c;
    expect(s.cache.peek('b', 320)).toBeNull();
    expect(got[1].closed).toBe(false);
    s.later();
    expect(got[1].closed).toBe(true);
    expect(got[0].closed).toBe(false);
    expect(s.cache.peek('b', 320)).toBeNull();
    void s.cache.get('b', 320);
    expect(s.calls).toHaveLength(4);
  });

  it('does not ask again for a snapshot the server does not have; asks again after a network failure', async () => {
    const s = setup();
    const missing = s.cache.get('gone', 320);
    s.calls[0].answer({ ok: false, status: 404 });
    expect(await missing).toBeNull();
    expect(s.cache.missing('gone', 320)).toBe(true);
    expect(await s.cache.get('gone', 320)).toBeNull();
    expect(s.calls).toHaveLength(1);

    const offline = s.cache.get('s2', 320);
    s.calls[1].answer('network');
    expect(await offline).toBeNull();
    void s.cache.get('s2', 320);
    expect(s.calls).toHaveLength(3);

    const busy = s.cache.get('s3', 320);
    s.calls[3].answer({ ok: false, status: 503 });
    expect(await busy).toBeNull();
    expect(s.cache.missing('s3', 320)).toBe(false);
  });

  it('treats a picture that will not decode as missing', async () => {
    const s = setup();
    const bad = s.cache.get('bad', 320);
    s.calls[0].answer({ ok: true, blob: new Blob(['broken']) });
    expect(await bad).toBeNull();
    expect(s.cache.missing('bad', 320)).toBe(true);
  });

  it('clear closes every picture and drops a reply still on its way', async () => {
    const s = setup();
    const first = s.cache.get('a', 320);
    s.ok(0);
    const picture = (await first) as Picture;
    const late = s.cache.get('b', 320);
    s.cache.clear();
    expect(picture.closed).toBe(true);
    s.ok(1);
    expect(await late).toBeNull();
    expect(s.cache.peek('b', 320)).toBeNull();
  });

  it('disposed with the session: every picture is closed, one decoded later too, and nothing more is asked for', async () => {
    const s = setup();
    const first = s.cache.get('a', 320);
    s.ok(0);
    const picture = (await first) as Picture;
    const late = s.cache.get('b', 320);
    s.cache.dispose();
    expect(picture.closed).toBe(true);
    s.ok(1);
    expect(await late).toBeNull();
    expect(s.made).toHaveLength(2);
    expect(s.made.every((each) => each.closed)).toBe(true);
    expect(await s.cache.get('c', 320)).toBeNull();
    expect(s.cache.peek('a', 320)).toBeNull();
    expect(s.calls).toHaveLength(2);
  });

  it('a picture let go is closed only after the rows awaiting it have drawn it, and the one just decoded is never the one let go', async () => {
    const s = setup(1);
    const a = s.cache.get('a', 320);
    const b = s.cache.get('b', 320);
    // b lands first, then a: the bound of one lets b go (the least recently used), never a, just decoded.
    s.ok(1);
    const pb = (await b) as Picture;
    s.ok(0);
    const pa = (await a) as Picture;
    expect(pa.closed).toBe(false);
    expect(s.cache.peek('a', 320)).toBe(pa);
    // b was handed to its rows before it was let go: it stays open until a later task.
    expect(pb.closed).toBe(false);
    expect(s.cache.peek('b', 320)).toBeNull();
    s.later();
    expect(pb.closed).toBe(true);
    expect(pa.closed).toBe(false);
  });

  it('keeps at most 120 pictures: about 26 MiB at 320 × 180 and four bytes a pixel', () => {
    expect(MAX_THUMBS).toBe(120);
    expect((MAX_THUMBS * 320 * 180 * 4) / 2 ** 20).toBeCloseTo(26.4, 1);
  });
});

describe('the subject crop', () => {
  const region = { x: 0.3, y: 0.2, width: 0.45, height: 0.45 };
  const whole = (widths = [320, 640]): SnapshotRef => ({ id: 's1', at_us: 1, widths });
  const cropped = (cropWidths: number[], widths = [320, 640]): SnapshotRef => ({ id: 's1', at_us: 1, widths, subject: { region, widths: cropWidths } });

  it.each([
    ['96 px row at 1x asks the crop at its stored width', cropped([288]), 96, 1, { crop: 'subject', width: 288 }],
    ['96 px row at 2x', cropped([288]), 96, 2, { crop: 'subject', width: 288 }],
    ['96 px row at 3x needs 288: the stored 288 fits exactly', cropped([288]), 96, 3, { crop: 'subject', width: 288 }],
    ['80 px phone row at 3x', cropped([214]), 80, 3, { crop: 'subject', width: 214 }],
    ['the smallest crop (214) is short of a 96 px row at 3x: the largest crop, not the whole picture', cropped([214]), 96, 3, { crop: 'subject', width: 214 }],
    ['several stored crop widths: the smallest that covers', cropped([160, 320]), 96, 1.5, { crop: 'subject', width: 160 }],
    ['no subject: the whole picture at its stored width', whole(), 96, 2, { crop: null, width: 320 }],
    ['a null subject: the whole picture', { ...whole(), subject: null }, 96, 2, { crop: null, width: 320 }],
    ['a subject with no stored width: the whole picture', cropped([]), 96, 2, { crop: null, width: 320 }],
  ])('%s', (_name, snapshot, drawn, ratio, expected) => {
    expect(thumbChoice(snapshot as SnapshotRef, drawn as number, ratio as number)).toEqual(expected);
  });

  it('a crop the server did not have falls back to the whole picture', () => {
    expect(thumbChoice(cropped([288]), 96, 2, true)).toEqual({ crop: null, width: 320 });
  });

  it('keys the crop apart from the whole picture at the same width', () => {
    expect(thumbKey('s1', 320)).toBe('s1@320');
    expect(thumbKey('s1', 320, null)).toBe('s1@320');
    expect(thumbKey('s1', 320, 'subject')).toBe('s1/subject@320');
  });

  it('asks for the crop and the whole picture separately, and passes the crop to the request', async () => {
    const asked: { id: string; width: number; crop: string | null | undefined }[] = [];
    const cache = new ThumbnailCache({
      fetch: async (id, width, crop) => {
        asked.push({ id, width, crop });
        return { ok: true, blob: new Blob([`${width}`]) };
      },
      decode: async () => ({ width: 320, height: 180, close() {} }),
    });
    await cache.get('s1', 320, 'subject');
    await cache.get('s1', 320);
    await cache.get('s1', 320, 'subject');
    expect(asked).toEqual([{ id: 's1', width: 320, crop: 'subject' }, { id: 's1', width: 320, crop: null }]);
    expect(cache.stats.requested).toEqual(['s1/subject@320', 's1@320']);
    expect(cache.peek('s1', 320, 'subject')).not.toBeNull();
    expect(cache.missing('s1', 320, 'subject')).toBe(false);
  });

  it('a crop the server answers 404 is missing on its own key only', async () => {
    const cache = new ThumbnailCache({
      fetch: async (_id, _width, crop) => (crop ? { ok: false, status: 404 } : { ok: true, blob: new Blob(['x']) }),
      decode: async () => ({ width: 320, height: 180, close() {} }),
    });
    expect(await cache.get('s1', 288, 'subject')).toBeNull();
    expect(cache.missing('s1', 288, 'subject')).toBe(true);
    expect(cache.missing('s1', 288)).toBe(false);
    expect(await cache.get('s1', 320)).not.toBeNull();
  });

  it('requests the crop as crop=subject with the width, and the whole picture with the width alone', async () => {
    const urls: string[] = [];
    const send = (async (url: string) => {
      urls.push(url);
      return new Response(new Blob(['x']), { status: 200 });
    }) as unknown as typeof fetch;
    const fetcher = snapshotFetcher('https://127.0.0.1:1', send);
    await fetcher('s 1', 288, 'subject');
    await fetcher('s 1', 320, null);
    expect(urls).toEqual(['https://127.0.0.1:1/v0/snapshots/s%201?crop=subject&width=288', 'https://127.0.0.1:1/v0/snapshots/s%201?width=320']);
  });

  it('passes on what the server said the picture is (X-Snapshot-Rendition), or null when it said nothing', async () => {
    const said: (string | null)[] = ['main', 'pending', null];
    const send = (async () => {
      const value = said.shift() ?? null;
      return new Response(new Blob(['x']), { status: 200, headers: value ? { 'X-Snapshot-Rendition': value } : {} });
    }) as unknown as typeof fetch;
    const fetcher = snapshotFetcher('https://127.0.0.1:1', send);
    const replies = [await fetcher('s1', 1920, null), await fetcher('s1', 1920, null), await fetcher('s1', 640, null)];
    expect(replies.map((r) => (r.ok ? r.rendition : r.status))).toEqual(['main', 'pending', null]);
  });
});

describe('a camera that leaves the catalog', () => {
  it('takes its pictures with it, closed once the rows have drawn, and keeps the other cameras’', async () => {
    const s = setup(10);
    const a = s.cache.get('s1', 320, null, 'cam-1');
    const b = s.cache.get('s2', 320, null, 'cam-2');
    s.ok(0);
    s.ok(1);
    const [gone, kept] = await Promise.all([a, b]) as Picture[];
    s.cache.forgetCameras(['cam-1']);
    expect(s.cache.peek('s1', 320)).toBeNull();
    expect(s.cache.peek('s2', 320)).toBe(kept);
    expect(gone.closed).toBe(false);
    s.later();
    expect(gone.closed).toBe(true);
    expect(kept.closed).toBe(false);
    // Not asked for again.
    expect(await s.cache.get('s1', 320, null, 'cam-1')).toBeNull();
    expect(s.calls).toHaveLength(2);
  });

  it('closes a picture whose reply was under way when the camera left, and keeps nothing of it', async () => {
    const s = setup(10);
    const pending = s.cache.get('s1', 320, null, 'cam-1');
    s.cache.forgetCameras(['cam-1']);
    s.ok(0);
    expect(await pending).toBeNull();
    expect(s.made).toHaveLength(1);
    expect(s.made[0].closed).toBe(true);
    expect(s.cache.peek('s1', 320)).toBeNull();
  });
});
